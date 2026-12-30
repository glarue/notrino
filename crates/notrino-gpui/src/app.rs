//! The app's run: GPUI's event loop, the panel's window and its native host, the shared `Shell` behind the input queue,
//! the menu-bar icon, the global shortcuts and the updater.
use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;

use futures::channel::mpsc::UnboundedReceiver;
use global_hotkey::GlobalHotKeyManager;
use gpui::{App, AsyncApp, Global, QuitMode, Subscription, Task};
use notrino_app::appstate::AppState;
use notrino_app::error::Notice;
use notrino_app::hotkey::ctl::{self as hotkey, HotkeyCtl, Slot};
use notrino_app::motion::config::{user_path, MotionConfig};
use notrino_app::placement::Rect;
use notrino_app::platform::Backdrop;
use notrino_app::shell::{Input, Shell};
use notrino_app::toast::Toaster;
use notrino_app::tray::{self, Tray, TraySwitch};
use notrino_app::{platform, trace};

use crate::dispatch::{self, dispatch_later, Job, Queue};
use crate::host::ShellHost;
#[cfg(any(windows, test))]
use crate::panel::host::windows::{stale, Activation};
use crate::panel::host::PanelHost;
use crate::panel::ops::{NullPanel, PanelOps, PanelUi};
use crate::panel::view::PanelDeps;
use crate::panel::{self, Panel, PanelUiHandle};
use crate::settings::MotionGlobal;
use crate::theme::ThemeGlobal;
use crate::{ui_loop, VERSION};

/// Runs the app: in the tray, hidden, until the hotkey or the tray's "New note".
pub fn run(st: AppState) -> Result<(), String> {
    let st = Arc::new(st);
    #[cfg(target_os = "macos")]
    be_an_app_first();
    let app = gpui_platform::application();
    // An Accessory app on the Mac: no Dock icon or menu bar, and never activated at launch. Never elsewhere: on Windows
    // headless means no graphics.
    #[cfg(target_os = "macos")]
    let app = app.with_windowing(gpui::WindowingRequest::Headless);
    // Only Quit ends the app, never a last window closing (there is none yet).
    app.with_quit_mode(QuitMode::Explicit).run(move |cx| launch(st, cx));
    Ok(())
}

/// Makes GPUI's `NSApplication` before GPUI's platform does. The platform asks for the keyboard layout as it is made, with
/// no application object yet; macOS then takes the process for one without a user interface, and gives its windows no
/// input method (Japanese stays Latin letters) until the app is activated, which the panel never does. The smoke run's
/// `japanese` check holds this.
#[cfg(target_os = "macos")]
fn be_an_app_first() {
    // GPUI's own class, which it registers before `main`: its platform keeps its state in it.
    let Some(class) = objc2::runtime::AnyClass::get(c"GPUIApplication") else {
        log::error!("GPUI's application class has another name: no input method will work in the panel");
        return;
    };
    // SAFETY: `sharedApplication`, sent to an `NSApplication` subclass on the main thread, makes the one application or
    // returns it.
    let _: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = unsafe { objc2::msg_send![class, sharedApplication] };
}

/// A second launch's hand-off (SIGUSR1): what opening Nōtrino again does (Finder, Spotlight, a Dock click, or a second
/// launch handing off to this one): Settings opens, or is raised. Any thread; nothing happens before the loop exists.
pub fn reopen_later() {
    dispatch_later(Input::OpenSettings);
}

/// The sandbox's show signal (SIGUSR2): shows the panel as the tray's "New note" does, how the smoke run shows it. Any
/// thread; nothing happens before the loop exists.
pub fn show_later() {
    dispatch_later(Input::TrayNewNote);
}

/// What the app keeps for its life: the job task, the menu-bar icon (dropping it takes the icon away), the shortcuts
/// (dropping their manager unregisters them), the icon's switch, the toaster, and the backdrop's theme observer.
struct Kept {
    _jobs: Task<()>,
    _tray: Option<Tray>,
    _hotkeys: Rc<HotkeyCtl>,
    _tray_switch: Rc<TraySwitch>,
    _toaster: Toaster,
    _backdrop: Subscription,
}

