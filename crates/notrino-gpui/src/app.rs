//! The app's run: GPUI's event loop, the panel's window, the shared `Shell` behind the input queue, the menu-bar icon,
//! the global shortcuts and the updater. The panel has no native host yet (`NullPanel`): its window stays hidden.
use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;

use futures::channel::mpsc::UnboundedReceiver;
use global_hotkey::GlobalHotKeyManager;
use gpui::{App, AsyncApp, Global, QuitMode, Task};
use notrino_app::appstate::AppState;
use notrino_app::error::Notice;
use notrino_app::hotkey::ctl::{self as hotkey, HotkeyCtl, Slot};
use notrino_app::shell::{Input, Shell};
use notrino_app::toast::Toaster;
use notrino_app::tray::{self, Tray, TraySwitch};
use notrino_app::{platform, trace};

use crate::dispatch::{self, dispatch_later, Job, Queue};
use crate::host::ShellHost;
use crate::panel::ops::{NullPanel, PanelUi};
use crate::panel::{self, PanelUiHandle};
use crate::{ui_loop, VERSION};

/// Runs the app: in the tray, hidden, until the hotkey or the tray's "New note".
pub fn run(st: AppState) -> Result<(), String> {
    let st = Arc::new(st);
    let app = gpui_platform::application();
    // An Accessory app on the Mac: no Dock icon or menu bar, and never activated at launch. Never elsewhere: on Windows
    // headless means no graphics.
    #[cfg(target_os = "macos")]
    let app = app.with_windowing(gpui::WindowingRequest::Headless);
    // Only Quit ends the app, never a last window closing (there is none yet).
    app.with_quit_mode(QuitMode::Explicit).run(move |cx| launch(st, cx));
    Ok(())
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
/// (dropping their manager unregisters them), the icon's switch and the toaster.
struct Kept {
    _jobs: Task<()>,
    _tray: Option<Tray>,
    _hotkeys: Rc<HotkeyCtl>,
    _tray_switch: Rc<TraySwitch>,
    _toaster: Toaster,
}

impl Global for Kept {}

/// The panel's GPUI side when its window didn't open: no field to empty or focus.
struct NoPanelUi;

impl PanelUi for NoPanelUi {
    fn fresh_show(&self) {}
    fn focus_field(&self) {}
    fn returned(&self) {}
}

/// The queue's `push`, once the queue exists: where the panel's view sends its inputs.
type Push = Rc<OnceCell<Box<dyn Fn(Input)>>>;

/// The launch, once GPUI's loop runs, in the Slint app's order: the globals the panel reads, the job channel, the
/// panel's window (the Slint app makes its panel first), then the rest once that window exists (`rest`).
fn launch(st: Arc<AppState>, cx: &mut App) {
    gpui_component::init(cx);
    ui_loop::install(cx);
    let settings = st.settings.get();
    // The settings, the fonts, then the palette (which reads the fonts), before the panel and the queue.
    crate::settings::install(cx, settings.clone());
    crate::fonts::install(cx);
    let dark = crate::theme::system_dark(cx);
    crate::theme::install(cx, &settings.appearance, dark);
    // The job channel before the panel: whatever is sent before the queue exists (a signal, a second launch's hand-off,
    // a native call deferred) waits in it, and the job task, spawned right after the queue, takes it in order.
    let rx = dispatch::install();
    // The view's inputs reach the queue on the job task's next turn, outside any GPUI update; until the queue exists
    // (the window is hidden until then) they go nowhere.
    let push = Push::default();
    let p = push.clone();
    let raise: Rc<dyn Fn(Input)> = Rc::new(move |i| {
        let p = p.clone();
        dispatch::defer_native(move || {
            if let Some(push) = p.get() {
                push(i);
            }
        });
    });
    // GPUI opens the window on the loop's next turn; the rest follows once it exists. Without a panel the rest is
    // built all the same, so the menu-bar icon and Quit still work.
    let opening = panel::open(cx, raise);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let opened = opening.await;
        cx.update(|cx| {
            // The native window under the panel: none yet. The probe resizes the one the shell host drives.
            let native = Rc::new(NullPanel::default());
            match opened {
                Ok(p) => {
                    p.view.update(cx, |v, _| v.set_ops(native.clone()));
                    let ui = PanelUiHandle::new(&p, cx);
                    rest(st, settings, native, ui, rx, push, cx);
                }
                Err(e) => {
                    log::error!("the panel's window didn't open: {e:#}");
                    rest(st, settings, native, NoPanelUi, rx, push, cx);
                }
            }
        })
    })
    .detach();
}

/// The launch once the panel's window exists (or failed to open): the updater, the queue over the shell host and the
/// job task, the terminate and reopen observers, the menu-bar icon, the shortcuts, the toaster and its notices, then
/// `ready`.
fn rest<U: PanelUi + 'static>(
    st: Arc<AppState>,
    settings: notrino_core::Settings,
    native: Rc<NullPanel>,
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
    let host = ShellHost::new(
        st.clone(),
        native,
        ui,
        update.clone(),
        Box::new(|| (platform::displays(), platform::cursor())),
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
    cx.set_global(Kept { _jobs: jobs, _tray: tray, _hotkeys: hotkeys, _tray_switch: tray_switch, _toaster: toaster });
    if trace::enabled() {
        trace::log_ready(std::process::id(), platform::caret_blink_cycle().as_millis() as u64);
    }
}