impl Global for Kept {}

/// The panel's GPUI side when its window didn't open: no field to empty or focus.
struct NoPanelUi;

impl PanelUi for NoPanelUi {
    fn fresh_show(&self, _: Rect, _: Rect) {}
    fn focus_field(&self) {}
    fn returned(&self) {}
    fn hidden(&self) {}
    fn release(&self) -> bool {
        true
    }
}

/// The queue's `push`, once the queue exists: where the panel's view and its native window send their inputs.
type Push = Rc<OnceCell<Box<dyn Fn(Input)>>>;

/// `i` to the queue (dropped before it exists, which nothing sends then: the native window's focus observers are
/// attached in the loop turn that builds the queue, and the view's inputs come deferred, on the job task, which starts
/// after it).
fn send(push: &Push, i: Input) {
    if let Some(push) = push.get() {
        push(i);
    }
}

/// What the panel reads as it is made: the settings, the motion rules, the fonts, then the palette (which reads the
/// fonts).
fn install_globals(cx: &mut App, settings: &notrino_core::Settings, motion: MotionConfig) {
    crate::settings::install(cx, settings.clone());
    cx.set_global(MotionGlobal(motion));
    crate::fonts::install(cx);
    let dark = crate::theme::system_dark(cx);
    crate::theme::install(cx, &settings.appearance, dark);
}

/// The launch, once GPUI's loop runs, in the Slint app's order: the globals the panel reads, the job channel, the
/// panel's window (the Slint app makes its panel first), then the rest once that window exists (`rest`).
fn launch(st: Arc<AppState>, cx: &mut App) {
    gpui_component::init(cx);
    ui_loop::install(cx);
    let settings = st.settings.get();
    install_globals(cx, &settings, MotionConfig::load(&user_path()));
    // The job channel before the panel: whatever is sent before the queue exists (a signal, a second launch's hand-off,
    // a native call deferred) waits in it, and the job task, spawned right after the queue, takes it in order.
    let rx = dispatch::install();
    // The view's inputs reach the queue on the job task's next turn, outside any GPUI update. One sent before the
    // queue exists waits: the job task, which runs the deferred calls, starts only once `push` is set.
    let push = Push::default();
    let p = push.clone();
    let raise: Rc<dyn Fn(Input)> = Rc::new(move |i| {
        let p = p.clone();
        dispatch::defer_native(move || send(&p, i));
    });
    let deps = PanelDeps::new(st.clone(), notrino_core::Settings::default_path(), notrino_app::spell::system());
    // GPUI opens the window on the loop's next turn; its native host and the rest follow once it exists. Without a
    // panel (or a native host for it) the rest is built all the same, over no window, so the menu-bar icon and Quit
    // still work.
    let opening = panel::open(cx, deps, raise);
    let behavior = settings.window_behavior;
    cx.spawn(async move |cx: &mut AsyncApp| {
        let opened = opening.await;
        // Between updates: `attach` makes its native calls outside any.
        let native = match &opened {
            Ok(p) => attach(p, behavior, &push, cx),
            Err(e) => {
                log::error!("the panel's window didn't open: {e:#}");
                None
            }
        };
        cx.update(|cx| match (opened, native) {
            (Ok(p), Some(native)) => {
                // The view's room resizes the window the shell host drives.
                let ops = native.clone();
                if let Err(e) = p.window.update(cx, |_, window, cx| p.view.update(cx, |v, cx| v.set_ops(ops, window, cx))) {
                    log::error!("the panel won't grow with its text: {e:#}");
                }
                let ui = PanelUiHandle::new(&p, cx);
                rest(st, settings, native, ui, rx, push, cx);
            }
            _ => rest(st, settings, Rc::new(NullPanel::default()), NoPanelUi, rx, push, cx),
        })
    })
    .detach();
}

/// The panel window's raw handle, taken inside an update (the native host's `attach` runs after it returns). None,
/// logged, when GPUI's window gives none.
#[cfg(any(target_os = "macos", windows))]
fn raw_handle(p: &Panel, cx: &mut AsyncApp) -> Option<raw_window_handle::RawWindowHandle> {
    use raw_window_handle::HasWindowHandle;
    match p.window.update(cx, |_, window, _| HasWindowHandle::window_handle(window).map(|h| h.as_raw())) {
        Ok(Ok(h)) => Some(h),
        Ok(Err(e)) => {
            log::error!("the panel's window gave no native handle: {e}");
            None
        }
        Err(e) => {
            log::error!("the panel's window gave no native handle: {e:#}");
            None
        }
    }
}

/// The panel's native host. Its raw handle is taken inside an update; `PanelHost::attach` runs outside it (AppKit calls
/// back into GPUI's window while it is restyled), as do the focus observers it gets. They send straight to the queue
/// (`Queue::push` takes an input raised while another is handled, as an order-out's resign, after it). None, logged,
/// when GPUI's window gives no handle or the host can't attach to it.
#[cfg(target_os = "macos")]
fn attach(p: &Panel, behavior: notrino_core::WindowBehavior, push: &Push, cx: &mut AsyncApp) -> Option<Rc<PanelHost>> {
    let handle = raw_handle(p, cx)?;
    let host = Rc::new(PanelHost::attach(handle, behavior)?);
    let (resign, key) = (push.clone(), push.clone());
    host.observe_focus(move || send(&resign, Input::ResignActive), move || send(&key, Input::BecameKey));
    Some(host)
}

/// The panel's native host. Its raw handle is taken inside an update; `PanelHost::attach` restyles the window outside
/// it (Win32 sends GPUI's window procedure the style and frame changes synchronously). Then pick 2: the window's
/// activation, which GPUI observes, tells the queue of a click-away and of the keyboard coming back
/// (`observe_activation`). None, logged, when GPUI's window gives no handle or the host can't attach to it.
#[cfg(windows)]
fn attach(p: &Panel, behavior: notrino_core::WindowBehavior, push: &Push, cx: &mut AsyncApp) -> Option<Rc<PanelHost>> {
    let handle = raw_handle(p, cx)?;
    let host = Rc::new(PanelHost::attach(handle, behavior)?);
    let (view, push, front) = (p.view.clone(), push.clone(), host.clone());
    let in_front: Rc<dyn Fn() -> bool> = Rc::new(move || front.is_key());
    if let Err(e) = p.window.update(cx, |_, window, cx| view.update(cx, |_, cx| observe_activation(window, cx, push, in_front))) {
        log::error!("the panel's window can't be observed: {e:#}; no click-away reaches the shell");
    }
    Some(host)
}

/// No native host on this system: `PanelHost` is `NullPanel` here.
#[cfg(not(any(target_os = "macos", windows)))]
fn attach(_: &Panel, _: notrino_core::WindowBehavior, _: &Push, _: &mut AsyncApp) -> Option<Rc<PanelHost>> {
    Some(Rc::new(PanelHost::default()))
}

/// Pick 2 on Windows, where a window that takes the keyboard is the active one: the window turning inactive (a
/// click-away, Alt+Tab, a hide that hands the foreground back) tells the queue `ResignActive`, turning active (a
/// show, a raise, a click on it) `BecameKey`; the shared `Shell` does what the Window behavior setting says. GPUI calls
/// the observer inside its update, so each goes on the job task's next turn (`defer_native`): the queue's handling
/// makes native calls. By then the panel may have been hidden or shown again (GPUI tells of an activation a turn late
/// already): one that `in_front`, the host's `is_key`, no longer bears out is dropped (`stale`). Kept for the window's
/// life (the view's).
///
/// Not for the Mac's observers (`PanelHost::observe_focus`): the panel can still be the key window when ⌘Tab makes the
/// app resign active, and the rule would drop that resign.
#[cfg(any(windows, test))]
fn observe_activation<V: 'static>(window: &mut gpui::Window, cx: &mut gpui::Context<V>, push: Push, in_front: Rc<dyn Fn() -> bool>) {
    cx.observe_window_activation(window, move |_, window, _| {
        let a = if window.is_window_active() { Activation::BecameKey } else { Activation::Resigned };
        let (push, in_front) = (push.clone(), in_front.clone());
        dispatch::defer_native(move || {
            if stale(a, in_front()) {
                return;
            }
            send(&push, match a {
                Activation::BecameKey => Input::BecameKey,
                Activation::Resigned => Input::ResignActive,
            });
        });
    })
    .detach();
}

/// The Slint app's `backdrop_for`: a blur below the card's full opacity, in the palette's polarity; none at full
/// opacity (no blur view exists then).
fn backdrop_for(card_alpha: f64, dark: bool) -> Backdrop {
    if card_alpha < 1.0 {
        Backdrop::Blur { dark }
    } else {
        Backdrop::None
    }
}

/// Gives `native` the backdrop the theme asks for, now and at every theme change (a system light and dark flip), on the
/// job task's next turn: outside the update the change comes in. The window keeps following while the subscription is
/// kept.
fn follow_backdrop<P: PanelOps + 'static>(native: Rc<P>, cx: &mut App) -> Subscription {
    let set = move |cx: &mut App| {
        let theme = cx.global::<ThemeGlobal>();
        let b = backdrop_for(theme.card_alpha, theme.tokens.dark());
        let native = native.clone();
        dispatch::defer_native(move || native.set_backdrop(b));
    };
    set(cx);
    cx.observe_global::<ThemeGlobal>(set)
}

/// The launch once the panel's window exists (or failed to open): the updater, the card's backdrop, the queue over the
/// shell host and the job task, the terminate and reopen observers, the menu-bar icon, the shortcuts, the toaster and its
/// notices, then `ready`.
fn rest<P: PanelOps + 'static, U: PanelUi + 'static>(
    st: Arc<AppState>,
    settings: notrino_core::Settings,
    native: Rc<P>,
    ui: U,
    rx: UnboundedReceiver<Job>,
    push: Push,
    cx: &mut App,
) {
    // The global shortcuts, registered once the tray is built; their manager lives in `Kept`: dropping it unregisters
    // them.
    let hotkeys = HotkeyCtl::new();
    // Shows or hides the menu-bar icon; its sink is the tray, once the tray is built.
    let tray_switch = TraySwitch::new();
    // The updater, its first look a minute from now. (The menu-bar menu follows it once the tray is built.)
    let update = notrino_app::update::ctl::for_app(&st, VERSION, ui_loop::ui(), || dispatch_later(Input::Quit));
    update.start();
    // The Shell behind the input queue, over the shell host. GPUI quits on the job task's next turn: Quit may be
    // handled inside a GPUI update, where the app is borrowed.
    let handle = cx.to_async();
    let quit: Box<dyn Fn()> = Box::new(move || {
        let handle = handle.clone();
        dispatch::defer_native(move || handle.update(|cx| cx.quit()));
    });
    let backdrop = follow_backdrop(native.clone(), cx);
    let host = ShellHost::new(
        st.clone(),
        native,
        ui,
        update.clone(),
        Box::new(crate::panel::host::screens),
        quit,
    );
    let queue = Queue::new(Shell::new(settings.window_behavior), host, |h| h.finish_quit());
    let q = Rc::downgrade(&queue);
    let _ = push.set(Box::new(move |i| {
        if let Some(q) = q.upgrade() {
            q.push(i);
        }
    }));
    let jobs = cx.foreground_executor().spawn(dispatch::run_jobs(rx, queue.clone()));
    // The OS is about to end the app without going through the loop (macOS: a logout, the Dock's Quit): flush now.
    let q = queue.clone();
    platform::on_terminate(move || q.push(Input::Quit));
    // Opening Nōtrino again (Finder, Spotlight, a Dock click) opens Settings, or raises it. A second launch's hand-off
    // does the same (`main` listens for it with `reopen_later` too).
    platform::on_reopen(reopen_later);
    // Built whatever the icon switch says, and hidden at once when the switch is off and there is no fallback (no flash
    // while the shortcuts attach); the sync below shows it again if Open Nōtrino turns out to be broken.
    let tray = match tray::build_tray(dispatch_later) {
        Ok(t) => {
            log::info!("tray: built");
            tray::connect_tray(&update, &t.offer);
            Some(t)
        }
        Err(e) => {
            log::warn!("tray failed: {e}");
            None
        }
    };
    let icon = tray.as_ref().map(|t| t.icon.clone());
    if let Some(t) = icon.clone() {
        tray_switch.set_sink(move |on| {
            if let Err(e) = t.set_visible(on) {
                log::warn!("couldn't {} the menu-bar icon: {e}", if on { "show" } else { "hide" });
            }
        });
    }
    tray_switch.sync_unattached(&settings, st.forces_icon());
    // A degraded toast holds a switched-off icon on until it ends. (A plain save's pulse comes with the panel.)
    let ts = tray_switch.clone();
    let toaster = Toaster::new(icon, Rc::new(move |on| ts.hold(on)), None, ui_loop::ui());
    if let Some(wanted) = st.unavailable_root.as_deref() {
        toaster.show(&Notice::Degraded(notrino_app::folder::toast(wanted, st.store.root(), notrino_core::places::home_dir().as_deref())));
    } else if st.settings_unreadable {
        toaster.show(&Notice::Degraded("Settings file has errors · using defaults for now".into()));
    }
    hotkey::set_event_handler(hotkeys.router(), |slot| dispatch_later(if slot == Slot::Open { Input::Hotkey } else { Input::ShotHotkey }));
    match GlobalHotKeyManager::new() {
        // A bench build registers its test shortcuts only, whatever the settings say.
        #[cfg(feature = "bench")]
        Ok(m) => hotkeys.attach_bench(Box::new(m)),
        #[cfg(not(feature = "bench"))]
        Ok(m) => hotkeys.attach(Box::new(m), &settings),
        Err(e) => {
            log::warn!("hotkey manager failed: {e}");
            // Both shortcut rows say so (the error is logged above); the chords are kept for a launch where the manager
            // starts.
            hotkeys.set_unavailable();
            // A bench build holds no chord even so: Settings can't save one (`BENCH_ONLY`).
            #[cfg(feature = "bench")]
            hotkeys.lock_bench();
            hotkeys.sync(&settings);
        }
    }
    // A broken Open Nōtrino or a fallback folder shows the icon whatever the switch says.
    tray_switch.sync(&settings, &hotkeys, st.forces_icon());
    cx.set_global(Kept {
        _jobs: jobs,
        _tray: tray,
        _hotkeys: hotkeys,
        _tray_switch: tray_switch,
        _toaster: toaster,
        _backdrop: backdrop,
    });
    if trace::enabled() {
        trace::log_ready(std::process::id(), platform::caret_blink_cycle().as_millis() as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrig;
    use gpui::{div, Context, IntoElement, Render, TestAppContext, Window};
    use std::cell::{Cell, RefCell};

    /// As the Slint app: a blur under the card below full opacity, in the palette's polarity; none at 100.
    #[test]
    fn the_card_is_blurred_only_below_full_opacity() {
        assert_eq!(backdrop_for(0.8, true), Backdrop::Blur { dark: true });
        assert_eq!(backdrop_for(0.5, false), Backdrop::Blur { dark: false });
        assert_eq!(backdrop_for(1.0, true), Backdrop::None);
    }

    /// The launch gives the panel the settings' palette, and the motion rules it read.
    #[gpui::test]
    fn the_launch_applies_the_settings_appearance_and_the_motion_rules(cx: &mut TestAppContext) {
        let appearance = notrino_core::Appearance { palette: "slate".into(), mode: notrino_core::ThemeMode::Dark, ..Default::default() };
        let settings = notrino_core::Settings { appearance, ..Default::default() };
        let motion = MotionConfig { scrub_multiplier: 3.0, ..MotionConfig::default() };
        cx.update(|cx| {
            gpui_component::init(cx);
            install_globals(cx, &settings, motion.clone());
            let fg = notrino_app::theme::color::Rgba::hex("#dadfe1").expect("a color");
            assert_eq!(crate::theme::color(cx.global::<ThemeGlobal>().tokens.fg), crate::theme::color(fg), "Slate dark text");
            assert_eq!(gpui_component::Theme::global(cx).foreground, crate::theme::color(fg), "the library's too");
            assert_eq!(cx.global::<MotionGlobal>().0, motion);
        });
    }

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// Pick 2 on Windows: the panel window turning inactive reaches the queue as ResignActive, turning active as
    /// BecameKey, each on the job task's turn (`run_deferred`), never inside the GPUI update that observed it.
    #[gpui::test]
    fn the_windows_activation_reaches_the_queue_after_the_update(cx: &mut TestAppContext) {
        let (view, cx) = testrig::open(cx, |_, _| Blank);
        let got = Rc::new(RefCell::new(Vec::new()));
        let push = Push::default();
        let g = got.clone();
        let _ = push.set(Box::new(move |i| g.borrow_mut().push(i)));
        let front = Rc::new(Cell::new(true));
        let f = front.clone();
        cx.update(|window, cx| view.update(cx, |_, cx| observe_activation(window, cx, push.clone(), Rc::new(move || f.get()))));
        cx.run_until_parked();
        dispatch::run_deferred();
        assert!(got.borrow().is_empty(), "{:?}", got.borrow());

        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(cx.update(|window, _| window.is_window_active()));
        assert!(got.borrow().is_empty(), "nothing inside the update: {:?}", got.borrow());
        dispatch::run_deferred();
        assert_eq!(*got.borrow(), [Input::BecameKey]);

        cx.deactivate_window();
        front.set(false);
        assert!(!cx.update(|window, _| window.is_window_active()));
        assert_eq!(*got.borrow(), [Input::BecameKey], "nothing inside the update");
        dispatch::run_deferred();
        assert_eq!(*got.borrow(), [Input::BecameKey, Input::ResignActive]);
    }

    /// M3: GPUI tells of an activation a loop turn or two late. One the panel's window no longer bears out when it is
    /// delivered never reaches the queue: a hide's own resign must not hide the panel shown since.
    #[gpui::test]
    fn an_activation_that_went_stale_never_reaches_the_queue(cx: &mut TestAppContext) {
        let (view, cx) = testrig::open(cx, |_, _| Blank);
        let got = Rc::new(RefCell::new(Vec::new()));
        let push = Push::default();
        let g = got.clone();
        let _ = push.set(Box::new(move |i| g.borrow_mut().push(i)));
        let front = Rc::new(Cell::new(true));
        let f = front.clone();
        cx.update(|window, cx| view.update(cx, |_, cx| observe_activation(window, cx, push, Rc::new(move || f.get()))));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        dispatch::run_deferred();
        assert_eq!(got.take(), [Input::BecameKey]);

        // Hidden, and shown again before the resign is delivered.
        front.set(false);
        cx.deactivate_window();
        front.set(true);
        dispatch::run_deferred();
        assert!(got.borrow().is_empty(), "{:?}", got.borrow());

        // Activated, and behind another window again before that is delivered.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(cx.update(|window, _| window.is_window_active()));
        front.set(false);
        dispatch::run_deferred();
        assert!(got.borrow().is_empty(), "{:?}", got.borrow());

        cx.deactivate_window();
        dispatch::run_deferred();
        assert_eq!(*got.borrow(), [Input::ResignActive]);
    }
}
