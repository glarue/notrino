//! Wires the pure `Shell` to the OS: panel host, focus return, global hotkey, tray, the Settings, browse and About
//! windows, the picture viewer and the Slint loop.
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak as RcWeak};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, NaiveDate};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use raw_window_handle::HasWindowHandle;
use slint::winit_030::winit::event::WindowEvent as WinitEvent;
use slint::winit_030::EventResult;
use slint::ComponentHandle;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use notrino_core::pages::PageUri;
use notrino_core::store::PictureSource;

use crate::appstate::AppState;
use crate::browse::ctl::BrowseCtl;
use crate::browse::nav::Page;
use crate::editor::{self, Spelling, UndoGroups};
use crate::error::{AppError, Notice, Op};
use crate::file_drop::FileDrop;
use crate::hotkey::ctl::{HotkeyCtl, Slot};
use crate::motion::config::{user_path, MotionConfig, Overrides};
use crate::panel::column_ctl::{self, ColumnCtl};
use crate::panel::compose::{wrap_selection, Compose, LineAction};
use crate::panel::frame_ctl::{FrameCtl, WindowOps};
use crate::panel::history_ctl::HistoryCtl;
use crate::panel::nav_ctl::{Landing, NavCtl, NavDelivery, NavHop};
use crate::panel::note_ctl::{NoteCtl, NoteSent, SaveOutcome, Wrote};
use crate::panel::reading::BrowseLink;
use crate::panel::search::{accept_name_in_query, accept_tag_in_query, match_names, match_tags, search_name_query, search_tag_query, tag_query, NameOp};
use crate::panel::search_ctl::SearchCtl;
use crate::placement::Rect;
use crate::platform::login::{LoginItem, LoginState, NOT_AVAILABLE, SET_FAILED};
use crate::platform::window_host::{cursor, displays, Focus, PanelHost, ViewerHost};
use crate::platform::{Backdrop, FocusRestore};
use crate::shell::{Host, Input, KeyWent, Opener, Shell};
use crate::theme::ThemeCtl;
use crate::window::{self, DockPolicy};
use crate::service::{self, Dismissed, Kept, NoteRefDto, Resolve, Saved, Sent, ShotDto};
use crate::settings::ctl::SettingsCtl;
use crate::settings::ledger::LedgerCtl;
use crate::settings::SettingsStore;
use crate::trace;
use crate::trash_wait::TrashNews;
use crate::update::ctl::{status_action, UpdateCtl};
use crate::viewer::ctl::{Graphics, ViewerCtl};
use crate::viewer::ViewPicture;
use crate::{attach, capture, linkpick, placement, EditorBridge, PanelWindow, PictureChip};

mod draft_discard;
mod panel_trash;

/// `Host` over the real panel, the Settings, browse and About windows and the picture viewer: placement, precapture and
/// app context on a fresh show, focus return.
struct AppHost {
    panel: Rc<PanelHost>,
    settings_win: crate::SettingsWindow,
    /// The Settings window's controller (and, through it, the settings store).
    settings: Rc<SettingsCtl>,
    /// Where the Settings window was when it last hid; the next open puts it back there.
    settings_pos: Option<slint::PhysicalPosition>,
    /// Where the state file has the Settings window (read when the host is built, written when a hide moves it): the
    /// first open of a run puts it back there.
    settings_spot: Option<crate::statefile::WinSpot>,
    browse_win: crate::BrowseWindow,
    browse: Rc<BrowseCtl>,
    /// The About window: Settings' twin (`SettingsCtl::attach_about_window`), centered on every fresh show.
    about_win: crate::AboutWindow,
    /// The updater, whose status the About card shows.
    update: Rc<UpdateCtl>,
    /// Where the state file has the browse window (read when the host is built, written when a hide moves it): its
    /// first show of a run puts it back there.
    browse_frame: Option<crate::statefile::WinFrame>,
    /// The browse window was placed this run (`first_browse_frame`): later shows leave it where it is.
    browse_placed: bool,
    /// The picture viewer's window, its controller, and the host it is shown and hidden through (macOS: a
    /// non-activating panel).
    viewer_win: crate::ViewerWindow,
    viewer: Rc<ViewerCtl>,
    viewer_host: Rc<ViewerHost>,
    focus: Focus,
    st: Arc<AppState>,
    ui: slint::Weak<PanelWindow>,
    /// The remembered positions (Remember mode).
    placement: placement::Placement,
    /// Fresh-show counter; background show work only applies while this is still the live show.
    gen: u64,
    live_gen: Arc<AtomicU64>,
    ctl: Rc<Ctl>,
    /// The card's top, height and width and the window's height that `sync_see_through` last gave the panel host.
    see_through: Cell<Option<[f32; 4]>>,
}

/// Set after a show once the editor has focus; the next rendered frame logs `frame` (NOTRINO_TRACE only).
static AWAIT_FRAME: AtomicBool = AtomicBool::new(false);

/// The editor's text length (characters) after the latest edit no rendered frame has shown yet, or -1: the next frame
/// logs `typed_frame` with it (NOTRINO_TRACE only).
static AWAIT_TYPED: AtomicI64 = AtomicI64::new(-1);

/// Set by Settings' Relaunch once the new Nōtrino is started, before this one quits: from then on the state file is the
/// new one's, a hide of Settings keeps nothing in it (`hide_settings`), and Relaunch does nothing (`relaunch_now`).
static RELAUNCH: AtomicBool = AtomicBool::new(false);

/// Set when Settings' Relaunch couldn't start a new Nōtrino: this one goes on, and the folder row says so
/// (`AppApply::note`).
static RELAUNCH_FAILED: AtomicBool = AtomicBool::new(false);

impl Host for AppHost {
    fn raise(&mut self) {
        self.refresh_theme();
        self.panel.raise(); // never `show_at`: the user may have dragged the panel since the show
        self.redress_windows();
        self.ctl.panel_returned(); // before the focus: the keyboard goes back to the text as it is now
        self.focus_and_trace();
    }

    fn returned(&mut self) {
        self.ctl.panel_returned();
    }

    fn show(&mut self) {
        self.ctl.frame.cancel_collapse(); // a hide still waiting to order out must not hide this show
        self.refresh_theme();
        self.ctl.fresh_show(); // a new panel opens blank, or with a retained draft (and may auto-attach a screenshot)
        let base_h = self.ctl.base_want().ceil() as i32;
        let (card, work) = placement::place_card(&displays(), cursor().unwrap_or((0.0, 0.0)), &self.placement.saved(), self.placement.mode, base_h).unwrap_or_else(|| {
            let r = Rect { x: 0, y: 0, w: placement::COMPACT_W as i32, h: base_h };
            (r, r)
        });
        // Placed before anything can claim room (search, the drawer): an unplaced frame grants nothing.
        self.ctl.frame.placed(card, work);
        self.panel.show_at(card);
        self.sync_see_through(); // the blur, if any, on this show's card (the view has its shown size now)
        self.redress_windows();
        self.focus_and_trace();
        self.gen += 1;
        self.live_gen.store(self.gen, Ordering::SeqCst);
        self.spawn_show_hooks();
    }

    /// The Shell asked `release` first, so the text is on disk (only Quit and a closing save hide whatever it said).
    /// Here the text leaves the panel (`Ctl::hidden`), and the window orders out after the collapse.
    fn hide(&mut self) {
        let panel = self.panel.clone();
        self.ctl.hidden(move || {
            panel.hide();
            trace::log("hidden");
        });
        self.live_gen.store(0, Ordering::SeqCst);
        AWAIT_FRAME.store(false, Ordering::SeqCst);
    }

    fn release(&mut self) -> bool {
        self.ctl.release()
    }

    fn is_key(&self) -> bool {
        self.panel.is_key()
    }

    fn set_dock(&mut self, p: DockPolicy) {
        self.panel.set_dock(p);
    }

    fn record_front(&mut self) {
        self.focus.record();
    }

    fn restore_front(&mut self) -> bool {
        self.focus.restore()
    }

    /// Opens Settings, or raises it when it is open; then activates the app (the panel never does) and puts the
    /// keyboard in it (a raise leaves it in a color field being typed in). False when it could not be shown.
    fn show_settings(&mut self) -> bool {
        let w = self.settings_win.window();
        let raised = w.is_visible();
        if raised {
            // A raise: Slint's `show()` does nothing for a shown window, so winit brings it back if it was minimized,
            // then to the front and key (macOS: activate, then `makeKeyAndOrderFront`; a no-op while minimized). It
            // stays as it is, where it was dragged.
            use slint::winit_030::WinitWindowAccessor;
            w.with_winit_window(|w| {
                w.set_minimized(false);
                w.focus_window();
            });
        } else {
            // A fresh open (a raise keeps what the window shows: the edit slot, an open color editor): hand edits picked
            // up, the edit slot on the mode showing. Back where the last hide left it; the first time, centered.
            self.settings.opened();
            if let Some(p) = self.settings_pos {
                w.set_position(p);
            } else if let Some(p) = first_settings_spot(w, self.settings_spot.as_ref()) {
                w.set_position(p);
            }
            // Showing a window, Slint takes its appearance for the system's, for every window (the panel's scheme too,
            // which is how a system flip is told). So it shows wearing the system's, then its slot's frame.
            crate::platform::dress_frame(w, None);
            if let Err(e) = self.settings_win.show() {
                log::warn!("settings window failed to show: {e}");
                unshow(&self.settings_win);
                return false;
            }
            crate::platform::dress_frame(w, Some(self.settings.current_chrome()));
            self.redress_browse();
            self.redress_about();
        }
        crate::platform::activate_app();
        self.settings.take_keyboard(raised);
        true
    }

    /// Hides Settings; a change still waiting for its timed save is saved now. Its spot is kept, except during a
    /// relaunch, which kept it before starting the new Nōtrino (the state file is the new one's then).
    fn hide_settings(&mut self) {
        self.settings.closed();
        if !RELAUNCH.load(Ordering::SeqCst) {
            self.remember_settings_spot();
        }
        self.settings_pos = Some(self.settings_win.window().position());
        if let Err(e) = self.settings_win.hide() {
            log::warn!("settings window failed to hide: {e}");
        }
    }

    /// Opens the About window, or raises it when it is open; then activates the app and gives the window the keyboard
    /// (Esc and ⌘W close it). A fresh open shows this moment's facts in the Settings window's colors (the mode now
    /// showing, unless an open Settings is editing another), centered on the display under the cursor, with only a
    /// close button. False when it could not be shown.
    fn show_about(&mut self) -> bool {
        use slint::winit_030::winit::window::WindowButtons;
        use slint::winit_030::WinitWindowAccessor;
        let w = self.about_win.window();
        if w.is_visible() {
            // A raise: to the front and key, where it is.
            w.with_winit_window(|w| w.focus_window());
        } else {
            // An open Settings keeps its edit slot; else the colors follow the mode showing, where a close left them.
            if !self.settings_win.window().is_visible() {
                self.settings.follow_showing_mode();
            }
            self.settings.set_about(about_info(&self.st));
            if let Some(p) = first_settings_spot(w, None) {
                w.set_position(p);
            }
            // As Settings: it shows wearing the system's appearance, then Settings' frame.
            crate::platform::dress_frame(w, None);
            if let Err(e) = self.about_win.show() {
                log::warn!("about window failed to show: {e}");
                unshow(&self.about_win);
                return false;
            }
            crate::platform::dress_frame(w, Some(self.settings.current_chrome()));
            self.redress_settings();
            self.redress_browse();
            // Fixed size: no minimize, and no zoom.
            w.with_winit_window(|w| w.set_enabled_buttons(WindowButtons::CLOSE));
        }
        crate::platform::activate_app();
        self.about_win.invoke_focus_root();
        true
    }

    fn hide_about(&mut self) {
        if let Err(e) = self.about_win.hide() {
            log::warn!("about window failed to hide: {e}");
        }
    }

    fn check_for_updates(&mut self) {
        self.update.check_now();
    }

    fn restart_to_update(&mut self) {
        let _ = self.update.restart(); // a failure shows as Failed in About
    }

    fn move_to_applications(&mut self) {
        self.update.move_to_applications();
    }

    /// As `show_settings`: a raise brings it back to the front as it was; a fresh show starts on Today
    /// (`BrowseCtl::opened`), in the panel's colors, the first one of a run where the state file had it. Then the app is
    /// active.
    fn show_browse(&mut self) -> bool {
        let w = self.browse_win.window();
        if w.is_visible() {
            use slint::winit_030::WinitWindowAccessor;
            w.with_winit_window(|w| {
                w.set_minimized(false);
                w.focus_window();
            });
        } else {
            if !self.browse_placed {
                if let Some((at, size)) = first_browse_frame(w, self.browse_frame.as_ref()) {
                    w.set_position(at);
                    w.set_size(size);
                    self.browse_placed = true;
                }
            }
            self.browse.opened();
            let chrome = self.theme_browse();
            // As Settings: it shows wearing the system's appearance, then its own frame.
            crate::platform::dress_frame(w, None);
            if let Err(e) = self.browse_win.show() {
                log::warn!("browse window failed to show: {e}");
                unshow(&self.browse_win);
                self.browse.closed();
                return false;
            }
            crate::platform::dress_frame(w, Some(chrome));
            self.redress_settings();
            self.redress_about();
            self.browse_win.invoke_focus_root();
        }
        crate::platform::activate_app();
        true
    }

    fn release_browse(&mut self) -> bool {
        self.browse.release_browse()
    }

    /// Hides the browse window; its frame is kept, except during a relaunch (the state file is the new one's then).
    fn hide_browse(&mut self) {
        self.browse.closed();
        if !RELAUNCH.load(Ordering::SeqCst) {
            self.remember_browse_frame();
        }
        if let Err(e) = self.browse_win.hide() {
            log::warn!("browse window failed to hide: {e}");
        }
    }

    fn app_active(&self) -> bool {
        crate::platform::app_active()
    }

    fn request_shot(&mut self) {
        self.ctl.request_shot();
    }

    /// Shows the picture the controller holds, fitted on the display under the pointer, in Browse's colors (opaque,
    /// whatever the panel's opacity), and gives it the keyboard. Never activates the app: on macOS the viewer is a
    /// non-activating panel shown through `ViewerHost`; elsewhere its Slint window is placed and shown.
    fn show_viewer(&mut self) -> bool {
        self.viewer.apply_theme(&browse_colors(&self.ctl.theme).0);
        // A hide still waiting to order out never hides this show (`show` drops it).
        let Some(frame) = self.viewer.show(&displays(), cursor().unwrap_or_default()) else { return false };
        self.viewer_host.show_at(frame);
        #[cfg(not(target_os = "macos"))]
        {
            place_viewer(self.viewer_win.window(), frame);
            if let Err(e) = self.viewer_win.show() {
                log::warn!("viewer window failed to show: {e}");
                self.viewer.close();
                return false;
            }
        }
        self.viewer_win.invoke_focus_root();
        true
    }

    /// Drops what the viewer holds. On macOS its window is ordered out once that cleared frame has been drawn, so the
    /// next open never flashes the last picture (`ViewerCtl::close_then`; a show before then keeps it up), its GPU
    /// memory let go of first (the graphics hook orders it out then; `host.hide()` finds it out already). Elsewhere
    /// its Slint window hides at once.
    fn hide_viewer(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let host = self.viewer_host.clone();
            self.viewer.close_then(move || host.hide());
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Err(e) = self.viewer_win.hide() {
                log::warn!("viewer window failed to hide: {e}");
            }
            self.viewer.close();
        }
    }

    /// To the front and key, where it is (winit's `focus_window`, as `show_browse`'s raise).
    fn focus_browse(&mut self) {
        use slint::winit_030::WinitWindowAccessor;
        self.browse_win.window().with_winit_window(|w| w.focus_window());
    }
}

/// After a Slint `show()` failed (on macOS, when a window's graphics couldn't be rebuilt; it stays ordered out): Slint
/// still takes the window for shown, so the next open would only raise it. Hiding it drops that, and the next open
/// shows it afresh, rebuilding again.
fn unshow(win: &impl ComponentHandle) {
    if let Err(e) = win.hide() {
        log::warn!("couldn't hide a window that failed to show: {e}");
    }
}

/// Off macOS, where `ViewerHost` does nothing: puts the viewer's Slint window at `frame` (placement units, physical
/// pixels there).
#[cfg(not(target_os = "macos"))]
fn place_viewer(w: &slint::Window, frame: Rect) {
    w.set_position(slint::PhysicalPosition::new(frame.x, frame.y));
    w.set_size(slint::PhysicalSize::new(frame.w.max(1) as u32, frame.h.max(1) as u32));
}

impl AppHost {
    /// Showing a window makes Slint take the system's appearance for every window (see `show_settings`), so an open
    /// Settings window gets its slot's frame back.
    fn redress_settings(&self) {
        if self.settings_win.window().is_visible() {
            self.settings.redress();
        }
    }

    /// The same for an open browse window.
    fn redress_browse(&self) {
        if self.browse_win.window().is_visible() {
            self.theme_browse();
        }
    }

    /// The same for an open About window: the Settings window's frame (`SettingsCtl::current_chrome`).
    fn redress_about(&self) {
        let w = self.about_win.window();
        if w.is_visible() {
            crate::platform::dress_frame(w, Some(self.settings.current_chrome()));
        }
    }

    /// After a panel show or raise.
    fn redress_windows(&self) {
        self.redress_settings();
        self.redress_browse();
        self.redress_about();
    }

    /// The browse window wears the panel's colors, opaque, and a frame to match (its background is `Theme.head-bg`): the
    /// colors go on only when they changed, the frame is dressed again. Returns the frame's chrome.
    fn theme_browse(&self) -> window::Chrome {
        let (k, chrome) = browse_colors(&self.ctl.theme);
        self.browse.apply_theme(&k, chrome);
        chrome
    }

    /// Writes the browse window's frame to the state file (`AppState::update_state`) while it shows and moved since the
    /// last one kept (now, not on a thread: a quit may follow); as `remember_settings_spot`, a write that fails keeps
    /// it unsaved for the next hide.
    fn remember_browse_frame(&mut self) {
        if self.st.state_path.is_none() || !self.browse_win.window().is_visible() {
            return;
        }
        let Some(r) = outer_rect(self.browse_win.window()) else { return };
        let Some(frame) = placement::frame_of(&displays(), &r) else { return };
        if self.browse_frame.as_ref() == Some(&frame) {
            return;
        }
        if self.st.update_state(|s| s.browse.get_or_insert_with(Default::default).frame = Some(frame.clone())) {
            self.browse_frame = Some(frame);
        }
    }

    /// Writes the Settings window's spot to the state file (`AppState::update_state`) when it moved since the last one
    /// kept (now, not on a thread: a quit may follow). Without a state file, or a window winit hasn't made, it keeps
    /// nothing; a write that fails keeps it unsaved, and the next hide tries again.
    fn remember_settings_spot(&mut self) {
        if self.st.state_path.is_none() {
            return;
        }
        let Some(r) = outer_rect(self.settings_win.window()) else { return };
        let Some(spot) = placement::spot_of(&displays(), &r) else { return };
        if self.settings_spot.as_ref() == Some(&spot) {
            return;
        }
        if self.st.update_state(|s| s.settings_window = Some(spot.clone())) {
            self.settings_spot = Some(spot);
        }
    }

    /// Re-resolves the theme (the system appearance may have flipped while hidden) before the panel orders in, and
    /// the backdrop with it.
    fn refresh_theme(&self) {
        if let Some(ui) = self.ui.upgrade() {
            self.ctl.refresh_theme(&ui);
        }
        self.sync_backdrop();
    }

    /// Gives the panel host the backdrop for the theme as it last applied (`backdrop_for`): a blur below full opacity,
    /// in the palette's polarity. The host does nothing when it is unchanged.
    fn sync_backdrop(&self) {
        let t = &self.ctl.theme;
        self.panel.set_backdrop(backdrop_for(t.opacity(), t.dark()));
    }

    /// Gives the panel host the card's rect (`card-top`, `card-h` and the window's width) when it changed since the
    /// last call, so a blur under the card follows it. Called in the turn that moves the card, before its frame renders:
    /// before each render (the motion ticks), where a resize lands (`SeeThroughOps`) and on show; never from a
    /// deferred `changed` handler, which would leave the blur a frame behind the card. The window's height is in the
    /// key too: an unflipped view frames the blur from its bottom.
    fn sync_see_through(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let size = ui.window().size().to_logical(ui.window().scale_factor());
        let now = [ui.get_card_top(), ui.get_card_h(), size.width, size.height];
        if self.see_through.replace(Some(now)) != Some(now) {
            self.panel.set_card_rect(f64::from(now[0]), f64::from(now[1]), f64::from(now[2]));
        }
    }

    /// Remembers where the card is now (a no-op unless Remember mode).
    fn record_now(&self) {
        self.placement.record_screen_rect(&displays(), self.ctl.frame.rest());
    }

    /// Double-click on a grab surface: the card goes back to the default spot (and is remembered there).
    fn recenter(&mut self) {
        let ds = displays();
        let Some(t) = placement::recenter_target(&ds, (0, 0), self.ctl.frame.rest()) else { return };
        self.ctl.frame.placed(t.card, ds[t.display].work); // resizes to the new rest (with any claim still held)
        self.placement.record_screen_rect(&ds, t.card);
    }

    /// `shown`, then focus the editor (`focused`/`caret`) and arm the `frame` event for the next rendered frame.
    fn focus_and_trace(&self) {
        trace::log("shown");
        self.focus_ui();
        trace::log("focused");
        trace::log("caret");
        AWAIT_FRAME.store(true, Ordering::SeqCst);
        if let Some(ui) = self.ui.upgrade() {
            ui.window().request_redraw();
        }
    }

    /// Puts Slint keyboard focus in the editor; Esc and ⌘Q bubble up from it to the panel's key scope.
    fn focus_ui(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.invoke_focus_panel();
        }
    }

    /// Screenshot pre-capture and app-context lookup, each on a background thread, dropped if the show ended.
    fn spawn_show_hooks(&self) {
        let (gen, shot_gen) = (self.gen, self.st.show_ctx_begin(self.gen));
        let pid = self.focus.recorded_pid();
        let (st, live) = (self.st.clone(), self.live_gen.clone());
        // A screenshot brought back with a retained draft is the one pending: a precapture would replace it.
        let attached = self.ctl.compose.borrow().shot.is_some();
        std::thread::spawn(move || {
            if !attached && live.load(Ordering::SeqCst) == gen {
                capture::precapture(&st.shots, &*st.capturer, st.settings.get().precapture, shot_gen, chrono::Local::now().fixed_offset());
            }
        });
        let st = self.st.clone();
        std::thread::spawn(move || {
            if let Some(ctx) = pid.and_then(crate::platform::app_context) {
                st.show_ctx.set(gen, ctx); // dropped if the show ended or changed
            }
        });
    }
}

/// The backdrop for an effective panel opacity (`ThemeCtl::opacity`, 1.0 under Reduce transparency) and the palette's
/// polarity: a blur below full opacity, else none (at 100 no blur view exists).
fn backdrop_for(opacity: f64, dark: bool) -> Backdrop {
    if opacity < 1.0 {
        Backdrop::Blur { dark }
    } else {
        Backdrop::None
    }
}

/// A window's outer rect in placement units; `None` before winit has made it.
fn outer_rect(w: &slint::Window) -> Option<placement::Rect> {
    use slint::winit_030::WinitWindowAccessor;
    let logical = cfg!(target_os = "macos");
    let (pos, size, scale) = w.with_winit_window(|ww| (ww.outer_position().ok(), ww.outer_size(), ww.scale_factor()))?;
    let pos = pos?;
    Some(placement::rect_units((pos.x, pos.y), (size.width, size.height), scale, logical))
}

/// Where the Settings window first opens (no hide has left it anywhere yet this run): the saved spot clamped onto its
/// display (`placement::restore_spot`), else (none, or its display is gone) centered in the work area of the display
/// under the cursor (`placement::center_under_cursor`), by its outer size (the title bar too). `None` before winit has
/// made the window, or with no displays (Windows for now): the window system places it.
fn first_settings_spot(w: &slint::Window, saved: Option<&crate::statefile::WinSpot>) -> Option<slint::WindowPosition> {
    use slint::winit_030::WinitWindowAccessor;
    let logical = cfg!(target_os = "macos"); // placement units: logical points on macOS, physical pixels elsewhere
    let (size, scale) = w.with_winit_window(|ww| (ww.outer_size(), ww.scale_factor()))?;
    let size = placement::rect_units((0, 0), (size.width, size.height), scale, logical);
    let ds = displays();
    let (x, y) = match saved.and_then(|s| placement::restore_spot(&ds, s, size.w, size.h)) {
        Some(at) => at,
        None => placement::center_under_cursor(&ds, cursor().unwrap_or((0.0, 0.0)), size.w, size.h)?,
    };
    Some(if logical { slint::LogicalPosition::new(x as f32, y as f32).into() } else { slint::PhysicalPosition::new(x, y).into() })
}

/// The browse window's least and first size (its content, as `BrowseWindow` declares them).
const BROWSE_MIN: (i32, i32) = (720, 480);
const BROWSE_SIZE: (i32, i32) = (1040, 720);

/// Where and how big the browse window opens the first time this run: the state file's frame on its display, cut to fit
/// it (`placement::restore_frame`), else (none, or its display is gone) its first size centered under the cursor. The
/// frame is the outer one (the title bar too); the size given back is the content's. `None` before winit has made the
/// window, or with no displays (Windows for now): the window system places it.
fn first_browse_frame(w: &slint::Window, saved: Option<&crate::statefile::WinFrame>) -> Option<(slint::WindowPosition, slint::WindowSize)> {
    use slint::winit_030::WinitWindowAccessor;
    let logical = cfg!(target_os = "macos"); // placement units: logical points on macOS, physical pixels elsewhere
    let (outer, inner, scale) = w.with_winit_window(|ww| (ww.outer_size(), ww.inner_size(), ww.scale_factor()))?;
    let o = placement::rect_units((0, 0), (outer.width, outer.height), scale, logical);
    let i = placement::rect_units((0, 0), (inner.width, inner.height), scale, logical);
    let edges = ((o.w - i.w).max(0), (o.h - i.h).max(0));
    let units = |v: i32| if logical { v } else { (f64::from(v) * scale).round() as i32 };
    let outer_of = |(w, h): (i32, i32)| (units(w) + edges.0, units(h) + edges.1);
    let ds = displays();
    let r = match saved.and_then(|f| placement::restore_frame(&ds, f, outer_of(BROWSE_MIN))) {
        Some(r) => r,
        None => {
            let (w, h) = outer_of(BROWSE_SIZE);
            let (x, y) = placement::center_under_cursor(&ds, cursor().unwrap_or((0.0, 0.0)), w, h)?;
            Rect { x, y, w, h }
        }
    };
    let (cw, ch) = (r.w - edges.0, r.h - edges.1);
    Some(if logical {
        (slint::LogicalPosition::new(r.x as f32, r.y as f32).into(), slint::LogicalSize::new(cw as f32, ch as f32).into())
    } else {
        (slint::PhysicalPosition::new(r.x, r.y).into(), slint::PhysicalSize::new(cw.max(1) as u32, ch.max(1) as u32).into())
    })
}

/// The browse window's colors: the panel's effective tokens, opaque (`ThemeCtl::opaque_tokens`, as Settings wears
/// them), and its frame's chrome over its background.
fn browse_colors(theme: &ThemeCtl) -> (crate::theme::tokens::Tokens, window::Chrome) {
    let k = theme.opaque_tokens();
    (k, window::Chrome { dark: k.dark(), background: k.head_bg })
}

struct App {
    shell: Shell,
    host: AppHost,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// A see-through sync found the app busy and queued a retry on the next turn (`sync_see_through_now`).
    static SEE_THROUGH_RETRY: Cell<bool> = const { Cell::new(false) };
    /// Inputs raised while the app is already handling one (AppKit can notify synchronously from a hide).
    static QUEUE: RefCell<VecDeque<Input>> = const { RefCell::new(VecDeque::new()) };
}

/// Main thread only.
pub fn dispatch(i: Input) {
    QUEUE.with(|q| q.borrow_mut().push_back(i));
    pump();
}

/// Handles queued inputs (a no-op while an outer `pump` is already running).
fn pump() {
    APP.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return }; // an outer dispatch drains the queue
        let Some(app) = a.as_mut() else { return };
        while let Some(i) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
            let App { shell, host } = app;
            shell.handle(i, host);
            if i == Input::Quit {
                flush_before_exit(&host.ctl);
                crate::appstate::mark_index_closed(&host.ctl.st);
                let _ = host.settings.flush(); // a failure is printed; there is no window left to show it
                let _ = slint::quit_event_loop();
            }
        }
    });
}

/// The OS is about to exit the process (the menu bar's or the Dock's Quit: `terminate:`, which skips the event loop).
/// Quit through the queue now, so `pump`'s flush (`flush_before_exit`: the panel's drafts and the browse window's edit)
/// runs before the exit: there is no later loop turn.
fn will_terminate() {
    dispatch(Input::Quit);
}

/// Stores a pending draft autosave now, and gives the drafts waiting in memory another try; returns how many still wait.
fn flush_drafts(ctl: &Ctl) -> usize {
    ctl.sync_text();
    ctl.compose.borrow_mut().flush_autosave(&ctl.st);
    let waiting = service::retry_unsaved(&ctl.st);
    ctl.sync_waiting();
    waiting
}

/// A pending draft autosave would die with the process: store it now (`flush_drafts`), after the browse window's edit
/// (`BrowseCtl::flush_for_exit`: its save sent, and its text kept as a draft until that lands; Quit's hide of the
/// window already did it) and the panel's delete waiting for its Undo (`Ctl::trash_now`: committed here; Quit's hide of
/// the panel already did it). Then Quit waits for what the I/O worker was sent, up to `timeouts.save`
/// (`IoWorker::drain`: every write, a pin, a tag, a delete's commit or a panel save among them, runs before the process
/// goes), and the saves that came back but haven't landed land, with no event loop left to run their hop: the browse
/// window's (`BrowseCtl::land_came_back`: the draft its flush kept goes if the note has its text) and the panel's,
/// compose's and the note view's (`Ctl::land_came_back`: the draft kept of each goes if the note has it all). One still
/// out is left to its draft, which holds its text (and the screenshot it took as it went; for one carrying pictures,
/// its pictures too). Then Quit waits for the draft writer, up to `timeouts.draft` (`DraftWriter::flush`): an autosave
/// it was handed is written before the process goes, and its retry of the drafts waiting in memory runs first. The
/// pending autosave is stored after it (`flush_drafts`), so that direct write is the newest. What is still only in
/// memory then (the drafts waiting there, a text the last hide's dismissal kept nowhere) goes with the process: Quit
/// is never refused, so the log says so (never the text).
fn flush_before_exit(ctl: &Ctl) {
    let browse = BROWSE.with(|b| b.borrow().clone());
    if let Some(b) = &browse {
        b.flush_for_exit();
    }
    ctl.trash_now();
    if !ctl.st.io.drain(ctl.st.timeouts.save) {
        log::warn!("quit with a write still out on the notes folder: what it saves stays in its draft");
    }
    if let Some(b) = &browse {
        b.land_came_back();
    }
    ctl.land_came_back();
    if ctl.compose.borrow().attaching() {
        log::warn!("quit while a save carrying pictures is still out: the draft its hide kept stays");
    }
    if !ctl.st.draft_writer.flush(ctl.st.timeouts.draft) {
        log::warn!("quit with a draft autosave still being written: the draft written before it stays");
    }
    let waiting = flush_drafts(ctl);
    if waiting > 0 {
        log::error!("quit with {waiting} drafts that couldn't be written anywhere: they are lost");
    }
    if ctl.compose.borrow().retained.is_some() {
        log::error!("quit with the panel's text that couldn't be written anywhere: it is lost");
    }
}

/// After a wake or a volume mount, on a worker: the notes folder may be back. The drafts waiting in memory get another
/// try (`service::retry_unsaved`), and the menu-bar icon's warning for them follows on the main thread
/// (`Ctl::sync_waiting`); then the folder is scanned again (`watch::refresh`, which also indexes what failed to), and
/// OCR sweeps what is still pending (`OcrQueue::sweep_again`).
fn after_wake(st: &Arc<AppState>, notify: impl Fn() + Send + Clone + 'static) {
    service::retry_unsaved(st);
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
            ctl.sync_waiting();
        }
    });
    crate::watch::refresh(st, notify);
    if let Some(q) = st.ocr_jobs.get() {
        q.sweep_again();
    }
}

/// The line under Launch at login while macOS waits for the user to allow the login item.
const LOGIN_APPROVAL: &str = "Allow Nōtrino in System Settings › General › Login Items";

/// The opacity row's note while the system asks for Reduce transparency (`ThemeCtl::opacity` is 1.0 then).
const REDUCE_TRANSPARENCY_NOTE: &str = "Reduce transparency is on in System Settings, so the panel stays opaque.";

/// Why the notes folder row refused a folder the app couldn't launch with.
const UNWRITABLE_FOLDER: &str = "Choose a folder Nōtrino can write to";

/// Why the menu-bar icon switch refused to hide the icon.
const ICON_STAYS: &str = "The icon stays while the Open Nōtrino shortcut isn't working";

/// The folder row's note once Relaunch couldn't start a new Nōtrino.
const RELAUNCH_FAILED_NOTE: &str = "Couldn't relaunch · quit and open Nōtrino again";

/// The settings store's way into the running app: stores the settings (and the draft limits), pushes them into the
/// panel and the browse window's rows, and gives the shell and the host the window behavior and the placement mode.
/// "Reveal" opens the settings file's folder. A new shortcut registers before the store keeps it (`admit`), a reload or
/// Reset all (`"*"`) takes both from the settings again, and a shortcut row's note says why the file's chord isn't
/// live. A new notes folder is kept only if the app could launch with it and save notes there (the default folder
/// always: launch makes it), and after a launch fallback the folder row's note says which folder is in use. Launch at
/// login is the login item's: read from it, set in it, and its row's note asks for approval or says why it can't work.
/// Every change ends by showing or hiding the menu-bar icon (`TraySwitch::sync`), and the icon can't be switched off
/// while Open Nōtrino isn't working.
pub(crate) struct AppApply {
    ctl: Rc<Ctl>,
    dir: PathBuf,
    hotkeys: Rc<HotkeyCtl>,
    login: Box<dyn LoginItem>,
    tray: Rc<TraySwitch>,
    /// The login item's state as the last redraw of the rows read it: `begin_rows` replaces it, `os_set` forgets it (a live read follows).
    login_seen: RefCell<Option<LoginState>>,
}

impl AppApply {
    /// The login item's state: the one kept for this redraw, else a live read.
    fn login_state(&self) -> LoginState {
        self.login_seen.borrow().clone().unwrap_or_else(|| self.login.state())
    }

    pub(crate) fn new(ctl: Rc<Ctl>, settings_path: &Path, hotkeys: Rc<HotkeyCtl>, login: Box<dyn LoginItem>, tray: Rc<TraySwitch>) -> Self {
        let dir = settings_path.parent().map(Path::to_path_buf).unwrap_or_default();
        AppApply { ctl, dir, hotkeys, login, tray, login_seen: RefCell::new(None) }
    }
}

impl crate::settings::Apply for AppApply {
    fn apply(&self, id: &str, s: &notrino_core::Settings) {
        match id {
            "reveal_settings" => {
                crate::platform::reveal(&self.dir);
                return;
            }
            // Before `logfile::init` there is no log folder: nothing to show.
            "reveal_log" => {
                if let Some(dir) = crate::logfile::dir() {
                    crate::platform::reveal(dir);
                }
                return;
            }
            // Settings asks first, then resets through `SettingsStore::reset_all` (which applies `"*"`).
            "reset_all" => return,
            _ => {}
        }
        if id == "*" {
            self.hotkeys.sync(s);
        }
        self.ctl.st.set_settings(s.clone());
        self.ctl.apply_settings(s);
        // The browse window's rows, open or not, at once.
        if let Some(b) = BROWSE.with(|b| b.borrow().clone()) {
            b.set_row_pictures(s.row_pictures);
        }
        if let Some(u) = UPDATES.with(|u| u.borrow().clone()) {
            u.set_auto(s.check_updates);
        }
        let (behavior, position) = (s.window_behavior, s.panel_position);
        // Deferred when the app is busy (a reload while Settings opens, inside `pump`).
        with_app(move |app| {
            app.shell.set_behavior(behavior);
            app.host.panel.set_behavior(behavior);
            app.host.placement.set_mode(position);
            app.host.sync_backdrop(); // the opacity or the palette's polarity may have changed
            app.host.theme_browse(); // and the colors the browse window wears
        });
        self.tray.sync(s, &self.hotkeys, self.ctl.st.forces_icon());
    }

    /// One redraw of the rows asks the OS about the login item once, for `note` and `os_get`.
    fn begin_rows(&self) {
        *self.login_seen.borrow_mut() = Some(self.login.state());
    }

    /// A shortcut registers before it is kept. Once it has, a note on the other shortcut may be out of date (the file
    /// gave it the chord this one just let go), so both are taken from the file again. A notes folder is kept only if
    /// the app could launch with it and save notes there (`folder::admit`). The menu-bar icon stays on while Open
    /// Nōtrino isn't working: it is then the only way into the app.
    fn admit(&self, id: &str, s: &notrino_core::Settings) -> Result<(), String> {
        let (slot, accel) = match id {
            "hotkey" => (Slot::Open, &s.hotkey),
            "hotkey_screenshot" => (Slot::Shot, &s.hotkey_screenshot),
            "root" => {
                let default = notrino_core::Settings::default().root;
                return if crate::folder::admit(&s.root, &default) { Ok(()) } else { Err(UNWRITABLE_FOLDER.into()) };
            }
            "menu_bar_icon" => {
                return if !s.menu_bar_icon && self.hotkeys.error(Slot::Open).is_some() { Err(ICON_STAYS.into()) } else { Ok(()) };
            }
            _ => return Ok(()),
        };
        self.hotkeys.set(slot, accel)?;
        if self.hotkeys.error(slot.other()).is_some() {
            self.hotkeys.sync(s);
        }
        Ok(())
    }

    /// The icon switch was refused because Open Nōtrino wasn't working: once it works, the refusal is out of date.
    fn refusal_stands(&self, id: &str) -> bool {
        id != "menu_bar_icon" || self.hotkeys.error(Slot::Open).is_some()
    }

    fn note(&self, id: &str) -> Option<String> {
        match id {
            // A relaunch that couldn't start first; then, only while the stored folder is still the unavailable one
            // (a pick stored since waits for a relaunch), the fallback.
            "root" => {
                if RELAUNCH_FAILED.load(Ordering::SeqCst) {
                    return Some(RELAUNCH_FAILED_NOTE.into());
                }
                let st = &self.ctl.st;
                Some(crate::folder::note(fallen_back_from(st)?, st.store.root(), notrino_core::places::home_dir().as_deref()))
            }
            "hotkey" => self.hotkeys.error(Slot::Open),
            "hotkey_screenshot" => self.hotkeys.error(Slot::Shot),
            "appearance.opacity" => self.ctl.theme.reduce_transparency().then(|| REDUCE_TRANSPARENCY_NOTE.into()),
            // Background work that keeps failing (`Health::line`).
            "reveal_log" => self.ctl.st.health.line(),
            "launch_at_login" => match self.login_state() {
                LoginState::NeedsApproval => Some(LOGIN_APPROVAL.into()),
                LoginState::Unavailable(why) => Some(why),
                LoginState::On | LoginState::Off => None,
            },
            _ => None,
        }
    }

    /// Launch at login is on while registered, approved or not (the note asks for the approval).
    fn os_get(&self, id: &str) -> Option<String> {
        (id == "launch_at_login").then(|| matches!(self.login_state(), LoginState::On | LoginState::NeedsApproval).to_string())
    }

    /// A registration that fails into waiting for approval (the user turned Nōtrino off in Login Items) is not a
    /// refusal: the row reads on, and its note asks for the approval. Any other refusal is logged with the OS's words,
    /// and the row says so in the policy's (`SET_FAILED`); an item that can't work here gives its own reason.
    fn os_set(&self, id: &str, raw: &str) -> Result<(), String> {
        match (id, raw) {
            ("launch_at_login", "true" | "false") => {
                let on = raw == "true";
                self.login_seen.take();
                self.login.set(on).or_else(|e| match self.login.state() {
                    LoginState::NeedsApproval if on => Ok(()),
                    LoginState::Unavailable(why) => Err(why),
                    _ => {
                        log::warn!("launch at login couldn't be turned {}: {e}", if on { "on" } else { "off" });
                        Err(SET_FAILED.into())
                    }
                })
            }
            ("launch_at_login", _) => Err(format!("{id}: {raw:?}")),
            _ => Err(NOT_AVAILABLE.into()),
        }
    }
}

/// The configured notes folder launch fell back from, while it is still the stored one (the folder row says so).
fn fallen_back_from(st: &AppState) -> Option<&Path> {
    st.unavailable_root.as_deref().filter(|w| crate::folder::same(&st.settings.get().root, w))
}

/// What Settings' About section shows of this app and `st`: the version and build, the system, where the notes folder in
/// use, the index and picture cache (the folder holding the index file, where the thumbnails live too; left out only when
/// there is no index file, `index_path` `None`), the drafts (`AppState::drafts_dir`) and the log file are, and the
/// project's page (`CARGO_PKG_REPOSITORY`, empty until it is set). A note count isn't among them: none is kept that the
/// main thread could read without asking the index.
pub(crate) fn about_info(st: &AppState) -> crate::settings::about::AboutInfo {
    use crate::settings::about::{system_line, AboutInfo, Build, Place};
    let os = crate::platform::os_info();
    let mut places = vec![Place { label: "Notes folder", path: st.store.root().to_path_buf() }];
    if let Some(dir) = st.index_path.as_deref().and_then(Path::parent) {
        places.push(Place { label: "Index and picture cache", path: dir.to_path_buf() });
    }
    places.push(Place { label: "Drafts", path: st.drafts_dir() });
    places.push(Place { label: "Log file", path: crate::logfile::current_file() });
    AboutInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        build: Build::stamped(),
        system: system_line(os.name, &os.version, os.arch),
        places,
        repository: env!("CARGO_PKG_REPOSITORY").into(),
        home: notrino_core::places::home_dir(),
    }
}

/// What the folder row's Reveal shows for the stored folder `stored`: the folder in use while the row says the stored
/// one isn't available, else `stored`.
pub(crate) fn reveal_target(st: &AppState, stored: &Path) -> PathBuf {
    match fallen_back_from(st) {
        Some(_) => st.store.root().to_path_buf(),
        None => stored.to_path_buf(),
    }
}

/// What Settings runs as a shortcut recording starts (true) and ends (false): the global shortcuts step aside while one
/// is being recorded, so pressing a live one records it instead of opening the panel, and come back after. Open
/// Nōtrino's chord may not come back (another app took it meanwhile), so the menu-bar icon is synced then.
pub(crate) fn recording_hook(h: Rc<HotkeyCtl>, tray: Rc<TraySwitch>, st: Arc<AppState>) -> impl Fn(bool) {
    move |on| {
        if on {
            h.suspend();
        } else {
            h.resume();
            tray.sync(&st.settings.get(), &h, st.forces_icon());
        }
    }
}

/// Starts a new Nōtrino in this one's place: `prep` stores what is pending and lets go of what the new one takes (the
/// shortcuts, the icon), then `spawn` starts it. A spawn that fails is logged, and `undo` takes those back, so this
/// one goes on as before. `Some(true)` when the new one started (`started` is set then, and this one quits next),
/// `Some(false)` when it didn't. Once `started` is set, a second press does nothing: `None`.
pub(crate) fn relaunch_now(started: &AtomicBool, prep: impl FnOnce(), spawn: impl FnOnce() -> std::io::Result<()>, undo: impl FnOnce()) -> Option<bool> {
    if started.load(Ordering::SeqCst) {
        return None;
    }
    prep();
    match spawn() {
        Ok(()) => {
            started.store(true, Ordering::SeqCst);
            Some(true)
        }
        Err(e) => {
            log::error!("couldn't relaunch: {e}");
            undo();
            Some(false)
        }
    }
}

/// A relaunch's last step before the spawn: the new Nōtrino registers the same shortcuts and shows its own icon, so this
/// one lets go of both. The icon hides through the switch, so `take_back` can show it again.
fn let_go(h: &HotkeyCtl, tray: &TraySwitch) {
    h.suspend();
    tray.show(false);
}

/// A failed relaunch's undo: the shortcuts come back, then the icon as `TraySwitch::sync` says for `s` and `forced`.
fn take_back(h: &HotkeyCtl, tray: &TraySwitch, s: &notrino_core::Settings, forced: bool) {
    h.resume();
    tray.sync(s, h, forced);
}

pub(crate) use crate::appstate::tray_wanted;

/// Shows or hides the menu-bar icon through its sink (the tray icon in the app, a log in tests), telling it only when
/// that changes. It shows while the last `show` (`sync`) asked for it (the setting, a broken Open Nōtrino, or an icon
/// forced on for the session) or the `Toaster` holds it on (a toast that must be seen, or a pinned line). Main thread.
pub(crate) struct TraySwitch {
    sink: RefCell<Option<Box<dyn Fn(bool)>>>,
    /// What the sink was last told, since it was set.
    shown: Cell<Option<bool>>,
    /// What the last `show` asked for.
    wanted: Cell<bool>,
    /// The `Toaster` holds the icon on: while a toast that must be seen shows, or a line is pinned (drafts waiting in
    /// memory).
    held: Cell<bool>,
}

impl TraySwitch {
    /// Nothing is shown or hidden until `set_sink`.
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(TraySwitch { sink: RefCell::new(None), shown: Cell::new(None), wanted: Cell::new(false), held: Cell::new(false) })
    }

    /// Where `show` goes from now on; the next `show` reaches it whatever it asks for.
    pub(crate) fn set_sink(&self, f: impl Fn(bool) + 'static) {
        *self.sink.borrow_mut() = Some(Box::new(f));
        self.shown.set(None);
    }

    /// Shows (true) or hides the icon, unless the `Toaster` holds it on; the sink hears only a change.
    pub(crate) fn show(&self, on: bool) {
        self.wanted.set(on);
        self.apply();
    }

    /// The `Toaster` holds the icon on (true) while a toast that must be seen or a pinned line shows, or lets it go back
    /// to what `show` asked for.
    pub(crate) fn hold(&self, on: bool) {
        self.held.set(on);
        self.apply();
    }

    fn apply(&self) {
        let on = self.wanted.get() || self.held.get();
        if self.shown.replace(Some(on)) == Some(on) {
            return;
        }
        if let Some(f) = self.sink.borrow().as_ref() {
            f(on);
        }
    }

    /// Shows the icon when `tray_wanted` says so for `s`, `h`'s Open Nōtrino and `forced`, else hides it.
    pub(crate) fn sync(&self, s: &notrino_core::Settings, h: &HotkeyCtl, forced: bool) {
        self.show(tray_wanted(s, h.error(Slot::Open).is_some(), forced));
    }

    /// `sync` before the shortcuts are attached, taking Open Nōtrino as working: a switched-off icon hides at once, and
    /// the `sync` once they are attached shows it again if Open Nōtrino is broken.
    pub(crate) fn sync_unattached(&self, s: &notrino_core::Settings, forced: bool) {
        self.show(tray_wanted(s, false, forced));
    }
}

/// The system appearance flipped (Dark ↔ Light) — while Settings is open too, not only before a show. The panel
/// re-resolves (a no-op when nothing changes for it), and under "Theme: System" the Settings window's edit slot follows
/// the mode now showing, which recolors it. A slot that stays put redraws nothing there, so text half typed in an
/// open color field survives.
pub(crate) fn on_system_appearance(ctl: &Ctl, panel: &PanelWindow, sc: &SettingsCtl) {
    ctl.refresh_theme(panel);
    // Under System, the palette's polarity follows the mode; the browse window wears the panel's colors.
    with_app(|app| {
        app.host.sync_backdrop();
        app.host.theme_browse();
    });
    if sc.store().settings().appearance.mode == notrino_core::ThemeMode::System {
        sc.follow_showing_mode();
    }
}

/// Calls `on_system_appearance` whenever the panel's `Palette.color-scheme` changes (winit's `ThemeChanged` changes it).
pub(crate) fn connect_system_appearance(ctl: &Rc<Ctl>, panel: &PanelWindow, sc: &Rc<SettingsCtl>) {
    let (c, p, s) = (ctl.clone(), panel.as_weak(), sc.clone());
    panel.on_system_appearance_changed(move || {
        if let Some(p) = p.upgrade() {
            on_system_appearance(&c, &p, &s);
        }
    });
}

/// `AppHost::sync_see_through`, once the app is built. While it is handling an input (borrowed), one retry is queued
/// for the next turn of the event loop (a zero-delay timer; one at most waits), so the blur's frame never stays stale
/// until an unrelated render.
fn sync_see_through_now() {
    let busy = APP.with(|a| match a.try_borrow() {
        Ok(a) => {
            if let Some(app) = a.as_ref() {
                app.host.sync_see_through();
            }
            false
        }
        Err(_) => true,
    });
    if busy && !SEE_THROUGH_RETRY.with(|r| r.replace(true)) {
        slint::Timer::single_shot(Duration::ZERO, || {
            SEE_THROUGH_RETRY.with(|r| r.set(false));
            sync_see_through_now();
        });
    }
}

/// The panel host as `FrameCtl` drives it, plus `sync_see_through` once each resize lands: in the host's block that
/// issued the `setFrame:`, after `FrameCtl` re-anchored the card, so a blur under the card moves with the window in the
/// same Core Animation transaction and never shows in new headroom.
struct SeeThroughOps(Rc<PanelHost>);

impl WindowOps for SeeThroughOps {
    fn frame(&self) -> Rect {
        WindowOps::frame(&*self.0)
    }
    fn resize(&self, frame: Rect, after: Box<dyn FnOnce()>) {
        self.0.resize(
            frame,
            Box::new(move || {
                after();
                sync_see_through_now();
            }),
        );
    }
    fn begin_drag(&self) -> bool {
        self.0.begin_drag()
    }
    fn adopt_frame(&self) {
        self.0.adopt_frame()
    }
    fn invalidate_shadow(&self) {
        self.0.invalidate_shadow()
    }
    fn work_area(&self, card: Rect) -> Option<Rect> {
        self.0.work_area(card)
    }
    fn conceal(&self) {
        self.0.conceal()
    }
    fn order_out(&self) {
        self.0.order_out()
    }
}

/// Runs `f` on the app, or defers it to the event loop if the app is busy handling an input.
fn with_app(f: impl FnOnce(&mut App) + Send + 'static) {
    let busy = APP.with(|a| match a.try_borrow_mut() {
        Ok(mut g) => {
            if let Some(app) = g.as_mut() {
                f(app);
            }
            None
        }
        Err(_) => Some(f),
    });
    if let Some(f) = busy {
        let _ = slint::invoke_from_event_loop(move || with_app(f));
    }
}

/// Every notice but a success is logged (an `AppError` behind it was logged in full where it became the notice).
fn log_notice(n: &Notice) {
    if !matches!(n, Notice::Success(_) | Notice::Saved) {
        log::warn!("notice: {}", n.text());
    }
}

/// Makes `model` hold exactly `items`, changing rows in place.
fn sync_rows(model: &slint::VecModel<crate::TagItem>, items: Vec<crate::TagItem>) {
    use slint::Model;
    let n = items.len();
    for (i, it) in items.into_iter().enumerate() {
        if i < model.row_count() {
            model.set_row_data(i, it);
        } else {
            model.push(it);
        }
    }
    while model.row_count() > n {
        model.remove(model.row_count() - 1);
    }
}

/// Fits a thumbnail inside the chip's 160x64 box like the WebKit panel: never upscaled, aspect kept.
pub fn fit_thumb(w: u32, h: u32) -> (f32, f32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let s = (160.0 / w).min(64.0 / h).min(1.0);
    ((w * s).round(), (h * s).round())
}

fn decode_thumb(shot: &ShotDto) -> Option<(slint::Image, f32, f32)> {
    use base64::Engine;
    let b64 = shot.thumb.strip_prefix("data:image/png;base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let img = image::load_from_memory(&bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    let (fw, fh) = fit_thumb(w, h);
    Some((slint::Image::from_rgba8(buf), fw, fh))
}

/// Binds the compose view-model to the Slint panel: UI callbacks in, properties out.
pub(crate) struct Ctl {
    me: RcWeak<Ctl>,
    pub(crate) st: Arc<AppState>,
    compose: Rc<RefCell<Compose>>,
    ui: slint::Weak<PanelWindow>,
    /// The panel is showing: true from `fresh_show`, false from `AppHost::hide`. Where a timed notice goes.
    pub(crate) visible: Cell<bool>,
    /// Runs autosave and expires the timed notice while either is pending.
    timer: slint::Timer,
    pub(crate) spelling: Rc<Spelling>,
    /// Multi-step edits (⌘B, a spelling pick) that ⌘Z undoes in one go.
    groups: RefCell<UndoGroups>,
    /// True while `Ctl` itself edits the text, so `on_edited` does not mistake that for typing.
    applying: Cell<bool>,
    /// The history drawer above the editor: scroll phases, keys, paging.
    pub(crate) history: Rc<HistoryCtl>,
    /// The router: nav stack, view switching, keys.
    pub(crate) nav: Rc<NavCtl>,
    /// The window frame: claims room for the drawer before it shows, releases it after it closed.
    pub(crate) frame: Rc<FrameCtl>,
    /// The search view (the router drives it).
    pub(crate) search: Rc<SearchCtl>,
    /// The live theme: `[appearance]` resolved against the system mode.
    pub(crate) theme: ThemeCtl,
    /// The note view (the router drives it): edit and append buffers, leave drafts.
    note: Rc<NoteCtl>,
    /// The `#` popup: the tags loaded when it opened, and the rows it shows now.
    tags: RefCell<TagState>,
    /// Where notices for the menu-bar icon go: the tray in the app (set once the tray exists), a capture in tests.
    toast_sink: RefCell<Rc<dyn Fn(&Notice)>>,
    /// Where the warning for drafts waiting in memory goes (`sync_waiting`): the line to pin on the menu-bar icon, or
    /// `None` once they are written. The tray's `Toaster` in the app.
    waiting_sink: RefCell<WaitingSink>,
    /// What `waiting_sink` was last told: drafts wait (true) or not. `None` until the first `sync_waiting` after the sink
    /// was set.
    waiting_shown: Cell<Option<bool>>,
    /// While a note save runs, the note view's notices wait here: a save that hides the panel puts them on the icon,
    /// after the hide.
    deferred: RefCell<Option<Vec<Notice>>>,
    /// What a press on a grab surface reads and does outside the panel.
    drag_hooks: RefCell<DragHooks>,
    /// When the last recenter ran, so mousedown (click count 2) and the double-click event count once.
    last_recenter: Cell<Option<Instant>>,
    /// What ⌘, and the ⋯ menu's Settings row run: open Settings in the app, a count in tests.
    settings_hook: RefCell<Rc<dyn Fn()>>,
    /// Asks the app to change a setting (id, raw value) the way a Settings row does.
    setting_hook: RefCell<Rc<dyn Fn(&str, &str)>>,
    /// What ⌘⇧B, the footer's browse button and the ⋯ menu's Browse notes row run: open the browse window in the app.
    browse_hook: RefCell<Rc<dyn Fn()>>,
    /// What a `notrino://` link runs with its page (`page_link_hook` in the app).
    page_hook: RefCell<Rc<dyn Fn(PageUri)>>,
    /// What Resolve… runs with its note: Browse opens at the Conflicts page (`conflicts_link_hook` in the app).
    conflicts_hook: RefCell<ConflictsHook>,
    /// What a link in a note read in the panel runs when Browse opens for it (`browse_link_hook` in the app).
    browse_link_hook: RefCell<Rc<dyn Fn(BrowseLink)>>,
    /// What runs once a save from the panel (compose, an edit or an append) is in the index, on the thread that indexed
    /// it: the browse window reloads its page (`browse_notes_changed`, through the event loop).
    notes_hook: RefCell<service::Indexed>,
    /// The time a test fixed (`set_now`); `None`: the system clock. See `now`.
    clock: Cell<Option<DateTime<FixedOffset>>>,
    /// Where pictures come in from for "Attach Picture…" and a paste: the system's dialog and pasteboard in the app.
    ways_in: RefCell<attach::WaysIn>,
    /// Tells the Shell the picture dialog opened (true) or closed (false) on the panel (`Input::PickerOpened`,
    /// `Input::PickerClosed` in the app; tests record).
    picker_hook: RefCell<Rc<dyn Fn(bool)>>,
    /// Where a compose save sent goes, with its number and the text and pictures it saves: in the app, into
    /// `came_back` once it comes back, and on through the event loop to `land_came_back`; tests may hold it.
    late_hook: RefCell<LateHook>,
    /// The panel's saves that came back (on the thread they ran on) and haven't landed yet (`land_came_back`): compose's
    /// (`late_hook`) and the note view's (`NoteCtl::set_on_late`), in the order they came back.
    came_back: Arc<std::sync::Mutex<Vec<CameBack>>>,
    /// Where a delete's commit still out goes once it is done (`commit_trash`): through the event loop to the panel's
    /// `Ctl` in the app (`panel_trash::event_loop_hop`), a channel in tests.
    trash_hop: RefCell<panel_trash::TrashHop>,
    /// The slash paths of the notes whose delete waits (or whose commit is still out): left out of Recent and search
    /// (`hide_note`, `unhide_note`).
    trash_hidden: RefCell<HashSet<String>>,
    /// The slash paths of the notes whose delete waits in browse (or whose commit is still out there): left out of
    /// Recent and search too (`other_trash`).
    browse_hidden: RefCell<HashSet<String>>,
    /// Where the news of the panel's delete goes (`TrashNews`: begun, ended): browse's `BrowseCtl::other_trash` in the
    /// app (`wire_trash_news`), nowhere until it is set.
    trash_news: RefCell<Rc<dyn Fn(TrashNews)>>,
    /// Runs a screenshot (`ShotJob`): compose's (`start_capture`) or the note's being edited (`shot_into_note`). A thread
    /// of its own, then the event loop in the app (`shot_on_thread`); tests hold it until they run it.
    shot_runner: RefCell<ShotRunner>,
    /// A screenshot for the note being edited is out (`shot_into_note`): a press meanwhile starts none.
    shot_out: Cell<bool>,
    /// The line a show says once, if any: the ready update's (`UpdateCtl::take_ready_hint`, through
    /// `connect_ready_hint`); none until it is set.
    ready_hint: RefCell<Rc<dyn Fn() -> Option<String>>>,
    /// What the footer line's Restart runs: `UpdateCtl::restart` (`connect_ready_hint`).
    restart_hook: RefCell<Rc<dyn Fn()>>,
}

/// A screenshot taken off the main thread, and what its result then does on the main thread: compose's
/// (`service::capture_logic`) or the note's being edited (`service::capture_for_note`). Shaped as a copy job
/// (`attach::CopyJob`), so tests hold both kinds the same way (`attach::Held`).
type ShotJob = Box<dyn FnOnce(&AppState) -> attach::Landed<Ctl> + Send>;

/// What runs a `ShotJob` (`Ctl::shot_runner`).
type ShotRunner = Rc<dyn Fn(ShotJob)>;

/// The app's `ShotRunner`: each screenshot on a thread of its own (it can take seconds), its result back through the
/// event loop to the panel's `Ctl`.
fn shot_on_thread(st: Arc<AppState>) -> ShotRunner {
    Rc::new(move |job: ShotJob| {
        let st = st.clone();
        std::thread::spawn(move || {
            let landed = job(&st);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
                    landed(&ctl);
                }
            });
        });
    })
}

/// What `Ctl::late_hook` is given: a compose save sent, its number, and the text and pictures it saves.
type LateHook = Rc<dyn Fn(u64, Sent, String, Vec<PictureSource>)>;

/// A panel save that came back and hasn't landed yet (`Ctl::came_back`).
enum CameBack {
    /// A compose save: its number, the text and pictures it saved, and its result.
    Compose(u64, String, Vec<PictureSource>, Result<Saved, AppError>),
    /// A save from the note view: its number and its result.
    Note(u64, Result<Wrote, AppError>),
}

/// On the thread a panel save ran on: `back` is kept with the others that came back, and the event loop lands them
/// (`Ctl::land_came_back`; Quit lands them too, with no event loop left).
fn came_back_later(back: &std::sync::Mutex<Vec<CameBack>>, b: CameBack) {
    back.lock().unwrap_or_else(|e| e.into_inner()).push(b);
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
            ctl.land_came_back();
        }
    });
}

/// Where pictures picked in the panel go, as `Ctl::picked_for` reads it when the dialog opens and again when it closes:
/// once it changed, they aren't attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PickedFor {
    to: PicturesTo,
    /// The panel's show (`Compose::show_seq`).
    show: u64,
    /// For the note being edited, what the editor showed (`NoteCtl::shows`).
    note: Option<u64>,
}

/// The panel's picture dialog is up: the Shell was told as it opened (its losing the keyboard to the dialog is no click
/// away), and is told it closed when this goes, with the dialog's answer or without one.
struct PickerOpen(Rc<dyn Fn(bool)>);

impl PickerOpen {
    fn new(hook: Rc<dyn Fn(bool)>) -> PickerOpen {
        hook(true);
        PickerOpen(hook)
    }
}

impl Drop for PickerOpen {
    fn drop(&mut self) {
        (self.0)(false);
    }
}

/// Where pictures coming into the panel (picked or pasted) go (`Ctl::pictures_go_to`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PicturesTo {
    /// Compose's chips: compose and the history drawer, and an append, which saves them.
    Compose,
    /// The note being edited, after the caret's line.
    Note,
}

/// Where `Ctl::sync_waiting` sends the line to pin on the menu-bar icon (`None`: unpin it).
type WaitingSink = Rc<dyn Fn(Option<&str>)>;

/// What Resolve… runs with its note (`Ctl::open_conflicts`).
type ConflictsHook = Rc<dyn Fn(Option<&Path>)>;

/// What a press on a grab surface needs from outside the panel: the app reads AppKit and the placement store, tests
/// count.
pub(crate) struct DragHooks {
    /// Click count of the mouse event being handled (2 on a double click, by the system's own timing).
    pub(crate) click_count: Rc<dyn Fn() -> i64>,
    /// The card back at the default spot (and remembered there).
    pub(crate) recenter: Rc<dyn Fn()>,
    /// Remember where the card is now (Remember mode).
    pub(crate) record: Rc<dyn Fn()>,
}

impl Default for DragHooks {
    fn default() -> Self {
        DragHooks {
            click_count: Rc::new(crate::platform::window_host::click_count),
            recenter: Rc::new(|| with_app(|app| app.host.recenter())),
            record: Rc::new(|| with_app(|app| app.host.record_now())),
        }
    }
}

/// Most rows the `#` popup shows.
const TAG_ROWS: usize = 8;
// One popup, sized for one row limit in every mode.
const _: () = assert!(TAG_ROWS == linkpick::MAX_ROWS);

/// Which opener the one popup serves: a `#` tag, an `app:` / `project:` name in search (for that operator), or a `[[` /
/// `@@` link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PopupMode {
    #[default]
    Tag,
    Name(NameOp),
    Link,
}

impl PopupMode {
    /// What its rows are, as the popup's accessible name says (`TagPopup`'s `names`; a link picker names its own).
    fn names(self) -> &'static str {
        match self {
            PopupMode::Tag | PopupMode::Link => "Tag",
            PopupMode::Name(NameOp::App) => "App",
            PopupMode::Name(NameOp::Project) => "Project",
        }
    }
}

/// The text the editing tools act on (`Ctl::editing`): the single editor's (`run` `None`), or a column run's, with its
/// selection from `anchor` to `caret` (bytes).
struct Editing {
    run: Option<usize>,
    text: String,
    anchor: usize,
    caret: usize,
}

/// What the popup holds between keystrokes. The tags and the names load once per opening; the link sources once per
/// link query.
#[derive(Default)]
struct TagState {
    mode: PopupMode,
    cache: Vec<service::TagCountDto>,
    shown: Vec<service::TagCountDto>,
    /// Name mode: the `(name, detail)` of each name its operator completes, and the names shown.
    name_cache: Vec<(String, String)>,
    names: Vec<String>,
    /// Link mode: the opener of the query `sources` were loaded for, kept while that query lasts, open or closed
    /// (`Ctl::forget_link_sources` ends it); `sources` is `None` when that load failed.
    loaded_for: Option<usize>,
    sources: Option<linkpick::Sources>,
    /// Link mode: the rows shown, and the query they are for (`link_query`'s answer).
    picks: Vec<linkpick::PickRow>,
    link_at: Option<(usize, String)>,
    rows: Option<Rc<slint::VecModel<crate::TagItem>>>,
    /// How many times the link sources were loaded.
    #[cfg(test)]
    loads: usize,
}

impl TagState {
    /// The rows the popup shows now (0 on the hint row).
    fn len(&self) -> usize {
        match self.mode {
            PopupMode::Tag => self.shown.len(),
            PopupMode::Name(_) => self.names.len(),
            PopupMode::Link => self.picks.len(),
        }
    }
}

thread_local! {
    static CTL: RefCell<Option<Rc<Ctl>>> = const { RefCell::new(None) };
    /// The browse window's ctl, as `CTL` holds the panel's.
    static BROWSE: RefCell<Option<Rc<BrowseCtl>>> = const { RefCell::new(None) };
    /// The picture viewer's ctl, as `BROWSE` holds the browse window's.
    static VIEWER: RefCell<Option<Rc<ViewerCtl>>> = const { RefCell::new(None) };
    /// The updater (`connect_updates`), which a change of the `check_updates` setting reaches (`AppApply::apply`).
    static UPDATES: RefCell<Option<Rc<UpdateCtl>>> = const { RefCell::new(None) };
    /// Polls the stalled lines (`service::poll_stalled`) while one is listed (`stall_poll`).
    static STALL_TIMER: slint::Timer = slint::Timer::default();
}

/// How often the stalled lines are polled while one is listed.
const STALL_POLL: Duration = Duration::from_millis(100);

/// A stalled line was listed (`service::when_stalled`): the poll timer runs every `STALL_POLL`
/// (`service::poll_stalled`) until none is listed.
fn stall_poll() {
    STALL_TIMER.with(|t| {
        if t.running() {
            return;
        }
        t.start(slint::TimerMode::Repeated, STALL_POLL, || {
            service::poll_stalled();
            if !service::stalls_listed() {
                STALL_TIMER.with(slint::Timer::stop);
            }
        });
    });
}

impl Ctl {
    fn new(st: Arc<AppState>, ui: &PanelWindow, checker: Box<dyn crate::spell::SpellChecker>, motion: &MotionConfig) -> Rc<Self> {
        let history = HistoryCtl::new(st.clone(), ui.as_weak(), motion);
        let frame = FrameCtl::new(ui.as_weak(), motion, history.clone());
        let nav = NavCtl::new(st.clone(), ui.as_weak(), history.clone());
        nav.set_frame(frame.clone());
        // The one source of the shared view feel (`[views]`): search and note both fade and slide by it.
        ui.set_views_fade_ms(motion.views.fade_ms as i32);
        ui.set_views_slide(motion.views.slide_px as f32);
        let search = SearchCtl::new(st.clone(), ui.as_weak());
        nav.set_search(search.clone());
        let note = NoteCtl::new(st.clone(), ui.as_weak());
        nav.set_note(note.clone());
        let settings = st.settings.get();
        let theme = ThemeCtl::new(settings.appearance.clone());
        let came_back = Arc::new(std::sync::Mutex::new(Vec::new()));
        let back = came_back.clone();
        let shot_runner = shot_on_thread(st.clone());
        let ctl = Rc::new_cyclic(|me| Ctl {
            me: me.clone(),
            st,
            compose: Rc::new(RefCell::new(Compose::default())),
            ui: ui.as_weak(),
            visible: Cell::new(false),
            timer: slint::Timer::default(),
            spelling: Spelling::with_checker(ui.as_weak(), checker),
            groups: RefCell::default(),
            applying: Cell::new(false),
            history,
            nav,
            frame,
            search,
            theme,
            note,
            tags: RefCell::new(TagState::default()),
            toast_sink: RefCell::new(Rc::new(|_| {})),
            waiting_sink: RefCell::new(Rc::new(|_| {})),
            waiting_shown: Cell::new(None),
            deferred: RefCell::new(None),
            drag_hooks: RefCell::default(),
            last_recenter: Cell::new(None),
            settings_hook: RefCell::new(Rc::new(|| dispatch(Input::OpenSettings))),
            setting_hook: RefCell::new(Rc::new(|id, _| log::info!("{id} was asked to change before the Settings window exists"))),
            browse_hook: RefCell::new(Rc::new(|| dispatch(Input::OpenBrowse))),
            page_hook: RefCell::new(Rc::new(|_| log::info!("a page link arrived before the browse window exists"))),
            conflicts_hook: RefCell::new(Rc::new(|_| log::info!("the Conflicts page was asked for before the browse window exists"))),
            browse_link_hook: RefCell::new(Rc::new(|_| log::info!("a link for Browse arrived before the browse window exists"))),
            notes_hook: RefCell::new(Arc::new(browse_notes_changed_later)),
            clock: Cell::new(None),
            ways_in: RefCell::default(),
            picker_hook: RefCell::new(Rc::new(|open| dispatch(if open { Input::PickerOpened } else { Input::PickerClosed }))),
            late_hook: RefCell::new(Rc::new(move |seq, sent: Sent, text, pictures| {
                let back = back.clone();
                sent.then(move |r| came_back_later(&back, CameBack::Compose(seq, text, pictures, r)));
            })),
            came_back,
            trash_hop: RefCell::new(panel_trash::event_loop_hop()),
            trash_hidden: RefCell::default(),
            browse_hidden: RefCell::default(),
            trash_news: RefCell::new(Rc::new(|_| {})),
            shot_runner: RefCell::new(shot_runner),
            shot_out: Cell::new(false),
            ready_hint: RefCell::new(Rc::new(|| None)),
            restart_hook: RefCell::new(Rc::new(|| log::info!("Restart was pressed before the updater exists"))),
        });
        ctl.apply_settings(&settings);
        ctl
    }

    /// Pushes `s` into the panel: the motion overrides (the history keeps them over every motion.toml reload), the
    /// max list height (the history, the frame, the search and `Theme.search-max-h`), Reduce Motion, click-away and
    /// the appearance. Storing them (`AppState::set_settings`) is the caller's.
    pub(crate) fn apply_settings(&self, s: &notrino_core::Settings) {
        self.spelling.set_enabled(s.spell_check);
        let o = Overrides::from_settings(s);
        self.history.set_overrides(o);
        // The history now holds the setting's rule, or the file's: the frame's fallback for while it is busy.
        self.frame.set_results_ceiling(crate::sizer::results_ceiling(&self.history.config().views.results_ceiling));
        self.frame.set_max_list_h(o.max_list_h);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<crate::Theme>().set_search_max_h(o.max_list_h as f32);
        }
        // A picture note never gets shorter than a text note: the limit is at least `editor-max`.
        let column_max = self.ui.upgrade().map_or(o.max_list_h as f32, |ui| {
            let m = (o.max_list_h as f32).max(ui.global::<crate::Theme>().get_editor_max());
            ui.global::<crate::Theme>().set_column_max(m);
            m
        });
        self.note.column().set_column_max(column_max);
        self.search.set_max_h(o.max_list_h as f32);
        self.history.set_reduce_override(match s.appearance.reduce_motion {
            notrino_core::ReduceMotion::System => None,
            notrino_core::ReduceMotion::On => Some(true),
            notrino_core::ReduceMotion::Off => Some(false),
        });
        self.frame.set_click_away(window::hide_on_resign(s.window_behavior));
        if let Some(ui) = self.ui.upgrade() {
            if self.theme.set_appearance(s.appearance.clone(), &ui) {
                self.put_ink();
            }
            ui.set_mark_footer(s.mark_place == notrino_core::MarkPlace::Footer);
        }
    }

    /// Re-resolves the theme (`ThemeCtl::refresh`) and, when it applied new colors, hands them on (`put_ink`). True if it
    /// applied.
    pub(crate) fn refresh_theme(&self, ui: &PanelWindow) -> bool {
        let applied = self.theme.refresh(ui);
        if applied {
            self.put_ink();
        }
        applied
    }

    /// The theme's colors for inline tags and links (`ThemeCtl::ink`) go where the panel draws them: the Recent rows and
    /// a note read formatted. Called wherever the theme applies (`refresh_theme`, `apply_settings`).
    fn put_ink(&self) {
        self.history.set_ink(self.theme.ink());
        self.note.set_ink(self.theme.ink());
    }

    /// Now, for the link picker: its Today and the day folder a compose link is written from. The system clock unless
    /// a test fixed it.
    fn now(&self) -> DateTime<FixedOffset> {
        self.clock.get().unwrap_or_else(|| chrono::Local::now().fixed_offset())
    }

    /// Fixes `now` (tests only).
    #[cfg(test)]
    pub(crate) fn set_now(&self, t: DateTime<FixedOffset>) {
        self.clock.set(Some(t));
    }

    /// The user came back to the shown panel (a raise, or it became key again): what changed outside meanwhile shows.
    /// A note's pictures are checked again: one whose file is gone turns into its line of text. (A fresh show has no
    /// note open: the hide left it.)
    pub(crate) fn panel_returned(&self) {
        self.note.on_return();
    }

    /// A column shows the note (`ColumnCtl`): the single editor is hidden and only mirrors the text, so the tools that
    /// act on a text and its selection (wrap, tags, links, spelling, undo) act on the run that has the keyboard.
    fn in_column(&self) -> bool {
        self.note.column().active()
    }

    /// The text the editing tools act on, with its selection: the single editor's, or while a column shows the note the
    /// run's that has, or last had, the keyboard (`None` when there is none).
    fn editing(&self, ui: &PanelWindow) -> Option<Editing> {
        let at = |i: i32| i.max(0) as usize;
        if !self.in_column() {
            return Some(Editing { run: None, text: ui.get_text().into(), anchor: at(ui.get_sel_start()), caret: at(ui.get_sel_end()) });
        }
        let column = self.note.column();
        let (run, text) = column.focused_text(ui)?;
        let (_, anchor, caret) = column.keyboard(ui)?;
        Some(Editing { run: Some(run), text, anchor, caret })
    }

    /// The rest card's natural height (compose plus the note bars).
    fn base_want(&self) -> f32 {
        self.ui.upgrade().map_or(placement::COMPACT_H as f32, |ui| ui.get_base_want())
    }

    /// The editor is the source of truth for the text; mirror it before using the view-model.
    fn sync_text(&self) {
        if let Some(ui) = self.ui.upgrade() {
            self.compose.borrow_mut().text = ui.get_text().to_string();
        }
    }

    fn render(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let c = self.compose.borrow();
        ui.set_has_drafts(c.can_restore()); // ↺ and Restore draft: a listed draft, or a discard's Undo
        ui.set_auto_shot(c.auto_shot);
        if self.nav.top_view() != 3 {
            ui.set_can_save(c.can_save()); // a note's Save button is `NoteCtl`'s
        }
        // The footer line, and the same line whole for its bubble. An open bubble closes once the line ends or changes
        // (another line, or the same words naming another note): it never shows a line that isn't up.
        let (line, full) = (c.line().unwrap_or_default(), c.line_full().unwrap_or_default());
        let changed = ui.get_toast() != line || ui.get_toast_full() != full;
        ui.set_toast(line.into());
        ui.set_toast_full(full.into());
        ui.set_toast_error(c.line_is_error());
        ui.set_toast_action(c.line_action().into());
        drop(c);
        self.render_trash();
        if changed && self.nav.line_open() {
            self.nav.close_popup();
        }
    }

    /// The footer's red trash button and the ⋯ menu's last item. A note on top has them as `NoteCtl::publish` writes
    /// them (Delete, for a note in edit mode); with Compose or Recent on top they are Discard while the box holds a
    /// draft reopened from the list (`Compose::discardable`), else hidden, as over search. The router runs this
    /// whenever the view changes.
    fn render_trash(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let discard = self.discard_shown();
        if self.nav.top_view() != 3 {
            ui.set_trash_visible(discard);
            ui.set_trash_enabled(discard);
        }
        ui.set_trash_draft(discard);
    }

    /// The screenshot chip, and the picture chips with it: the pictures follow the screenshot wherever it goes. Whether
    /// the chip shows is `render_shot_on`'s.
    fn render_shot(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let c = self.compose.borrow();
        let decoded = c.shot.as_ref().and_then(decode_thumb);
        self.note.set_shot_attached(c.shot.is_some()); // a screenshot alone makes an append saveable
        if let Some((img, w, h)) = decoded {
            ui.set_thumb(img);
            ui.set_thumb_w(w);
            ui.set_thumb_h(h);
        }
        drop(c);
        self.render_shot_on();
        self.render_pictures();
    }

    /// Whether compose's screenshot chip shows: while a note is open in edit mode there is no chip and the camera is
    /// unlit (its 📷 is the note's), and compose's screenshot waits for the new note. The router runs this whenever the
    /// view or the note's mode changes, the chip's thumbnail left as it is.
    fn render_shot_on(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let editing = self.editing_note();
        ui.set_shot_on(self.compose.borrow().shot.is_some() && !editing);
    }

    /// The picture chips, one per compose picture; an append takes the same pictures.
    fn render_pictures(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let c = self.compose.borrow();
        let chips: Vec<PictureChip> = c.pictures.iter().map(|p| PictureChip { label: p.name().into() }).collect();
        ui.set_pictures(slint::ModelRc::new(slint::VecModel::from(chips)));
        self.note.set_pictures(c.pictures.clone());
    }

    /// A picture chip's ×: picture `i` goes.
    fn remove_picture(&self, i: i32) {
        let Ok(i) = usize::try_from(i) else { return };
        self.compose.borrow_mut().remove_picture(i);
        self.compose_pictures_changed();
    }

    /// Compose's pictures changed: their chips, an append's Save (it saves them even with no text), and the footer line.
    fn compose_pictures_changed(&self) {
        self.render_pictures();
        self.nav.attached_changed();
        self.render();
        self.kick();
    }

    /// Where pictures coming into the panel go now (`PicturesTo`): the note being edited, or compose's chips (compose, an
    /// append). `None` while the note on show can't be edited, and over the history list or search (ruling R20: they
    /// take none, as they take no drop).
    fn pictures_go_to(&self, ui: &PanelWindow) -> Option<PicturesTo> {
        match self.nav.top_view() {
            0 => Some(PicturesTo::Compose),
            3 if ui.get_note_mode() != 0 => Some(PicturesTo::Compose),
            3 => (!ui.get_read_only()).then_some(PicturesTo::Note),
            _ => None,
        }
    }

    /// A note is open in edit mode on top, as `pictures_go_to` reads it: editable or not. 📷 is the note's there, and
    /// compose's screenshot chip is hidden (`render_shot_on`).
    fn editing_note(&self) -> bool {
        self.nav.top_view() == 3 && self.ui.upgrade().is_some_and(|ui| ui.get_note_mode() == 0)
    }

    /// Where pictures picked now would go (`PickedFor`); `None` while the panel is hidden, over the history list or
    /// search, or while the note on show can't be edited.
    fn picked_for(&self, ui: &PanelWindow) -> Option<PickedFor> {
        let to = self.pictures_go_to(ui).filter(|_| self.visible.get())?;
        let note = (to == PicturesTo::Note).then(|| self.note.shows());
        Some(PickedFor { to, show: self.compose.borrow().show_seq(), note })
    }

    /// "Attach Picture…" (the footer's button, ⌘⇧A, the editor's menu): the system's open dialog, a sheet on the panel,
    /// which the Shell knows of while it is up (`PickerOpen`). The files picked go where pictures went as it opened
    /// (`picked`). Nothing over the history list or search, or while the note on show can't be edited.
    fn attach_picture(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(asked) = self.picked_for(&ui) else { return };
        let open = PickerOpen::new(self.picker_hook.borrow().clone());
        let me = self.me.clone();
        let pick = self.ways_in.borrow().pick.clone();
        pick(
            ui.window(),
            Box::new(move |files| {
                let _open = open;
                if let Some(c) = me.upgrade() {
                    c.picked(asked, files);
                }
            }),
        );
    }

    /// The dialog opened for `asked` picked `files` (none: canceled). They go there (`take_pictures`) while it is where
    /// pictures go; once the panel hid or the note left, the pictures among them aren't attached, and the notice says so.
    fn picked(&self, asked: PickedFor, files: Vec<PathBuf>) {
        if self.ui.upgrade().and_then(|ui| self.picked_for(&ui)) == Some(asked) {
            self.take_pictures(attach::Incoming::Files(files), column_ctl::Landing::AfterCaret);
        } else {
            let names: Vec<String> = attach::sort_files(files).0.into_iter().map(|p| PictureSource::File(p).name()).collect();
            log::info!("{} pictures picked after the panel left where they were for", names.len());
            if let Some(n) = attach::closed_notice(&names) {
                self.notify(n);
            }
        }
    }

    /// ⌘V or the editor's Paste: the pictures on the pasteboard (`attach::choose_paste`) go where pictures go
    /// (`take_pictures`), and true. False leaves the paste to the editor, as ever: text, files that aren't pictures, and
    /// anything over the history list or search, or while the note on show can't be edited.
    fn paste_pictures(&self) -> bool {
        if self.ui.upgrade().and_then(|ui| self.pictures_go_to(&ui)).is_none() {
            return false;
        }
        let read = self.ways_in.borrow().paste.clone();
        let Some(incoming) = attach::choose_paste(read()) else { return false };
        self.take_pictures(incoming, column_ctl::Landing::AfterCaret);
        true
    }

    /// The panel takes files dropped from Finder: it shows compose (a new note), or a note (appended to, or edited).
    /// Over the history list or search, a drop is nothing, and so is one while the panel hides (its collapse still on
    /// screen: the hide kept the draft already).
    fn takes_drops(&self) -> bool {
        self.visible.get() && matches!(self.nav.top_view(), 0 | 3)
    }

    /// Files dropped on the panel from Finder go where pictures go (`take_pictures`) while it takes them (`takes_drops`):
    /// compose's chips (a new note or an append), or the note being edited, `at` the line boundary their drop line showed
    /// last, else after the caret's line. Nothing over the history list or search, while the panel hides, or while the
    /// note on show can't be edited.
    fn drop_files(&self, files: Vec<PathBuf>, at: column_ctl::Landing) {
        if self.takes_drops() {
            self.take_pictures(attach::Incoming::Files(files), at);
        }
    }

    /// Pictures picked, pasted or dropped go where `pictures_go_to` says now. Compose takes the pictures among files as
    /// chips and counts the rest (`Compose::add_files`); the note being edited the same, `at` a line boundary or after
    /// the caret's line (`NavCtl::attach_pictures`). A dialog canceled brings none.
    fn take_pictures(&self, incoming: attach::Incoming, at: column_ctl::Landing) {
        use attach::Incoming::{Files, Pasted};
        let Some(to) = self.ui.upgrade().and_then(|ui| self.pictures_go_to(&ui)) else { return };
        match (to, incoming) {
            (_, Files(files)) if files.is_empty() => {}
            (PicturesTo::Compose, Files(files)) => {
                self.compose.borrow_mut().add_files(files, Instant::now());
                self.compose_pictures_changed();
            }
            (PicturesTo::Compose, Pasted(p)) => {
                self.compose.borrow_mut().add_pictures(vec![p]);
                self.compose_pictures_changed();
            }
            (PicturesTo::Note, Files(files)) => {
                let (kept, skipped) = attach::sort_files(files);
                if let Some(n) = attach::skipped_notice(skipped) {
                    self.notify(n);
                }
                self.nav.attach_pictures(kept.into_iter().map(PictureSource::File).collect(), at);
            }
            (PicturesTo::Note, Pasted(p)) => self.nav.attach_pictures(vec![p], at),
        }
    }

    /// Replaces where pictures come in from (`attach::WaysIn`).
    #[cfg(test)]
    pub(crate) fn set_ways_in(&self, w: attach::WaysIn) {
        *self.ways_in.borrow_mut() = w;
    }

    /// Replaces what tells the Shell the picture dialog opened or closed.
    #[cfg(test)]
    pub(crate) fn set_picker_hook(&self, f: impl Fn(bool) + 'static) {
        *self.picker_hook.borrow_mut() = Rc::new(f);
    }

    /// Replaces where a compose save sent goes (`late_hook`).
    #[cfg(test)]
    pub(crate) fn set_late_hook(&self, f: impl Fn(u64, Sent, String, Vec<PictureSource>) + 'static) {
        *self.late_hook.borrow_mut() = Rc::new(f);
    }

    fn render_all(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_text(self.compose.borrow().text.clone().into());
        }
        self.spelling.text_replaced();
        self.render();
        self.render_shot();
    }

    /// Starts the tick timer if something is scheduled.
    fn kick(&self) {
        if self.timer.running() || !self.compose.borrow().needs_tick() {
            return;
        }
        let weak = self.me.clone();
        self.timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(c) = weak.upgrade() {
                c.on_tick();
            }
        });
    }

    fn on_tick(&self) {
        let now = Instant::now();
        self.compose.borrow_mut().tick(&self.st, now);
        self.trash_tick(now); // a delete whose Undo is over commits
        self.sync_waiting(); // an autosave written here (an inline writer) retried them
        self.render();
        if !self.compose.borrow().needs_tick() {
            self.timer.stop();
        }
    }

    fn on_edited(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !self.applying.get() {
            self.groups.borrow_mut().forget();
        }
        let text = ui.get_text();
        if trace::enabled() {
            trace::log_text(&text);
            AWAIT_TYPED.store(text.chars().count() as i64, Ordering::SeqCst);
        }
        self.spelling.on_edit();
        // Not for our own edits (an accepted tag, a spelling pick): those settle the popup themselves.
        if !self.applying.get() {
            self.update_tags(&ui);
        }
        if self.nav.top_view() == 3 {
            // The editor holds note text: it goes to the note's draft autosave, never to Compose's. The keystroke
            // still clears a blocked line.
            self.nav.note_edited(&text);
            self.compose.borrow_mut().clear_blocked();
            self.render();
            return;
        }
        self.compose.borrow_mut().on_edit(&text, Instant::now());
        self.render();
        self.kick();
    }

    fn fresh_show(&self) {
        self.visible.set(true);
        self.compose.borrow_mut().reset_for_show(&self.st);
        // An update ready since the last show says so, once, for its time; never over another line (a blocked one stays
        // up until it clears): it waits, untaken, for a show with none.
        let clear = self.compose.borrow().line().is_none();
        let hint = if clear { (self.ready_hint.borrow().clone())() } else { None };
        if let Some(line) = hint {
            self.compose.borrow_mut().notify(Notice::Ready(line), Instant::now());
        }
        self.sync_waiting(); // a retained draft written again may have retried them
        self.timer.stop();
        self.groups.borrow_mut().forget();
        self.render_all();
        self.kick(); // the ready line's end
        self.history.on_show();
        if self.compose.borrow().auto_shot_wanted() {
            self.start_capture(false); // `screenshot_default`: as 📷 would
        }
    }

    /// Hide path: the text becomes a dismissed draft. Never writes a note. An entry the drafts folder took shows
    /// `DRAFT_KEPT` on the icon, unless it is one a save of the panel's that is still out may still write all of
    /// (`Compose::kept_for_its_save`: the save ⌘↩ just sent, or one carrying pictures): that save's landing says what
    /// became of it (`late_saved`). A dismissal the drafts folder didn't take raises its draft line
    /// (`Compose.retained`), seen with the text at the next show.
    fn dismiss(&self) -> Dismissed {
        self.forget_link_sources();
        self.sync_text();
        let d = self.compose.borrow_mut().dismiss(&self.st);
        if matches!(d.kept, Kept::Folder) {
            if d.entry.is_some_and(|id| !self.compose.borrow().kept_for_its_save(id)) {
                self.notify_hidden(Notice::Success(crate::toast::DRAFT_KEPT.into()));
            }
        } else {
            let line = self.compose.borrow().retained.as_ref().map(|r| r.line.clone());
            if let Some(line) = line {
                self.notify(line);
            }
        }
        self.timer.stop();
        self.sync_waiting();
        d
    }

    /// The panel's part of a hide (`AppHost::hide`): a discard waiting for its Undo commits first, then the note level
    /// pops, then, after the collapse (`order_out` orders the window out once it is drawn), a delete waiting for its
    /// Undo commits (its line goes with the panel), then the dismissal and the shot drop.
    pub(crate) fn hidden(&self, order_out: impl FnOnce() + 'static) {
        // From here on a timed notice goes to the menu-bar icon.
        self.visible.set(false);
        // The card back at rest first, so the collapse below is one shrink.
        self.close_menu();
        self.history.on_hide(); // mid-gesture or mid-settle: the next show starts closed
        // A discard waiting for its Undo commits before anything is kept as a draft (leaving a note keeps its typing;
        // the dismissal below keeps the box); the drafts limit never counts its parked entry either way (`Drafts::park`).
        // It touches only this computer's drafts folder, here and now (`commit_discard`), never the notes folder.
        if let Some(id) = self.take_discard() {
            self.commit_discard(id);
            self.render();
        }
        self.nav.on_hide(); // back to Compose
        // Orders out at once when at rest (Esc latency must not grow with the draft), else once the shrink is drawn.
        self.frame.collapse_then(order_out);
        // A delete waiting for its Undo commits on the I/O worker, once the order-out is under way (Esc latency must
        // not wait on the notes folder); the panel is hidden, so its outcome goes to the menu-bar icon.
        if let Some(t) = self.take_trash() {
            self.commit_trash(t);
            self.render();
        }
        // After the collapse is benign: clearing the editor can only shrink the rest, a shrink resize that a pending
        // collapse waits for (it orders out once nothing is pending) or that lands on an already hidden window.
        self.dismiss(); // keeps the text as a draft (and the screenshot); needs the pending shot, so before the clear
        // A screenshot still being taken that a save claimed is that save's alone (`Compose::claim_capture`): this
        // drops only the show's own.
        self.st.shots.clear();
        self.st.show_ctx.clear();
        // The panel as the hide left it, drawn unseen before the window orders out (`FrameCtl::collapse_then`): the next
        // show starts from that frame, never from the text the panel left with.
        self.render_all();
    }

    /// Before a hide (`Host::release`): writes the panel's own text where the hide can't lose it, and says whether it
    /// could. The editor text is stored as the current draft now (a note's as its note's draft, or the parked compose
    /// text when the note has nothing to write). Never clears the editor, drops the screenshot or leaves a note: the
    /// hide does those once the panel is gone (`AppHost::hide`). False when that text could be written nowhere: its line
    /// is up, and the panel stays with the text in its editor. Drafts waiting in memory never keep the panel up: the
    /// menu-bar icon warns of them (`sync_waiting`).
    pub(crate) fn release(&self) -> bool {
        let kept = if self.nav.top_view() == 3 {
            self.nav.release()
        } else {
            self.sync_text();
            self.compose.borrow_mut().release(&self.st)
        };
        self.sync_waiting();
        self.render();
        kept
    }

    /// Routes the warning for drafts waiting in memory (`sync_waiting`); the next `sync_waiting` reaches it whatever it
    /// finds.
    pub(crate) fn set_waiting_sink(&self, f: impl Fn(Option<&str>) + 'static) {
        *self.waiting_sink.borrow_mut() = Rc::new(f);
        self.waiting_shown.set(None);
    }

    /// Keeps the menu-bar icon in step with the drafts waiting in memory (`AppState::unsaved`): while any wait, it shows,
    /// held on even when switched off, with the line that they couldn't be saved anywhere and Nōtrino must stay open
    /// (`toast::DRAFTS_WAITING`: they are only in memory); once they are written, the
    /// line and the hold go. Only a change reaches the sink. It writes nothing: call it after anything that may retry or
    /// add waiting drafts (a draft write, a release, a show or hide, a retry on wake).
    pub(crate) fn sync_waiting(&self) {
        let waiting = self.st.unsaved.lock().unwrap_or_else(|e| e.into_inner()).len();
        if self.waiting_shown.replace(Some(waiting > 0)) == Some(waiting > 0) {
            return;
        }
        let line = (waiting > 0).then_some(crate::toast::DRAFTS_WAITING);
        match &line {
            Some(_) => log::warn!("{waiting} drafts wait in memory: the drafts folder refused them"),
            None => log::info!("the drafts that waited in memory are written"),
        }
        let f = self.waiting_sink.borrow().clone();
        f(line);
    }

    /// Routes the sink for the menu-bar icon's notices.
    fn set_toast_sink(&self, f: impl Fn(&Notice) + 'static) {
        *self.toast_sink.borrow_mut() = Rc::new(f);
    }

    /// Raises `n` where the policy puts it. While the panel shows, everything goes into its footer line; while it is
    /// hidden, a success or degraded notice goes to the menu-bar icon, and a blocked one still goes into the footer,
    /// to be seen at the next show. Never call with a `nav` or `NoteCtl` borrow held: the sink is free to reach back in.
    pub(crate) fn notify(&self, n: Notice) {
        if let Some(q) = self.deferred.borrow_mut().as_mut() {
            q.push(n);
            return;
        }
        log_notice(&n);
        if !self.visible.get() && matches!(n, Notice::Success(_) | Notice::Saved | Notice::Degraded(_)) {
            return self.to_icon(&n);
        }
        self.compose.borrow_mut().notify(n, Instant::now());
        self.render();
        self.kick();
    }

    /// Puts `n` on the menu-bar icon whether or not the panel shows: the notice of a save that hides the panel.
    pub(crate) fn notify_hidden(&self, n: Notice) {
        log_notice(&n);
        self.to_icon(&n);
    }

    fn to_icon(&self, n: &Notice) {
        let f = self.toast_sink.borrow().clone();
        f(n);
    }

    /// ⌘↩ or ✓: `begin_save`, the save sent (`Compose::save`), `end_save`, and the hide at once, as a save that is done
    /// hides; nothing waits for the save. The text is never only in the save: before the panel lets go of it, it is the
    /// current draft (`release`), and the hide keeps it as a dismissed draft that says nothing yet (`dismiss`), which
    /// the save takes back once it lands. The save comes back through `late_hook` with its number; it lands in
    /// `late_saved`, and its notice goes on the icon then (in the panel, if it shows again). Not landed by
    /// `timeouts.save`, it says so meanwhile (`when_stuck`).
    ///
    /// Refused (an earlier write is out past its limit), the text stays, its line is up and nothing hides. When the
    /// drafts folder refuses the text (`release` false), the save goes all the same but the panel stays, with the text
    /// and the draft line, until it lands. A save carrying pictures runs on the copy thread (`Compose::save`): the panel
    /// hides at once all the same, and the hide keeps its text, pictures and screenshot as a dismissed draft
    /// (`Compose::dismiss`) that its landing takes back once the note has them, or leaves, failed, and says so.
    fn save(self: &Rc<Self>) {
        match self.nav.top_view() {
            3 => return self.save_note(Resolve::None),
            2 => return, // ⌘↩ in search is ignored
            _ => {}
        }
        self.sync_text();
        if !self.compose.borrow().can_save() {
            return;
        }
        with_app(|app| app.shell.begin_save());
        let (text, pictures) = (self.compose.borrow().text.clone(), self.compose.borrow().pictures.clone());
        let run = self.compose.borrow_mut().save(&self.st, self.now());
        let hides = match run {
            Err(_) => false, // its line is up
            Ok((seq, sent)) => {
                let carried = !pictures.is_empty();
                if !carried {
                    self.when_stuck(sent.arrived(), move |c| c.compose.borrow().kept_of(seq).is_some());
                }
                let f = self.late_hook.borrow().clone();
                f(seq, sent, text, pictures);
                // On the copy thread, the hide keeps it all (`Compose::dismiss`); without pictures, it is the current
                // draft now, so the panel lets go of it only once it is on disk.
                carried || self.release()
            }
        };
        self.render();
        self.render_shot();
        self.kick();
        if hides {
            self.forget_link_sources(); // the next `[[` offers the note just saved
            self.groups.borrow_mut().forget();
            self.spelling.text_replaced();
            self.history.on_saved();
        }
        with_app(|app| {
            let App { shell, host } = app;
            shell.end_save(host);
        });
        if !hides {
            return pump(); // inputs raised synchronously by a click-away hide in `end_save`
        }
        dispatch(Input::Saved { keep_open: false });
        // The hide took the text into a kept draft: the editor shows what compose holds now.
        if !self.visible.get() {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_text(self.compose.borrow().text.clone().into());
            }
        }
    }

    /// A panel save that is out, which `arrived` tells of, says so if it hasn't landed `timeouts.save` after it was
    /// sent (`service::when_stalled`): with the panel hidden and a kept draft holding what it saves (`kept` says so
    /// then), on the icon, with the way back (`toast::SAVE_STUCK_HIDDEN`); otherwise today's line, in the panel until
    /// it lands (`stuck_landed`), seen at the next show while the panel is hidden.
    fn when_stuck(&self, arrived: crate::io_worker::Arrived, kept: impl Fn(&Ctl) -> bool + 'static) {
        let (me, root, limit) = (self.me.clone(), self.st.store.root().to_path_buf(), self.st.timeouts.save);
        service::when_stalled(arrived, limit, move || {
            let Some(c) = me.upgrade() else { return };
            if !c.visible.get() && kept(&c) {
                return c.notify_hidden(Notice::Blocked(crate::toast::SAVE_STUCK_HIDDEN.into()));
            }
            if let Some(n) = service::stalled(Op::SaveNote, root, Some(limit)).notice() {
                c.notify(n);
            }
        });
    }

    /// A panel save landed: the line `when_stuck` raised goes, unless another write is still out past its limit (the
    /// notes folder still doesn't answer).
    fn stuck_landed(&self) {
        if self.st.io.stalled() {
            return;
        }
        if let Some(n) = service::stalled(Op::SaveNote, self.st.store.root(), Some(self.st.timeouts.save)).notice() {
            self.compose.borrow_mut().clear_line(&n);
        }
    }

    /// The notice of a panel save that landed, `let_go` when the panel let go of its text (a kept draft holds it): with
    /// the panel hidden that goes on the icon whatever its kind, a failure too (no footer waits for it, and ⌥⌘Z
    /// restores the text); else as `notify` puts it.
    fn landed_notice(&self, n: Notice, let_go: bool) {
        if let_go && !self.visible.get() {
            return self.notify_hidden(n);
        }
        self.notify(n);
    }

    /// Compose save `seq` landed, with the `text` and `pictures` it saved. Main thread only (the app gets here through
    /// the event loop, or a Quit: `land_came_back`).
    ///
    /// Saved: its notice (and that of a picture left out) goes on the icon while the panel is hidden, in the panel
    /// while it shows; the note is indexed off the window's thread. One whose text a hide took into a kept draft
    /// (`Compose::let_go`) leaves the editor be (a restore of that draft may be in it); the draft goes once the note has
    /// all it holds (`Compose::save_landed`), and one taken back says nothing. One the editor kept the text of (the
    /// panel stayed: the drafts folder refused it; or one carrying pictures), with Compose on top, clears an editor
    /// that still holds that text as a save would (`Compose::late_saved`), and a screenshot that leaves the editor so
    /// stops being pending too (a restore made a copy of it pending again: 📷 would bring it back); the history
    /// follows as for any save.
    ///
    /// Failed: the draft stays. Its line says so: with the way back (`AppError::restore_notice`) while a kept draft
    /// holds what it saved; else its own, as the open panel says it. The screenshot it took is in the draft its hide
    /// kept (`Compose::shot_kept`; one carrying pictures, too), or else, a claimed one, it goes back with its text
    /// (`shot_back`): onto its kept draft. Then one carrying pictures no longer holds other saves back, and the line
    /// that said it was attaching them goes (`Compose::attach_landed`); a draft kept for it that stays (newer text, or
    /// it failed) says so (`DRAFT_KEPT`).
    pub(crate) fn late_saved(&self, seq: u64, text: String, pictures: Vec<PictureSource>, r: Result<Saved, AppError>) {
        let landed = r.as_ref().ok().map(|s| (text.as_str(), &pictures[..], s.shot));
        let (let_go, kept, shot_kept) = {
            let c = self.compose.borrow();
            (c.let_go(seq), c.kept_of(seq), c.shot_kept(seq))
        };
        let failed = r.is_err();
        if pictures.is_empty() {
            self.stuck_landed();
        }
        match r {
            Ok(saved) => {
                self.forget_link_sources();
                // A note on top holds the editor, with the compose text parked under it: that stays (its draft, at
                // worst, repeats the note). Nothing is kept for a next show then: a hide pops the note first.
                let in_compose = self.nav.top_view() != 3;
                if in_compose && self.visible.get() {
                    self.sync_text();
                }
                let cleared = if !in_compose {
                    let mut c = self.compose.borrow_mut();
                    c.clear_blocked(); // the folder answered
                    c.drop_saved_pictures(&pictures); // the note has them: they are never attached again
                    false
                } else if let_go {
                    self.compose.borrow_mut().saved_away(&text, &pictures);
                    false
                } else {
                    let mut c = self.compose.borrow_mut();
                    let had_shot = c.shot.is_some();
                    let cleared = c.late_saved(&text, &pictures, &saved);
                    if had_shot && c.shot.is_none() {
                        // The one it wrote, or a copy a restore made pending again: 📷 must not bring it back.
                        self.st.shots.clear();
                    }
                    cleared
                };
                if cleared {
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_text("".into());
                    }
                    self.groups.borrow_mut().forget();
                    self.spelling.text_replaced();
                }
                self.render_shot(); // the screenshot it took is in the note now
                if !let_go {
                    self.history.on_saved();
                }
                service::index_and_tell(&self.st, saved.rel.clone(), false, self.indexed_hook());
                self.landed_notice(service::save_toast(&saved.result), let_go);
                if let Some(n) = attach::failed_notice(&saved.pictures_failed) {
                    self.landed_notice(n, let_go);
                }
            }
            Err(mut e) => {
                log::warn!("{e}");
                let shot = e.take_shot();
                let n = if kept.is_some() { Some(e.restore_notice()) } else { e.notice() };
                if let Some(n) = n {
                    self.landed_notice(n, let_go);
                }
                // The screenshot it took as it went, the hide that followed kept (`Compose::dismiss`; one carrying
                // pictures, with its text): the one it hands back is a copy.
                if let Some(s) = shot.filter(|_| pictures.is_empty() && !shot_kept) {
                    self.shot_back(s, kept);
                }
            }
        }
        let attach_kept = self.compose.borrow_mut().attach_landed(&self.st, landed);
        let out_kept = self.compose.borrow_mut().save_landed(&self.st, seq, landed);
        if attach_kept || (out_kept && !failed) {
            self.landed_notice(Notice::Success(crate::toast::DRAFT_KEPT.into()), let_go);
        }
        self.render();
        self.kick();
    }

    /// Lands the panel's saves that came back and haven't landed yet, in the order they came back: compose's
    /// (`late_saved`) and the note view's (`note_late_saved`). Through the event loop as each comes back, and at Quit
    /// (`flush_before_exit`), so that one that wrote its note just before leaves no draft repeating it.
    pub(crate) fn land_came_back(&self) {
        let back = std::mem::take(&mut *self.came_back.lock().unwrap_or_else(|e| e.into_inner()));
        for b in back {
            match b {
                CameBack::Compose(seq, text, pictures, r) => self.late_saved(seq, text, pictures, r),
                CameBack::Note(seq, r) => self.note_late_saved(seq, r),
            }
        }
    }

    /// A save that failed late handed back the screenshot it took, whose show had ended (`AppError::take_shot`): it goes
    /// back with its text (`Compose::shot_back`), onto `kept`, the draft kept of it, when there is one. One nothing takes
    /// is lost, and the line says so.
    fn shot_back(&self, shot: capture::PendingShot, kept: Option<ulid::Ulid>) {
        if self.compose.borrow_mut().shot_back(&self.st, shot, self.visible.get(), kept) {
            self.render_shot();
            return;
        }
        log::warn!("a failed save's screenshot is lost: neither a kept draft nor the panel can take it");
        if let Some(n) = crate::error::capture_notice(&crate::platform::CaptureError::Failed("lost".into())) {
            self.notify(n);
        }
    }

    /// Note save `seq` landed: the note view lands it (`NavCtl::note_late_saved`: indexed, its kept draft taken back,
    /// an append's text cleared from an editor that still holds it), and its notice goes where `landed_notice` puts it
    /// (on the icon while the panel is hidden, for a save whose text the level let go of). The line that said the notes
    /// folder wasn't responding goes first (`stuck_landed`): a timed notice never erases it, and left up it would
    /// invite a second append. The compose pictures an append wrote leave compose, so they are never attached again. An
    /// append carrying pictures no longer holds other saves back, and the line that said it was attaching them goes;
    /// saved, the screenshot chip goes if it took it (`Compose::attach_landed`). A failed append's kept draft holds the
    /// screenshot it took (`NoteLanded::shot_kept`), or else, a claimed one, it goes back onto that draft
    /// (`shot_back`). Main thread only (the app gets here through the event loop, or a Quit: `land_came_back`).
    pub(crate) fn note_late_saved(&self, seq: u64, mut r: Result<Wrote, AppError>) {
        let ok = r.is_ok();
        if ok {
            self.forget_link_sources();
        }
        // An append that failed hands back its screenshot when the show it was taken in is over.
        let shot = r.as_mut().err().and_then(AppError::take_shot);
        let l = self.nav.note_late_saved(seq, r);
        if !l.attached {
            self.stuck_landed();
        }
        if l.attached {
            self.compose.borrow_mut().attach_landed(&self.st, ok.then_some(("", &l.appended[..], false)));
        }
        if l.attached || !l.appended.is_empty() {
            self.compose.borrow_mut().drop_saved_pictures(&l.appended);
            self.render_shot();
        }
        if let Some(n) = l.notice {
            self.landed_notice(n, l.let_go);
        }
        // The draft kept as it went holds the screenshot an append took: the one it hands back is a copy.
        if let Some(s) = shot.filter(|_| !l.shot_kept) {
            self.shot_back(s, l.kept);
        }
        self.render();
        self.kick();
    }

    /// ⌘↩, ✓, Overwrite or Keep both with a note open: the note view sends the save (`NoteCtl::save`: nothing waits for
    /// it), the router leaves and pops the level at once, and `Hide` hides the panel after (the compose text is already
    /// back in the editor, so `dismiss` keeps it). The save lands later (`note_late_saved`), its notice then. The note
    /// stays (`Stay`) for a save refused, one whose draft the drafts folder refused (until it lands), and an append
    /// carrying pictures, attaching them (`Compose::start_attaching`) until it lands. Nothing while a save carrying
    /// pictures is out. An append claims compose's screenshot: one still being taken too (`Compose::claim_capture`).
    fn save_note(self: &Rc<Self>, resolve: Resolve) {
        let Some(ui) = self.ui.upgrade() else { return };
        // ✓ and ⌘↩ follow `can-save` (an edit with a conflict, an empty append: no); the bar's buttons exist only
        // while a conflict is up, where `can-save` is false by design.
        if resolve == Resolve::None && !ui.get_can_save() {
            return;
        }
        // While a save carrying pictures is out, none other starts: its line says so.
        if self.compose.borrow().attaching() {
            return;
        }
        let append = ui.get_note_mode() == 1;
        let shot = self.compose.borrow().shot.is_some();
        self.note.set_shot_attached(shot);
        let claim = if append && self.compose.borrow().pictures.is_empty() { self.compose.borrow_mut().claim_capture(&self.st) } else { None };
        self.note.set_claim(claim);
        self.note.set_pictures(self.compose.borrow().pictures.clone());
        self.compose.borrow_mut().clear_blocked(); // this is the retry
        with_app(|app| app.shell.begin_save());
        *self.deferred.borrow_mut() = Some(Vec::new());
        let out = self.nav.save_note(resolve);
        if let Some(asked) = self.note.take_claim() {
            self.compose.borrow_mut().unclaim_capture(&self.st, asked); // the append never went
        }
        if self.note.attaching() {
            self.compose.borrow_mut().start_attaching(shot);
        }
        self.forget_link_sources();
        let notices = self.deferred.borrow_mut().take().unwrap_or_default();
        let hides = out == Some(SaveOutcome::Hide);
        let (on_icon, in_panel): (Vec<_>, Vec<_>) = notices.into_iter().partition(|n| hides && matches!(n, Notice::Success(_) | Notice::Saved | Notice::Degraded(_)));
        for n in in_panel {
            self.notify(n);
        }
        if append && matches!(out, Some(SaveOutcome::Hide | SaveOutcome::BackToList)) {
            // An append takes the pending screenshot and the pictures (an edit never does).
            self.compose.borrow_mut().taken_by_append();
            self.render_shot();
        }
        self.groups.borrow_mut().forget();
        self.spelling.text_replaced();
        self.render();
        self.kick();
        with_app(|app| {
            let App { shell, host } = app;
            shell.end_save(host);
        });
        if hides {
            dispatch(Input::Saved { keep_open: false });
            for n in on_icon {
                self.notify_hidden(n);
            }
        } else {
            pump();
        }
    }

    fn restore(self: &Rc<Self>) {
        self.restore_draft(None);
    }

    /// Takes dismissed draft `id` (the newest when `None`) into the blank editor; true if it went in. An edit or
    /// append draft opens its note instead. Nothing restores while a note is open. A restore sets the current draft
    /// aside, so the compose text is written there first (`Compose::ready_to_restore`): when it doesn't
    /// get there, nothing is restored and the line says why. The newest, into a box that holds nothing while a discard
    /// waits for its Undo, is that Undo (`undo_discard`): the draft just discarded comes back. With anything in the box,
    /// a restore goes as it always does (text there: the line says the editor isn't empty), and the discard keeps
    /// waiting.
    fn restore_draft(self: &Rc<Self>, id: Option<&str>) -> bool {
        if self.nav.top_view() == 3 {
            return false;
        }
        let blank = id.is_none() && {
            self.sync_text();
            !self.compose.borrow().can_save()
        };
        if let Some(parked) = blank.then(|| self.take_discard()).flatten() {
            let back = self.undo_discard(parked);
            self.render();
            return back;
        }
        let id = id.map(str::to_string).or_else(|| service::list_drafts_logic(&self.st).ok().and_then(|v| v.into_iter().next()).map(|d| d.id));
        if id.is_some() {
            self.sync_text();
            let ready = self.compose.borrow_mut().ready_to_restore(&self.st);
            self.sync_waiting(); // the write retried them
            if !ready {
                self.render();
                self.kick();
                return false;
            }
        }
        if let Some(landing) = id.as_deref().and_then(|id| self.nav.open_draft(id)) {
            return self.restore_landed(landing);
        }
        let id = id.as_deref();
        self.sync_text();
        let restored = self.compose.borrow_mut().restore_draft(&self.st, id);
        if restored {
            self.groups.borrow_mut().forget();
            self.render_all();
            if let Some(ui) = self.ui.upgrade() {
                let end = ui.get_text().len() as i32;
                ui.invoke_set_selection(end, end);
            }
        } else {
            self.render();
        }
        self.kick();
        restored
    }

    /// Where the restore of an edit or append draft landed (`NavCtl::open_draft`): the panel says and renders it; true
    /// if the draft went in. `Pending`: its note's read is out, and nothing is restored yet; it lands later
    /// (`restore_landed_late`).
    fn restore_landed(&self, landing: Landing) -> bool {
        match landing {
            Landing::Pending => {
                self.render();
                return false;
            }
            Landing::Refused => {
                self.compose.borrow_mut().refresh_drafts(&self.st);
                self.render();
                self.kick();
                return false;
            }
            Landing::Compose(shot) => {
                let mut c = self.compose.borrow_mut();
                c.on_edit(&self.ui.upgrade().map(|u| u.get_text().to_string()).unwrap_or_default(), Instant::now());
                c.shot = shot;
            }
            // An append draft's screenshot is pending again (`take_draft_logic`): compose's chip is the append's.
            Landing::Note(Some(shot)) => self.compose.borrow_mut().shot = Some(shot),
            Landing::Note(None) => {}
        }
        self.compose.borrow_mut().refresh_drafts(&self.st);
        self.render();
        self.render_shot();
        self.kick();
        true
    }

    /// A restore whose note's read landed after `open_draft` returned (`NavCtl::set_on_restored`): as `restore_landed`;
    /// a draft that went in closes the history drawer, as a draft picked from it does once restored (`HistoryCtl::pick`).
    fn restore_landed_late(&self, landing: Landing) {
        if self.restore_landed(landing) && self.history.is_open() {
            self.history.close();
        }
    }

    /// The router's hop (`NavCtl::set_hop`): a read sent from it lands through the panel's (`trash_hop`). The line it
    /// raised for not landing in time goes first, the notes folder having answered (`read_landed`), so a line the
    /// landing raises stays, one worded alike among them (a read that failed as the folder stopped answering). Then the
    /// panel renders.
    pub(crate) fn nav_hop(&self) -> NavHop {
        let hop = self.trash_hop.borrow().clone();
        Arc::new(move |d: NavDelivery| {
            hop(Box::new(move |c: &Ctl| {
                c.read_landed();
                d(&c.nav);
                c.render();
            }))
        })
    }

    /// The draft writer's report (`DraftWriter::set_report`): where each autosave it wrote landed comes back through the
    /// panel's hop (`trash_hop`, as it is now: the event loop in the app) to `draft_written`.
    pub(crate) fn draft_report(&self) -> impl Fn(Kept) + Send + Sync + 'static {
        let hop = self.trash_hop.borrow().clone();
        move |kept: Kept| hop(Box::new(move |c: &Ctl| c.draft_written(kept)))
    }

    /// An autosave the draft writer wrote landed (`draft_report`), from compose or the note view: on disk, the draft line
    /// goes (`Compose::draft_ok`); refused, its line is raised as a draft write's on this thread raises it (`notify`),
    /// unless the editor is blank now (a clear has no draft to keep: it is only logged, and clears no line). Then the
    /// icon follows the drafts waiting in memory, which the writer tried first (`sync_waiting`).
    fn draft_written(&self, kept: Kept) {
        let blank = self.ui.upgrade().is_none_or(|ui| ui.get_text().trim().is_empty());
        match kept {
            Kept::Folder => self.compose.borrow_mut().draft_ok(),
            Kept::Nowhere(e) if blank => log::warn!("clearing the current draft: {e}"),
            Kept::Nowhere(e) => {
                log::warn!("{e}");
                if let Some(n) = e.notice() {
                    self.notify(n);
                }
            }
        }
        self.sync_waiting();
        self.render();
    }

    /// A read sent from the router landed: its stalled line goes (an open's, a restore's), unless another job is still
    /// out past its limit (the notes folder still doesn't answer).
    fn read_landed(&self) {
        if self.st.io.stalled() {
            return;
        }
        let (root, limit) = (self.st.store.root(), Some(self.st.timeouts.draft));
        for op in [Op::OpenNote, Op::RestoreDraft] {
            if let Some(n) = service::stalled(op, root, limit).notice() {
                self.compose.borrow_mut().clear_line(&n);
            }
        }
    }

    /// The ⋯ button: the menu opens (refreshing the draft list it enables Restore by) or closes.
    fn menu_toggle(&self) {
        self.nav.toggle_menu();
        if self.nav.menu_open() {
            self.compose.borrow_mut().refresh_drafts(&self.st);
            self.render();
        }
    }

    /// A ⋯ menu item (0 recent notes, 1 restore draft, 2 new note, 3 auto-screenshot, 4 settings, 5 browse notes,
    /// 6 delete note or discard draft): the menu closes first, the action runs through the same paths as its shortcut
    /// (Delete Note and Discard Draft ask first: `ask_trash`), then the editor gets the keyboard back.
    fn menu_pick(self: &Rc<Self>, i: i32) {
        self.nav.close_popup();
        match i {
            0 if self.nav.top_view() != 3 => {
                self.nav.on_key(crate::panel::nav::NavKey::Up, true);
            }
            1 => {
                self.restore_draft(None);
            }
            2 => {
                self.nav.on_key(crate::panel::nav::NavKey::CmdN, false);
            }
            3 => self.toggle_auto_shot(),
            4 => self.open_settings(),
            5 => self.open_browse(),
            6 => self.ask_trash(),
            _ => {}
        }
        self.refocus_editor();
    }

    /// After a ⋯ menu item or the confirm prompt's answer: the editor gets the keyboard back (search keeps its bar's).
    fn refocus_editor(&self) {
        if self.nav.top_view() != 2 {
            if let Some(ui) = self.ui.upgrade() {
                ui.invoke_focus_panel();
            }
        }
    }

    /// Turns auto-screenshot on or off for this show; turning it on attaches a capture if there is none.
    fn toggle_auto_shot(self: &Rc<Self>) {
        let on = self.compose.borrow_mut().toggle_auto_shot();
        self.render();
        if on && self.compose.borrow().auto_shot_wanted() {
            self.start_capture(false);
        }
    }

    /// Removes the attached screenshot, or captures one off the main thread (it can take seconds). While a note is open in
    /// edit mode the screenshot goes into the note instead (`shot_into_note`), and compose's stays as it is.
    fn toggle_shot(self: &Rc<Self>) {
        if self.editing_note() {
            self.shot_into_note();
        } else if self.compose.borrow().shot.is_some() {
            self.compose.borrow_mut().toggle_shot(&self.st, chrono::Local::now().fixed_offset());
            self.render_shot();
            self.render_trash(); // the box may hold nothing now: a reopened draft is over
        } else {
            self.start_capture(false);
        }
    }

    /// The notes folder changed from outside: the history list and an open search show it.
    pub(crate) fn notes_changed(&self) {
        self.forget_link_sources();
        self.nav.notes_changed();
    }

    /// The fetch worker is done with a file (`fetched_later`): the note on top, when it waits for that file, shows or
    /// says it couldn't download (`NavCtl::fetched`); one that arrived changed the notes, which the panel shows.
    pub(crate) fn fetched(&self, f: &crate::fetch::Fetched) {
        self.nav.fetched(f);
        if f.ok {
            self.notes_changed();
        }
    }

    /// The sync engine ran and changed something (`sync_ran_later`): when a note newly waits for a choice
    /// (`needs_choice`), the menu-bar icon says so (`sync::NEEDS_CHOICE`); then the panel shows the notes as they are.
    pub(crate) fn sync_ran(&self, needs_choice: bool) {
        if needs_choice {
            self.notify_hidden(Notice::Degraded(crate::sync::NEEDS_CHOICE.into()));
        }
        self.notes_changed();
    }

    /// The screenshot shortcut: captures one for the compose unless it holds one already (in every other view: an append
    /// takes the compose shot too); while a note is open in edit mode, one for the note (`shot_into_note`). True when a
    /// capture started.
    fn request_shot(&self) -> bool {
        if self.editing_note() {
            return self.shot_into_note();
        }
        if self.compose.borrow().shot.is_some() {
            return false;
        }
        self.start_capture(false);
        true
    }

    /// 📷, ⌘⇧S or the screenshot shortcut while a note is open in edit mode: a screenshot for the note, apart from
    /// compose's (`service::capture_for_note`), off the main thread (`shot_runner`). It lands in `shot_landed`. True when a
    /// capture started: none while one is out, nor while the note can't be edited (it takes no picture either).
    fn shot_into_note(&self) -> bool {
        let asked = self.ui.upgrade().and_then(|ui| self.picked_for(&ui)).filter(|p| p.to == PicturesTo::Note);
        let Some(asked) = asked else { return false };
        if self.shot_out.replace(true) {
            return false;
        }
        let job = move |st: &AppState| -> attach::Landed<Ctl> {
            let r = service::capture_for_note(st, chrono::Local::now().fixed_offset());
            Box::new(move |ctl: &Ctl| ctl.shot_landed(asked, r))
        };
        let run = self.shot_runner.borrow().clone();
        run(Box::new(job));
        true
    }

    /// The screenshot asked for the note being edited (`shot_into_note`, `asked`) is back. While the panel still shows
    /// that note in edit mode, in the same show, it goes in after the caret's line as a dropped picture does
    /// (`NavCtl::attach_pictures`, which copies it into the note's `.assets`); once the note left, it's dropped and
    /// nothing was copied. A capture that failed says so through compose's own (`Compose::apply_capture`): nothing for
    /// a failure from an earlier show, and Screen Recording turned off is said once a session, whichever capture met it.
    fn shot_landed(&self, asked: PickedFor, r: Result<capture::PendingShot, crate::platform::CaptureError>) {
        self.shot_out.set(false);
        match r {
            Ok(s) if self.ui.upgrade().and_then(|ui| self.picked_for(&ui)) == Some(asked) => {
                let shot = PictureSource::Screenshot { png: s.png, captured: s.captured };
                self.nav.attach_pictures(vec![shot], column_ctl::Landing::AfterCaret);
            }
            Ok(_) => log::info!("a screenshot taken after its note left the editor: dropped"),
            Err(e) => {
                self.compose.borrow_mut().apply_capture(asked.show, Err(e), Instant::now());
                self.render();
                self.kick();
            }
        }
    }

    /// A screenshot for compose, off the main thread (`shot_runner`): it attaches to the show it was asked in, unless
    /// a save claimed it meanwhile (`Compose::claim_capture`): then it is that save's, never the chip's nor pending.
    fn start_capture(&self, retake: bool) {
        let asked = self.compose.borrow_mut().capture_asked();
        let seq = self.compose.borrow().show_seq();
        let job = move |st: &AppState| -> attach::Landed<Ctl> {
            let r = service::capture_asked_logic(st, &asked, retake, chrono::Local::now().fixed_offset());
            Box::new(move |ctl: &Ctl| {
                if asked.claimed() {
                    return; // a save has it, or says it went without
                }
                ctl.compose.borrow_mut().apply_capture(seq, r, Instant::now());
                ctl.render();
                ctl.render_shot();
                ctl.kick();
            })
        };
        let run = self.shot_runner.borrow().clone();
        run(Box::new(job));
    }

    /// Replaces what runs the screenshots (`shot_runner`).
    #[cfg(test)]
    pub(crate) fn set_shot_runner(&self, f: impl Fn(ShotJob) + 'static) {
        *self.shot_runner.borrow_mut() = Rc::new(f);
    }

    /// Replaces `range` of the editor text through its undo stack; ⌘Z then undoes it in one go. While a column shows the
    /// note it replaces `range` of the run that has the keyboard, which must still hold `old` (what the caller measured
    /// the range in), as one step of the column's own undo: no `UndoGroups`, and no synthetic keys (they would land in
    /// the run). That change never opens the `#` popup (`column_edited`).
    fn replace_undoable(&self, range: std::ops::Range<usize>, old: &str, new: &str, cmd_held: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        if self.in_column() {
            self.note.column().replace_in_focused(&ui, range, old, new);
            return;
        }
        let before = ui.get_text().to_string();
        self.applying.set(true);
        let steps = editor::replace_undoable(&ui, range, new, cmd_held);
        self.applying.set(false);
        self.groups.borrow_mut().record(&before, &ui.get_text(), steps);
    }

    /// A spelling guess picked from the menu replaces its word (`old`, at `range`): in the single editor (`run` `None`)
    /// through its undo stack, or in run `run` of the column as one step of the column's undo.
    fn replace_guess(&self, run: Option<usize>, range: std::ops::Range<usize>, old: &str, guess: &str) {
        let Some(i) = run else { return self.replace_undoable(range, old, guess, false) };
        if let Some(ui) = self.ui.upgrade() {
            self.note.column().replace_in_run(&ui, i, range, old, guess);
        }
    }

    /// A column's text changed (`typed` in a run; else an undo, a redo or a change to its pieces, an accepted tag or a
    /// spelling pick among them). As for an edit in the editor (`on_edited`), the squiggles follow and a blocked line
    /// clears. Typing opens, follows or closes the `#` popup and the link picker; any other change refreshes or closes
    /// one that is open (it opens none: an undo of an accepted tag doesn't bring the popup back). The note view's edit
    /// path has run (`NavCtl::column_changed`).
    fn column_edited(&self, typed: bool) {
        self.spelling.on_edit();
        if typed || self.nav.tag_popup_open() {
            if let Some(ui) = self.ui.upgrade() {
                self.update_tags(&ui);
            }
        }
        self.compose.borrow_mut().clear_blocked();
        self.render();
    }

    /// Opens, refreshes or closes the popup for the editor text before the caret (in column mode, the focused run's):
    /// the link picker for a `[[` or `@@` query (it wins over a `#word` at the same caret), else the `#` popup. Compose,
    /// the history drawer's editor and an editable note take it, with the caret collapsed; a read-only note never does
    /// (search has `update_search_tags`: tags, and `app:` / `project:` names).
    fn update_tags(&self, ui: &PanelWindow) {
        let e = self.editing(ui).filter(|e| e.anchor == e.caret);
        let e = match e {
            Some(e) if matches!(self.nav.top_view(), 0 | 1 | 3) && !ui.get_read_only() => e,
            _ => {
                self.forget_link_sources();
                self.nav.set_tag_popup(false);
                return;
            }
        };
        let (text, b) = (e.text.as_str(), e.caret);
        if let Some((opener, query)) = linkpick::link_query(text, b) {
            return self.open_link_popup(ui, opener, query);
        }
        self.forget_link_sources();
        let Some((_, name)) = tag_query(text, b) else {
            self.nav.set_tag_popup(false);
            return;
        };
        self.open_tag_popup(ui, &name, true);
    }

    /// The search caret moved (also after typing, an accepted tag or name, or a pill click): the popup follows the
    /// `#term` or `app:` / `project:` term the caret is in now, so it never shows stale suggestions. Only while search
    /// is the top view.
    fn search_caret_moved(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if self.nav.top_view() == 2 {
            self.update_search_tags(&ui.get_search_query());
        }
    }

    /// The user typed in the search bar: the popup follows a `#name` that starts a term before the caret, else the
    /// `app:` / `project:` term the caret is in.
    fn update_search_tags(&self, q: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let caret = ui.get_search_caret().max(0) as usize;
        if let Some((_, name)) = search_tag_query(q, caret) {
            self.open_tag_popup(&ui, &name, false);
        } else if let Some((op, _, typed)) = search_name_query(q, caret) {
            self.open_name_popup(&ui, op, &typed);
        } else {
            self.nav.set_tag_popup(false);
        }
    }

    /// Opens or refreshes the popup on the names `op` completes that contain `typed` (apps from the index, with their
    /// note counts; projects from their rules), or closes it when none does: name mode has no hint row. The names load
    /// when it opens for `op` (from closed, another mode or the other operator). Nothing here runs under a borrow that
    /// Slint callbacks could re-enter.
    fn open_name_popup(&self, ui: &PanelWindow, op: NameOp, typed: &str) {
        let was_open = self.nav.tag_popup_open() && self.tags.borrow().mode == PopupMode::Name(op);
        let loaded = match op {
            _ if was_open => None,
            NameOp::App => service::apps_logic(&self.st).ok().map(|v| v.into_iter().map(|a| (a.display, a.count.to_string())).collect()),
            NameOp::Project => Some(crate::projects::pick_list(&self.st).into_iter().map(|(_, name)| (name, String::new())).collect()),
        };
        if !was_open && loaded.is_none() {
            self.nav.set_tag_popup(false);
            return;
        }
        let items: Vec<crate::TagItem> = {
            let mut t = self.tags.borrow_mut();
            t.mode = PopupMode::Name(op);
            if let Some(v) = loaded {
                t.name_cache = v;
            }
            let rows = match_names(&t.name_cache, typed, TAG_ROWS);
            t.names = rows.iter().map(|(name, _)| name.clone()).collect();
            rows.into_iter().map(|(name, detail)| crate::TagItem { label: name.into(), count: detail.into() }).collect()
        };
        if items.is_empty() {
            self.nav.set_tag_popup(false);
            return;
        }
        self.show_popup(ui, items, false, PopupMode::Name(op));
    }

    /// Opens or refreshes the `#` popup on the tags matching `name`, or closes it when none does. With no tags at
    /// all it shows the hint row when `hint_row`, else it closes. The tags load when it opens in tag mode (from closed,
    /// or from the link picker). Nothing here runs under a borrow that Slint callbacks could re-enter.
    fn open_tag_popup(&self, ui: &PanelWindow, name: &str, hint_row: bool) {
        let was_open = self.nav.tag_popup_open() && self.tags.borrow().mode == PopupMode::Tag;
        let loaded = if was_open { None } else { service::tags_logic(&self.st).ok() };
        if !was_open && loaded.is_none() {
            self.nav.set_tag_popup(false); // no link rows stay up for a `#word`
            return;
        }
        let (hint, items) = {
            let mut t = self.tags.borrow_mut();
            t.mode = PopupMode::Tag;
            if let Some(v) = loaded {
                t.cache = v;
            }
            let hint = hint_row && t.cache.is_empty();
            t.shown = if hint { Vec::new() } else { match_tags(&t.cache, name, TAG_ROWS) };
            let items: Vec<crate::TagItem> =
                t.shown.iter().map(|x| crate::TagItem { label: format!("#{}", x.display).into(), count: x.count.to_string().into() }).collect();
            (hint, items)
        };
        if !hint && items.is_empty() {
            self.nav.set_tag_popup(false);
            return;
        }
        self.show_popup(ui, items, hint, PopupMode::Tag);
    }

    /// Opens or refreshes the link picker on the candidates for `query`, typed after the `[[` or `@@` at byte `opener`,
    /// or closes it when there are none (link mode has no hint row). What it searches loads once per query, not per
    /// keystroke: the first keystroke of the query at `opener` loads it, and the rest reuse it, the popup open or
    /// closed. A load that fails is logged once and leaves the popup closed for the rest of that query. Past the newest
    /// notes it loads, each new query text is one indexed search (`linkpick::top_up`).
    fn open_link_popup(&self, ui: &PanelWindow, opener: usize, query: String) {
        if self.tags.borrow().loaded_for != Some(opener) {
            let loaded = linkpick::load_sources(&self.st).map_err(|e| log::warn!("link picker: {e}")).ok();
            let mut t = self.tags.borrow_mut();
            (t.loaded_for, t.sources) = (Some(opener), loaded);
            #[cfg(test)]
            {
                t.loads += 1;
            }
        }
        let today = self.now().date_naive();
        let items: Option<Vec<crate::TagItem>> = {
            let mut g = self.tags.borrow_mut();
            let t = &mut *g;
            if let Some(src) = t.sources.as_mut() {
                // Past the pool, the index is searched for the words typed: once per query text, a failure logged.
                if let Err(e) = linkpick::top_up(&self.st, src, &query) {
                    log::warn!("link picker: {e}");
                }
            }
            match t.sources.as_ref() {
                None => None,
                Some(src) => {
                    t.mode = PopupMode::Link;
                    t.picks = linkpick::candidates(src, &query, today);
                    t.link_at = Some((opener, query));
                    Some(t.picks.iter().map(|r| crate::TagItem { label: r.label.as_str().into(), count: r.detail.as_str().into() }).collect())
                }
            }
        };
        match items {
            Some(items) if !items.is_empty() => self.show_popup(ui, items, false, PopupMode::Link),
            _ => self.nav.set_tag_popup(false),
        }
    }

    /// Ends the link picker's query: the next `[[` or `@@` loads what it searches again. After an edit that leaves
    /// the query, an accepted link, a save, a hide and a change in the notes folder.
    fn forget_link_sources(&self) {
        let mut t = self.tags.borrow_mut();
        (t.loaded_for, t.sources) = (None, None);
    }

    /// Shows `items` in the popup, the first one selected (none on the hint row), as `mode` has them (wide for the link
    /// picker; named for what they are: tags, apps or projects), and opens it. No `tags` borrow is held across a Slint
    /// call.
    fn show_popup(&self, ui: &PanelWindow, items: Vec<crate::TagItem>, hint: bool, mode: PopupMode) {
        let (model, fresh) = {
            let mut t = self.tags.borrow_mut();
            match &t.rows {
                Some(m) => (m.clone(), false),
                None => {
                    let m = Rc::new(slint::VecModel::default());
                    t.rows = Some(m.clone());
                    (m, true)
                }
            }
        };
        if fresh {
            ui.set_tag_items(slint::ModelRc::from(model.clone()));
        }
        sync_rows(&model, items);
        ui.set_tag_hint(hint);
        ui.set_tag_popup_wide(mode == PopupMode::Link);
        ui.set_tag_popup_names(mode.names().into());
        ui.set_tag_sel(if hint { -1 } else { 0 });
        self.nav.set_tag_popup(true);
    }

    /// ↑ ↓ (wrapping) and Enter / Tab from the capture handler; true = consumed.
    fn tag_key(&self, code: i32) -> bool {
        let Some(ui) = self.ui.upgrade() else { return false };
        if !self.nav.tag_popup_open() {
            return false;
        }
        let n = self.tags.borrow().len() as i32;
        match code {
            0 | 1 if n > 0 => {
                let step = if code == 0 { n - 1 } else { 1 };
                ui.set_tag_sel((ui.get_tag_sel().max(0) + step) % n);
                true
            }
            // The hint row: nothing to pick, and nothing to type either.
            0 | 1 => true,
            _ if n == 0 => true,
            _ => self.accept_tag(ui.get_tag_sel()),
        }
    }

    /// Replaces `#typed` before the caret with `#display` (no trailing space) as one undoable edit, and closes the
    /// popup. False (popup closed) when the caret is no longer in a `#word`: the key is then the editor's. In search
    /// the query takes `#display ` (one space, so the tag searches exactly), or a name its `app:` / `project:` term
    /// (`accept_name_in_query`), and runs; a stale popup (the caret left the term) only closes, and still takes the
    /// key, so Enter never opens the selected hit. The link picker's rows go to `accept_link`.
    fn accept_tag(&self, i: i32) -> bool {
        let Some(ui) = self.ui.upgrade() else { return false };
        let mode = self.tags.borrow().mode;
        if mode == PopupMode::Link {
            return self.accept_link(&ui, i);
        }
        let shown = self.tags.borrow().shown.get(i.max(0) as usize).cloned();
        if self.nav.top_view() == 2 {
            let (q, caret) = (ui.get_search_query(), ui.get_search_caret().max(0) as usize);
            self.nav.set_tag_popup(false);
            let accepted = match mode {
                PopupMode::Name(op) => {
                    let name = self.tags.borrow().names.get(i.max(0) as usize).cloned();
                    let at = search_name_query(&q, caret).filter(|&(now, _, _)| now == op);
                    name.zip(at).map(|(name, (_, start, _))| accept_name_in_query(&q, start, caret, op, &name))
                }
                _ => shown.zip(search_tag_query(&q, caret)).map(|(tag, (hash, _))| accept_tag_in_query(&q, hash, caret, &tag.display)),
            };
            if let Some((q, caret)) = accepted {
                self.search.set_query(&q, caret);
            }
            return true;
        }
        let e = self.editing(&ui);
        self.nav.set_tag_popup(false);
        let Some(Editing { text, caret, .. }) = e else { return false };
        let (Some(tag), Some((hash, _))) = (shown, tag_query(&text, caret)) else { return false };
        self.replace_undoable(hash..caret, &text[hash..caret], &format!("#{}", tag.display), false);
        true
    }

    /// Replaces the link query the rows were for (its `[[` or `@@` and the whole query, `linkpick::accept_range`) with
    /// pick `i`'s Markdown link as one undoable edit, the caret after it, no trailing space, and closes the popup. The
    /// link is relative to the folder of the note being edited or appended to; in compose it climbs to the root
    /// (`linkpick::link_markdown`), as the day folder the draft lands in is the day it is saved on. False (popup closed)
    /// when the text no longer holds that query or the caret is outside it: the key is then the editor's.
    fn accept_link(&self, ui: &PanelWindow, i: i32) -> bool {
        let (pick, shown_for) = {
            let t = self.tags.borrow();
            (t.picks.get(i.max(0) as usize).map(|r| r.pick.clone()), t.link_at.clone())
        };
        let e = self.editing(ui);
        self.nav.set_tag_popup(false);
        let (Some(pick), Some(shown_for), Some(Editing { text, caret, .. })) = (pick, shown_for, e) else { return false };
        let Some(range) = linkpick::accept_range(&text, caret, &shown_for) else { return false };
        let target = self.nav.note_path().map(PathBuf::from);
        let md = linkpick::link_markdown(&pick, linkpick::note_dir(target.as_deref()).as_deref());
        self.replace_undoable(range.clone(), &text[range], &md, false);
        self.forget_link_sources();
        true
    }

    /// ⌘B / ⌘I / Aa bar: wraps the selection in `marker` (in column mode, the focused run's).
    fn wrap(self: &Rc<Self>, marker: &str, cmd_held: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(Editing { run, text, anchor: a, caret: b }) = self.editing(&ui) else { return };
        let (wrapped, sa, sb) = wrap_selection(&text, a, b, marker);
        let (lo, hi) = (a.min(b).min(text.len()), a.max(b).min(text.len()));
        if editor::has_uninsertable(text.get(lo..hi).unwrap_or("")) {
            return; // the editor could not take that text back: leave everything as it is
        }
        // Only the selection and its markers are inserted: the rest of the text is untouched.
        let m = marker.len();
        self.replace_undoable(lo..hi, text.get(lo..hi).unwrap_or(""), &wrapped[lo..hi + 2 * m], cmd_held);
        match run {
            Some(i) => ui.invoke_select_run(i as i32, sa as i32, sb as i32),
            None => ui.invoke_set_selection(sa as i32, sb as i32),
        }
    }

    /// ⌘Z / ⌘⇧Z: one editor step, or the whole group if the last edit was a grouped one. A column has its own undo
    /// (`ColumnCtl`), which takes the note view's edit path itself; its runs' TextInput undo never runs, as the card's key
    /// scope takes these keys first.
    fn undo_redo(&self, undo: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        if self.in_column() {
            let c = self.note.column();
            let _ = if undo { c.undo(&ui) } else { c.redo(&ui) };
            return;
        }
        let current = ui.get_text();
        let steps = if undo { self.groups.borrow_mut().undo_steps(&current) } else { self.groups.borrow_mut().redo_steps(&current) };
        self.applying.set(true);
        for _ in 0..steps {
            if undo { ui.invoke_undo_step() } else { ui.invoke_redo_step() }
        }
        self.applying.set(false);
    }

    /// Replaces what ⌘, and the ⋯ menu's Settings row run (by default `Input::OpenSettings`).
    #[cfg(test)]
    pub(crate) fn set_settings_hook(&self, f: impl Fn() + 'static) {
        *self.settings_hook.borrow_mut() = Rc::new(f);
    }

    /// Replaces what asks the app to change a setting (the editor menu's Check Spelling); the app wires it to
    /// `SettingsCtl::change`.
    pub(crate) fn set_setting_hook(&self, f: impl Fn(&str, &str) + 'static) {
        *self.setting_hook.borrow_mut() = Rc::new(f);
    }

    /// Replaces where a show takes the line it says once (`ready_hint`) and what the line's Restart runs
    /// (`restart_hook`).
    pub(crate) fn set_ready_hooks(&self, hint: impl Fn() -> Option<String> + 'static, restart: impl Fn() + 'static) {
        *self.ready_hint.borrow_mut() = Rc::new(hint);
        *self.restart_hook.borrow_mut() = Rc::new(restart);
    }

    /// The update isn't ready any more: the footer's line for it ends, if it is up.
    pub(crate) fn end_ready_hint(&self) {
        let ended = self.compose.borrow_mut().end_ready_hint();
        if ended {
            self.render();
        }
    }

    /// Replaces what a `notrino://` link runs with its page.
    pub(crate) fn set_page_hook(&self, f: impl Fn(PageUri) + 'static) {
        *self.page_hook.borrow_mut() = Rc::new(f);
    }

    /// Replaces what Resolve… runs with its note (`open_conflicts`).
    pub(crate) fn set_conflicts_hook(&self, f: impl Fn(Option<&Path>) + 'static) {
        *self.conflicts_hook.borrow_mut() = Rc::new(f);
    }

    /// Opens Browse at `Page::Conflicts`, scrolled to `note`'s first `ConflictNote` row when given.
    pub(crate) fn open_conflicts(&self, note: Option<&Path>) {
        let hook = self.conflicts_hook.borrow().clone();
        hook(note);
    }

    /// Replaces what a link in a note read in the panel runs when Browse opens for it (`open_browse_link`).
    pub(crate) fn set_browse_link_hook(&self, f: impl Fn(BrowseLink) + 'static) {
        *self.browse_link_hook.borrow_mut() = Rc::new(f);
    }

    /// A link in the note the panel reads, for Browse (`NavCtl::reading_link`): its page, or its note with the notes
    /// the link matches listed. The hook runs with no borrow held.
    fn open_browse_link(&self, link: BrowseLink) {
        let hook = self.browse_link_hook.borrow().clone();
        hook(link);
    }

    /// Resolve… on the note view's conflict bar: the router sends the editor's text to be held
    /// (`NavCtl::resolve_note`), and nothing waits for it: it lands through the panel's hop (`land_sent`) in
    /// `resolve_landed`. Then the panel renders.
    fn resolve_note(&self) {
        if let Some((target, sent)) = self.nav.resolve_note() {
            let rel = notrino_core::links::from_slash_path(&target.rel_path);
            self.land_sent(Op::Settle, Ok(sent), move |c, r| c.resolve_landed(target, rel, r));
        }
        self.render();
    }

    /// Resolve…'s hold of the note `target`, at `rel`, landed with `r`, through the panel's hop: it is out no more
    /// (`NoteCtl::resolve_landed`). Held: the note on top, when it is still `target` in edit mode with its conflict up
    /// and its text still the text sent, shows as its file is now, the bar gone (`NavCtl::resolve_landed`; text typed
    /// since stays, with the bar); then the Conflicts page opens at `rel` (`NoteCtl::show_conflicts`) while the panel
    /// shows (hidden meanwhile, Browse isn't popped open: the copy waits on the Conflicts page). Failed: its line.
    pub(crate) fn resolve_landed(&self, target: NoteRefDto, rel: PathBuf, r: Result<PathBuf, AppError>) {
        let sent = self.note.resolve_landed();
        match r {
            Ok(_) => {
                if let Some(sent) = sent {
                    self.nav.resolve_landed(&target, &sent);
                }
                if self.visible.get() {
                    self.note.show_conflicts(&rel);
                }
            }
            Err(e) => {
                log::warn!("{e}");
                if let Some(n) = e.notice() {
                    self.notify(n);
                }
            }
        }
    }

    /// Lands the write `run`, sent from the panel, in `land`, here on the main thread: refused as it was sent (`Err`),
    /// at once; else through `trash_hop` once it is done, nothing waiting for it meanwhile, and the panel renders
    /// after. Not landed by `timeouts.save` from its send, `op`'s stalled line shows meanwhile
    /// (`service::when_stalled`); as it lands that line goes first, whatever the outcome (the notes folder answered: as
    /// a late note save's does, `note_late_saved`), so it never outlives a failure.
    pub(crate) fn land_sent<T: Send + 'static>(
        &self,
        op: Op,
        run: Result<Sent<T>, AppError>,
        land: impl FnOnce(&Ctl, Result<T, AppError>) + Send + 'static,
    ) {
        let sent = match run {
            Ok(sent) => sent,
            Err(e) => return land(self, Err(e)),
        };
        let raised = Arc::new(AtomicBool::new(false));
        let (me, up, root, limit) = (self.me.clone(), raised.clone(), self.st.store.root().to_path_buf(), self.st.timeouts.save);
        service::when_stalled(sent.arrived(), limit, move || {
            let Some(c) = me.upgrade() else { return };
            if let Some(n) = service::stalled(op, root, Some(limit)).notice() {
                up.store(true, Ordering::SeqCst);
                c.notify(n);
            }
        });
        let hop = self.trash_hop.borrow().clone();
        sent.then(move |r| {
            hop(Box::new(move |c: &Ctl| {
                if raised.load(Ordering::SeqCst) {
                    c.compose.borrow_mut().clear_blocked();
                }
                land(c, r);
                c.render();
            }))
        });
    }

    /// Replaces what ⌘⇧B, the footer's browse button and the ⋯ menu's row run (by default `Input::OpenBrowse`).
    #[cfg(test)]
    pub(crate) fn set_browse_hook(&self, f: impl Fn() + 'static) {
        *self.browse_hook.borrow_mut() = Rc::new(f);
    }

    /// ⌘⇧B, the footer's browse button or the ⋯ menu's row. The hook runs with no borrow held.
    pub(crate) fn open_browse(&self) {
        let hook = self.browse_hook.borrow().clone();
        hook();
    }

    /// Replaces what runs once a save from the panel is in the index (the note view's saves too), before the panel's
    /// lists reload (`indexed_hook`).
    #[cfg(test)]
    pub(crate) fn set_notes_hook(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.notes_hook.borrow_mut() = Arc::new(f);
        self.note.set_indexed(self.indexed_hook());
    }

    /// What runs once a panel save's note is in the index, on the thread that indexed it: through the panel's hop
    /// (`trash_hop`), the panel's lists show it (`notes_changed`: Recent, an open search), and the notes hook tells the
    /// browse window (`notes_hook`).
    pub(crate) fn indexed_hook(&self) -> service::Indexed {
        let (told, hop) = (self.notes_hook(), self.trash_hop.borrow().clone());
        Arc::new(move || {
            hop(Box::new(|c: &Ctl| c.notes_changed()));
            told();
        })
    }

    /// What runs once a save from the panel is in the index.
    pub(crate) fn notes_hook(&self) -> service::Indexed {
        self.notes_hook.borrow().clone()
    }

    /// A `notrino://` link's page. The hook runs with no borrow held.
    fn open_page(&self, page: PageUri) {
        let hook = self.page_hook.borrow().clone();
        hook(page);
    }

    /// ⌘, or the ⋯ menu's Settings row. The hook runs with no borrow held: it may reach back into the panel.
    fn open_settings(&self) {
        let hook = self.settings_hook.borrow().clone();
        hook();
    }

    #[cfg(test)]
    pub(crate) fn set_drag_hooks(&self, hooks: DragHooks) {
        *self.drag_hooks.borrow_mut() = hooks;
    }

    /// Mouse down on a grab surface. A click count of 2 is the double click (recenter); otherwise the host drags the
    /// window, at once, while this down is still the event being handled. The first down of a double click drags too,
    /// as in WebKit.
    fn drag_start(&self) {
        let clicks = self.drag_hooks.borrow().click_count.clone();
        let n = clicks();
        crate::dlog!("press (click_count {n})");
        if n >= 2 {
            self.recenter();
        } else {
            self.frame.begin_drag();
        }
    }

    /// Button up (or a cancel) on a grab surface. AppKit lands the dragged frame while it handles the up, so the rest
    /// follows the window on the next turn of the loop; it is remembered once if it moved.
    fn drag_end(&self) {
        crate::dlog!("end");
        let (frame, record) = (self.frame.clone(), self.drag_hooks.borrow().record.clone());
        slint::Timer::single_shot(Duration::ZERO, move || {
            let before = frame.rest();
            frame.moved();
            if frame.rest() != before {
                record();
            }
        });
    }

    /// Double click on a grab surface (the down with click count 2, or Slint's own double-click: once for both).
    fn recenter(&self) {
        let now = Instant::now();
        if self.last_recenter.get().is_some_and(|t| now.duration_since(t) < Duration::from_millis(placement::RECENTER_DEDUPE_MS)) {
            return;
        }
        self.last_recenter.set(Some(now));
        let recenter = self.drag_hooks.borrow().recenter.clone();
        recenter();
    }

    /// The panel is hiding: close the spelling menu.
    fn close_menu(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.invoke_close_menu();
        }
    }

    fn connect(self: &Rc<Self>, ui: &PanelWindow) {
        let c = self.clone();
        ui.on_edited(move || c.on_edited());
        let c = self.clone();
        ui.on_save(move || c.save());
        let c = self.clone();
        ui.on_restore(move || c.restore());
        let c = self.clone();
        ui.on_toggle_shot(move || c.toggle_shot());
        let c = self.clone();
        ui.on_retake_shot(move || c.start_capture(true));
        let c = self.clone();
        ui.on_remove_picture(move |i| c.remove_picture(i));
        // "Attach Picture…": the footer's button and ⌘⇧A (compose's), and the editor's menu; a paste asks for pictures
        // first.
        let c = self.clone();
        ui.on_attach_picture(move || c.attach_picture());
        let c = self.clone();
        ui.global::<EditorBridge>().on_attach_picture(move || c.attach_picture());
        let c = self.clone();
        ui.global::<EditorBridge>().on_paste_pictures(move || c.paste_pictures());
        let c = self.clone();
        ui.on_wrap(move |m, cmd| c.wrap(&m, cmd));
        let c = self.clone();
        ui.on_undo(move || c.undo_redo(true));
        let c = self.clone();
        ui.on_redo(move || c.undo_redo(false));
        let c = self.clone();
        ui.on_drag_start(move || c.drag_start());
        let c = self.clone();
        ui.on_drag_end(move || c.drag_end());
        let c = self.clone();
        ui.on_recenter(move || c.recenter());
        let c = self.clone();
        ui.on_menu_toggle(move || c.menu_toggle());
        // The footer's trash button and ⇧⌘⌫: the prompt before a delete.
        let c = self.clone();
        ui.on_trash_clicked(move || c.ask_trash());
        let c = self.clone();
        ui.on_menu_pick(move |i| c.menu_pick(i));
        let c = self.clone();
        ui.on_open_settings(move || c.open_settings());
        let c = self.clone();
        ui.on_open_browse(move || c.open_browse());
        // The confirm prompt's answer: Return or its red button (yes), Cancel (no).
        let c = self.clone();
        ui.on_confirm_answered(move |yes| c.confirm_answered(yes));
        // The footer line's button, as the line that shows has it: a delete's Undo, or the ready update's Restart.
        let c = self.clone();
        ui.on_toast_action_clicked(move || {
            let button = c.compose.borrow().line_button();
            match button {
                Some(LineAction::Undo) => {
                    c.undo_trash();
                }
                Some(LineAction::Restart) => {
                    let restart = c.restart_hook.borrow().clone();
                    restart();
                }
                None => {}
            }
        });
        // A click on a cut footer line (the window takes it only then): its bubble opens with the line whole, or
        // closes. With no line up there is nothing to open.
        let c = self.clone();
        ui.on_toast_clicked(move || {
            if c.nav.line_open() || c.compose.borrow().line().is_some() {
                c.nav.toggle_line();
            }
        });
        // A note opened again while its delete waits drops the delete.
        let c = Rc::downgrade(self);
        self.nav.set_on_opened(move |rel| {
            if let Some(c) = c.upgrade() {
                c.note_opened(rel);
            }
        });
        // A link in the note being read that Browse opens for.
        let c = Rc::downgrade(self);
        self.nav.set_on_browse_link(move |link| {
            if let Some(c) = c.upgrade() {
                c.open_browse_link(link);
            }
        });
        // The note view's saves, once indexed off the window's thread: the panel's lists and the browse window show them.
        self.note.set_indexed(self.indexed_hook());
        let c = self.clone();
        ui.on_popup_dismiss(move || c.nav.close_popup());
        let c = self.clone();
        ui.on_tag_key(move |code| c.tag_key(code));
        let c = self.clone();
        ui.on_tag_accept(move |i| {
            c.accept_tag(i);
        });
        // The note view's notices follow the policy like any other (`notify`).
        let c = Rc::downgrade(self);
        self.note.set_notifier(move |n| {
            if let Some(c) = c.upgrade() {
                c.notify(n);
            }
        });
        // A note save sent comes back through the event loop (or Quit), as a compose save does; one without pictures
        // says so if it doesn't land in time.
        let (c, back) = (Rc::downgrade(self), self.came_back.clone());
        self.note.set_on_late(move |sent: NoteSent| {
            if let Some(c) = c.upgrade().filter(|_| !sent.attaching) {
                let seq = sent.seq;
                c.when_stuck(sent.late.arrived(), move |c| c.note.kept_of(seq).is_some());
            }
            let (back, seq) = (back.clone(), sent.seq);
            sent.late.then(move |r| came_back_later(&back, CameBack::Note(seq, r)));
        });
        // A note's draft writes that land clear the draft line, as Compose's own do.
        let c = Rc::downgrade(self);
        self.note.set_draft_ok(move || {
            if let Some(c) = c.upgrade() {
                c.compose.borrow_mut().draft_ok();
                c.render();
            }
        });
        // Each of a note's draft writes retries the drafts waiting in memory, and a keep may add one: the icon follows.
        let c = Rc::downgrade(self);
        self.note.set_wrote(move || {
            if let Some(c) = c.upgrade() {
                c.sync_waiting();
            }
        });
        let c = self.clone();
        ui.on_conflict_overwrite(move || c.save_note(Resolve::Overwrite));
        let c = self.clone();
        ui.on_conflict_keep_both(move || c.save_note(Resolve::KeepBoth));
        let c = Rc::downgrade(self);
        ui.on_conflict_resolve(move || {
            if let Some(c) = c.upgrade() {
                c.resolve_note();
            }
        });
        let c = Rc::downgrade(self);
        ui.on_two_devices_resolve(move || {
            if let Some(c) = c.upgrade() {
                if let Some(p) = c.nav.note_path() {
                    c.open_conflicts(Some(&notrino_core::links::from_slash_path(&p)));
                }
            }
        });
        let c = Rc::downgrade(self);
        self.note.set_resolved(move |note| {
            if let Some(c) = c.upgrade() {
                c.open_conflicts(Some(note));
            }
        });
        // A column's thumbnails decode on the worker and come back through the event loop.
        let w = ui.as_weak();
        self.note.column().set_hop(move |d| {
            let _ = w.upgrade_in_event_loop(move |ui| {
                if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
                    d(&ctl.note.column(), &ui);
                }
            });
        });
        // Pictures attached to the note being edited copy on the copy thread, and land through the event loop.
        let st = self.st.clone();
        self.note.set_copier(move |job| {
            crate::attach::on_copy_thread(&st, &crate::slint_loop::ui(), job, |landed| {
                if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
                    landed(&ctl.note);
                }
            });
        });
        // A column's text changed: as a keystroke in the editor (`on_edited`), it clears a blocked line.
        let c = Rc::downgrade(self);
        self.nav.set_on_typed(move |typed| {
            if let Some(c) = c.upgrade() {
                c.column_edited(typed);
            }
        });
        // A column's rows moved with its text the same: its runs' squiggles follow.
        let c = Rc::downgrade(self);
        self.note.column().set_on_rows(move || {
            if let Some(c) = c.upgrade() {
                c.spelling.text_replaced();
            }
        });
        // The editor text was replaced from code: squiggles follow, and ⌘Z must not cross the swap.
        let c = Rc::downgrade(self);
        self.note.set_on_text_set(move || {
            if let Some(c) = c.upgrade() {
                c.groups.borrow_mut().forget();
                c.spelling.text_replaced();
            }
        });
        self.history.connect(ui);
        // The frame claims the drawer's room while it is active, and follows the rest card's height.
        let f = Rc::downgrade(&self.frame);
        self.history.set_active_changed(move |active| {
            if let Some(f) = f.upgrade() {
                f.drawer_active(active);
            }
        });
        let f = self.frame.clone();
        ui.on_base_want_changed(move |want| f.on_base_want(want as f64));
        // Search's room follows the results' height.
        let f = self.frame.clone();
        ui.on_search_want_changed(move |want| f.on_search_want(want as f64));
        let f = self.frame.clone();
        ui.on_search_target_changed(move |_| f.wake_results());
        let f = self.frame.clone();
        ui.on_headroom_clicked(move || f.headroom_clicked());
        // A popup reaching past the card gets its room first; the spelling menu opens once the window has grown.
        let f = self.frame.clone();
        ui.on_popup_overhang(move |top, bottom| f.popup_overhang(top as f64, bottom as f64));
        // The spelling menu of the editor or of the run right-clicked (the same rows, so the same height).
        let (f, w, s) = (self.frame.clone(), ui.as_weak(), Rc::downgrade(&self.spelling));
        ui.global::<EditorBridge>().on_menu_wanted(move || {
            let Some(ui) = w.upgrade() else { return };
            let run = s.upgrade().and_then(|s| s.menu_run());
            let w = w.clone();
            f.grow_for_menu(ui.get_spell_menu_h() as f64, move || {
                if let Some(ui) = w.upgrade() {
                    match run {
                        Some(i) => ui.invoke_show_run_menu(i as i32),
                        None => ui.invoke_show_spell_menu(),
                    }
                }
            });
        });
        self.nav.connect(ui);
        // A level change landed in Compose or History: ✓ follows the compose text again (a note's is `NoteCtl`'s).
        let c = Rc::downgrade(self);
        self.nav.set_on_landed(move || {
            if let Some(c) = c.upgrade() {
                c.sync_text();
                c.render();
            }
        });
        // The view or a note's mode changed: compose's screenshot chip shows only where no note is edited, and the
        // trash button is the note's Delete or the reopened draft's Discard.
        let c = Rc::downgrade(self);
        self.nav.set_on_view_changed(move || {
            if let Some(c) = c.upgrade() {
                c.render_shot_on();
                c.render_trash();
            }
        });
        self.search.connect(ui);
        let c = Rc::downgrade(self);
        self.search.set_on_edited(move |q| {
            if let Some(c) = c.upgrade() {
                c.update_search_tags(q);
            }
        });
        let c = Rc::downgrade(self);
        ui.on_search_caret_moved(move || {
            if let Some(c) = c.upgrade() {
                c.search_caret_moved();
            }
        });
        let c = Rc::downgrade(self);
        self.history.set_restore(move |id| c.upgrade().is_some_and(|c| c.restore_draft(Some(id))));
        // The router's reads (a note's open, a draft's restore) land through the panel's hop, as its writes do; a
        // restore whose read landed late says and renders what a restore does.
        self.nav.set_hop(self.nav_hop());
        let c = Rc::downgrade(self);
        self.nav.set_on_restored(move |landing| {
            if let Some(c) = c.upgrade() {
                c.restore_landed_late(landing);
            }
        });
        let f = self.frame.clone();
        ui.global::<EditorBridge>().on_menu_open_changed(move |open| {
            if !open {
                f.menu_closed();
            }
        });
        let c = self.clone();
        let c2 = self.clone();
        self.spelling.connect(
            ui,
            move |run, range, old, guess| c.replace_guess(run, range, old, guess),
            move |on| {
                let hook = c2.setting_hook.borrow().clone();
                hook("spell_check", if on { "true" } else { "false" });
            },
        );
    }
}

/// Called from any thread (hotkey, tray menu).
fn dispatch_later(i: Input) {
    let _ = slint::invoke_from_event_loop(move || dispatch(i));
}

/// What opening Nōtrino again does (Finder, Spotlight, a Dock click, or a second launch handing off to this one): Settings
/// opens, or is raised, with the icon on or off. From any thread; nothing happens before the event loop exists.
pub fn reopen_later() {
    dispatch_later(Input::OpenSettings);
}

/// Shows the panel as the tray's "New note" does: a sandboxed run's `SIGUSR2` (`instance::listen_show`), how the smoke
/// run shows it. From any thread; nothing happens before the event loop exists.
pub fn show_later() {
    dispatch_later(Input::TrayNewNote);
}

/// The notes folder changed from outside and the index follows (`watch`): the panel and the browse window show it, on
/// the main thread. Called from any thread.
fn notes_changed_later() {
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
            ctl.notes_changed();
        }
        browse_notes_changed();
    });
}

/// The sync worker's `notify`, on its thread, after a run that changed something: on the main thread, the panel hears of
/// it (`Ctl::sync_ran`), told whether a note newly waits for a choice, and so does an open browse window.
fn sync_ran_later(ran: &notrino_core::syncer::Ran) {
    let needs_choice = !ran.new_choices.is_empty();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
            ctl.sync_ran(needs_choice);
        }
        browse_notes_changed();
    });
}

/// The fetch worker's `done`, on its thread, after each fetch: on the main thread, the panel (`Ctl::fetched`) and the
/// browse window (`BrowseCtl::fetched`) hear of it, and a file that arrived changed the notes an open browse window
/// shows.
fn fetched_later(f: crate::fetch::Fetched) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
            ctl.fetched(&f);
        }
        if let Some(b) = BROWSE.with(|b| b.borrow().clone()) {
            b.fetched(&f);
        }
        if f.ok {
            browse_notes_changed();
        }
    });
}

/// The notes changed (outside, or a save from the panel once indexed): an open browse window asks for its page again.
/// Main thread.
fn browse_notes_changed() {
    if let Some(b) = BROWSE.with(|b| b.borrow().clone()) {
        if b.is_open() {
            b.notes_changed();
        }
    }
}

/// A delete in either window hides its note in the other too: each window's news of its delete (`TrashNews`: begun,
/// ended) goes to the other's `other_trash`.
fn wire_trash_news(ctl: &Rc<Ctl>, browse: &Rc<BrowseCtl>) {
    let c = Rc::downgrade(ctl);
    browse.set_trash_news(move |n| {
        if let Some(c) = c.upgrade() {
            c.other_trash(&n);
        }
    });
    let b = Rc::downgrade(browse);
    ctl.set_trash_news(move |n| {
        if let Some(b) = b.upgrade() {
            b.other_trash(&n);
        }
    });
}

/// What browse writes shows in the panel at once, as each write lands (its Recent and an open search:
/// `Ctl::notes_changed`; `BrowseCtl::set_notes_written`): the watcher drops the app's own writes, so it never hears of
/// them. Browse's delete tells the panel through its own news (`wire_trash_news`).
fn wire_browse_writes(ctl: &Rc<Ctl>, browse: &Rc<BrowseCtl>) {
    let c = Rc::downgrade(ctl);
    browse.set_notes_written(move || {
        if let Some(c) = c.upgrade() {
            c.notes_changed();
        }
    });
}

/// `browse_notes_changed`, from any thread (`Ctl`'s notes hook, the OCR worker's).
fn browse_notes_changed_later() {
    let _ = slint::invoke_from_event_loop(browse_notes_changed);
}

/// A picture opened from `from`: the viewer takes `pics` (a note's, in body order) at `index`, then the Shell shows it.
fn open_viewer(from: Opener, pics: Vec<ViewPicture>, index: usize) {
    if let Some(v) = VIEWER.with(|v| v.borrow().clone()) {
        v.set_pictures(pics, index);
    }
    dispatch(Input::OpenViewer { from });
}

/// A window files dragged from Finder drop on, as `FileDrops` drives it: the panel (`panel_drops`) and the browse
/// window (`browse_drops`).
struct DropTarget {
    /// The window is on show: files hovering over one that went no longer do.
    shown: Box<dyn Fn() -> bool>,
    /// Files started hovering over the window, before the pointer is first read.
    hover_start: Box<dyn Fn()>,
    /// The pointer's y in the window, as its `files-y` takes it (`platform::pointer_in`); `None` when it can't be read.
    pointer_y: Box<dyn Fn() -> Option<f32>>,
    /// Sets the window's `files-y`, which its column turns into the drop line (−1: none).
    files_y: Box<dyn Fn(f32)>,
    /// The column the window edits a note in: it keeps the boundary the drop line showed last (`ColumnCtl::hover_end`).
    column: Rc<ColumnCtl>,
    /// The files dropped, in order, and where they land: at the boundary the drop line showed last, else where a paste
    /// would.
    take: Box<dyn Fn(Vec<PathBuf>, column_ctl::Landing)>,
}

/// Files dragged onto a window from Finder, through winit's three file events (`install`). While they hover, the
/// pointer's y goes to the window's `files-y` every 16 ms, so the column's drop line follows it. winit sends one event
/// per file dropped, all in one turn: the batch is taken once the turn is over (a zero-delay timer), and lands where the
/// drop line showed last.
struct FileDrops {
    me: RcWeak<FileDrops>,
    state: RefCell<FileDrop>,
    /// Runs while files hover: the pointer is read about once a frame.
    hover: slint::Timer,
    target: DropTarget,
}

/// How often the pointer is read while files hover: about once a frame.
const DROP_HOVER_TICK: Duration = Duration::from_millis(16);

impl FileDrops {
    fn new(target: DropTarget) -> Rc<FileDrops> {
        Rc::new_cyclic(|me| FileDrops { me: me.clone(), state: RefCell::default(), hover: slint::Timer::default(), target })
    }

    /// Hooks `window`'s winit events up to a new `FileDrops` for `target`: the three file events are its, and every
    /// other event propagates.
    fn install(window: &slint::Window, target: DropTarget) {
        use slint::winit_030::WinitWindowAccessor;
        let drops = FileDrops::new(target);
        window.on_winit_window_event(move |_, e| drops.event(e));
    }

    fn event(&self, e: &WinitEvent) -> EventResult {
        match e {
            WinitEvent::HoveredFile(_) => self.hovered(),
            WinitEvent::DroppedFile(p) => {
                self.state.borrow_mut().dropped(p.clone());
                // The batch's other files come in this same turn: it is taken once the turn is over (the first of these
                // takes them all).
                let me = self.me.clone();
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(d) = me.upgrade() {
                        d.land();
                    }
                });
            }
            WinitEvent::HoveredFileCancelled => self.left(),
            _ => return EventResult::Propagate,
        }
        EventResult::PreventDefault
    }

    /// Files came over the window (winit says so once per file): the hover starts, and the drop line follows the pointer.
    fn hovered(&self) {
        let started = !self.state.borrow().hovering();
        self.state.borrow_mut().hovered();
        if started {
            (self.target.hover_start)();
            let me = self.me.clone();
            self.hover.start(slint::TimerMode::Repeated, DROP_HOVER_TICK, move || {
                if let Some(d) = me.upgrade() {
                    d.follow();
                }
            });
            self.follow();
        }
    }

    /// `files-y` follows the pointer (−1 while it can't be read). Once the window went, the hover is over.
    fn follow(&self) {
        if !(self.target.shown)() {
            return self.left();
        }
        (self.target.files_y)((self.target.pointer_y)().unwrap_or(-1.0));
    }

    /// The hover is over: the drop line goes, and the pointer is no longer read.
    fn stop(&self) {
        self.hover.stop();
        (self.target.files_y)(-1.0);
    }

    /// The files left without dropping: the column forgets its boundary.
    fn left(&self) {
        self.state.borrow_mut().canceled();
        self.stop();
        self.target.column.hover_end();
    }

    /// The turn's batch lands at the boundary the drop line showed last, else where a paste would.
    fn land(&self) {
        let Some(files) = self.state.borrow_mut().take() else { return };
        self.stop();
        let at = self.target.column.hover_end().map_or(column_ctl::Landing::AfterCaret, column_ctl::Landing::Boundary);
        (self.target.take)(files, at);
    }
}

/// The panel as a place files from Finder drop (`FileDrops`): its column's drop line, and `Ctl::drop_files`. Over the
/// history list or search, or while the panel hides, no drop line shows (`Ctl::takes_drops`). Files coming over a note
/// being read end reading (`NoteCtl::files_over`): the drop line shows on the editor or column they land in.
fn panel_drops(ctl: &Rc<Ctl>, ui: &PanelWindow) -> DropTarget {
    let (c, w) = (ctl.clone(), ui.as_weak());
    let shown = Box::new(move || c.visible.get());
    let c = ctl.clone();
    let hover_start = Box::new(move || {
        if c.takes_drops() {
            c.note.files_over();
        }
    });
    let pointer_y = Box::new(move || w.upgrade().and_then(|ui| crate::platform::pointer_in(ui.window())).map(|(_, y)| y));
    let (c, w) = (ctl.clone(), ui.as_weak());
    let files_y = Box::new(move |y| {
        if let Some(ui) = w.upgrade() {
            ui.set_files_y(if c.takes_drops() { y } else { -1.0 });
        }
    });
    let c = ctl.clone();
    DropTarget {
        shown,
        hover_start,
        pointer_y,
        files_y,
        column: ctl.note.column(),
        take: Box::new(move |files, at| c.drop_files(files, at)),
    }
}

/// The browse window as a place files from Finder drop (`FileDrops`): the column a block is edited in, and
/// `BrowseCtl::drop_files`.
fn browse_drops(browse: &Rc<BrowseCtl>, win: &crate::BrowseWindow) -> DropTarget {
    let w = win.as_weak();
    let shown = Box::new(move || w.upgrade().is_some_and(|w| w.window().is_visible()));
    let w = win.as_weak();
    let pointer_y = Box::new(move || w.upgrade().and_then(|w| crate::platform::pointer_in(w.window())).map(|(_, y)| y));
    let w = win.as_weak();
    let files_y = Box::new(move |y| {
        if let Some(w) = w.upgrade() {
            w.set_files_y(y);
        }
    });
    let b = browse.clone();
    DropTarget {
        shown,
        hover_start: Box::new(|| {}),
        pointer_y,
        files_y,
        column: browse.column(),
        take: Box::new(move |files, at| b.drop_files(files, at)),
    }
}

/// What a `notrino://` link runs in the app (`Ctl`'s page hook): the browse window goes to the link's page
/// (`BrowseCtl::open_link`), and opens or is raised through the panel's browse hook.
pub(crate) fn page_link_hook(ctl: &Rc<Ctl>, browse: &Rc<BrowseCtl>) -> impl Fn(PageUri) + 'static {
    let (c, b) = (Rc::downgrade(ctl), Rc::downgrade(browse));
    move |uri| {
        if let (Some(c), Some(b)) = (c.upgrade(), b.upgrade()) {
            open_page_link(&c, &b, uri, chrono::Local::now().date_naive());
        }
    }
}

/// What Resolve… in the panel runs (`Ctl::set_conflicts_hook`): Browse opens at the Conflicts page, at the note's row
/// (`BrowseCtl::open_conflicts`), as a page link opens its page.
pub(crate) fn conflicts_link_hook(ctl: &Rc<Ctl>, browse: &Rc<BrowseCtl>) -> impl Fn(Option<&Path>) + 'static {
    let (c, b) = (Rc::downgrade(ctl), Rc::downgrade(browse));
    move |note| {
        if let (Some(c), Some(b)) = (c.upgrade(), b.upgrade()) {
            b.open_conflicts(note.map(Path::to_path_buf));
            c.open_browse();
        }
    }
}

/// What a link in a note read in the panel runs when Browse opens for it (`Ctl::set_browse_link_hook`): a page link
/// opens its page, as a `notrino://` link does (`open_page_link`); a link several notes match opens its note on its
/// day, the link's chip listing them (`BrowseCtl::open_at_link`).
pub(crate) fn browse_link_hook(ctl: &Rc<Ctl>, browse: &Rc<BrowseCtl>) -> impl Fn(BrowseLink) + 'static {
    let (c, b) = (Rc::downgrade(ctl), Rc::downgrade(browse));
    move |link| {
        let (Some(c), Some(b)) = (c.upgrade(), b.upgrade()) else { return };
        match link {
            BrowseLink::Page(uri) => open_page_link(&c, &b, uri, chrono::Local::now().date_naive()),
            BrowseLink::Ambiguous { note, link } => {
                b.open_at_link(note, link);
                c.open_browse();
            }
        }
    }
}

/// The page first: a hidden window's fresh show (`BrowseCtl::opened`) goes to it, one step on from Today, whether the
/// Shell shows it at once or later (`dispatch` queues an input while the Shell handles another).
fn open_page_link(ctl: &Ctl, browse: &BrowseCtl, uri: PageUri, today: NaiveDate) {
    browse.open_link(Page::from_uri(uri, today));
    ctl.open_browse();
}

/// A `notrino://` URL arrived (Get URL Apple event): its page goes to `Ctl::open_page`; anything that does not parse is
/// logged (`ignored_link_line`) and ignored. Main thread. A URL that launches the app cold may come before the handler
/// exists and is dropped.
pub(crate) fn open_url(url: &str) {
    let Some(page) = PageUri::parse(url) else {
        log::warn!("{}", ignored_link_line(url));
        return;
    };
    if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
        ctl.open_page(page);
    }
}

/// The most characters of an ignored URL the log shows.
const IGNORED_URL_SHOWN: usize = 200;

/// The log line for a URL `open_url` ignores: its first `IGNORED_URL_SHOWN` characters quoted and escaped (`{:?}`), so
/// a line break in it can't start a forged log line, then `…` and its length when it was cut.
fn ignored_link_line(url: &str) -> String {
    let shown: String = url.chars().take(IGNORED_URL_SHOWN).collect();
    if shown.len() == url.len() {
        format!("ignored link {shown:?}")
    } else {
        format!("ignored link {shown:?}… ({} chars)", url.chars().count())
    }
}

/// Side of the menu-bar icon in pixels: tray-icon shows it 22 pt tall on macOS, so 44 px is sharp on Retina.
const TRAY_ICON_PX: u32 = 44;
/// The Nōtrino mark as a menu-bar template image: black RGBA whose alpha is the drawing (macOS tints it for the
/// menu bar), rendered from `docs/brand/tracks.json` with the left stem at 75%.
const TRAY_ICON_RGBA: &[u8] = include_bytes!("../assets/menubar-icon-44.rgba");

fn tray_icon_image() -> Icon {
    Icon::from_rgba(TRAY_ICON_RGBA.to_vec(), TRAY_ICON_PX, TRAY_ICON_PX).expect("tray icon")
}

/// The pulse a plain save plays on `icon` (macOS), under the app's Reduce Motion (`HistoryCtl::reduce_motion`, read
/// at each play); none without an icon, or elsewhere, where a plain save says "Saved" in the tooltip as before.
fn save_pulse(icon: Option<&TrayIcon>, ctl: &Ctl) -> Option<Rc<dyn crate::toast::Pulse>> {
    #[cfg(target_os = "macos")]
    if let Some(icon) = icon {
        let hist = Rc::downgrade(&ctl.history);
        let pulse = crate::platform::TrayPulse::new(icon, move || hist.upgrade().is_some_and(|h| h.reduce_motion()));
        return pulse.map(|p| Rc::new(p) as Rc<dyn crate::toast::Pulse>);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (icon, ctl);
    None
}

/// The menu-bar menu, top to bottom: each item's title and the input it raises.
fn tray_items() -> [(String, Input); 6] {
    [
        ("New note".into(), Input::TrayNewNote),
        ("Browse notes".into(), Input::OpenBrowse),
        (format!("About {}", crate::DISPLAY_NAME), Input::OpenAbout),
        ("Check for Updates…".into(), Input::CheckForUpdates),
        ("Settings…".into(), Input::OpenSettings),
        (format!("Quit {}", crate::DISPLAY_NAME), Input::Quit),
    ]
}

/// The menu-bar menu's item for what the updater offers, if anything, which sits just above Quit: Restart to Update
/// (x.y.z) while an update is ready, Move to Applications… while updates pause on the disk image or translocated.
fn tray_offer(s: &crate::update::Status) -> Option<(String, Input)> {
    use crate::update::{place::Placement, Status};
    match s {
        Status::Ready(v) => Some((format!("Restart to Update ({v})"), Input::RestartToUpdate)),
        Status::Paused(Placement::DiskImage | Placement::Translocated { .. }) => Some(("Move to Applications…".into(), Input::MoveToApplications)),
        _ => None,
    }
}

/// What a menu-bar menu item raises, by its id, in menu order: read on any thread (`MenuEvent`'s handler), so an item
/// added later routes once its id is here.
type TrayRoutes = Arc<std::sync::Mutex<Vec<(MenuId, Input)>>>;

/// The menu-bar menu's items as they change while the app runs (`TrayOffer`): muda's menu (made and changed on the
/// main thread only), or a test's list.
pub(crate) trait TrayMenu {
    /// Inserts an item titled `title` at `at` (0: the top); its id.
    fn insert(&mut self, title: &str, at: usize) -> Result<MenuId, String>;
    /// Removes the item `id`.
    fn remove(&mut self, id: &MenuId) -> Result<(), String>;
}

/// muda's menu, with the items inserted while the app runs (a removal takes the item itself).
struct MudaMenu {
    menu: Menu,
    added: Vec<MenuItem>,
}

impl TrayMenu for MudaMenu {
    fn insert(&mut self, title: &str, at: usize) -> Result<MenuId, String> {
        let item = MenuItem::new(title, true, None);
        self.menu.insert(&item, at).map_err(|e| e.to_string())?;
        let id = item.id().clone();
        self.added.push(item);
        Ok(id)
    }

    fn remove(&mut self, id: &MenuId) -> Result<(), String> {
        let at = self.added.iter().position(|item| item.id() == id).ok_or_else(|| format!("no item {}", id.as_ref()))?;
        let item = self.added.remove(at);
        self.menu.remove(&item).map_err(|e| e.to_string())
    }
}

/// The menu-bar menu while the app runs: the item the updater offers just above Quit (`tray_offer`), each item's route
/// kept with it in `routes`.
pub(crate) struct TrayOffer {
    menu: Box<dyn TrayMenu>,
    routes: TrayRoutes,
    /// The item offered now: its id, title and input.
    shown: Option<(MenuId, String, Input)>,
}

impl TrayOffer {
    /// Over `menu`, whose items `routes` lists in order.
    pub(crate) fn new(menu: Box<dyn TrayMenu>, routes: TrayRoutes) -> TrayOffer {
        TrayOffer { menu, routes, shown: None }
    }

    /// Offers `offer` just above Quit in place of what is offered now; none takes that away. The same offer again
    /// changes nothing. An item the menu won't remove stays, routed as before, and the next offer tries again: the menu
    /// and its routes never part.
    pub(crate) fn offer(&mut self, offer: Option<(String, Input)>) {
        if self.shown.as_ref().map(|(_, title, i)| (title.clone(), *i)) == offer {
            return;
        }
        let Ok(mut routes) = self.routes.lock() else { return };
        if let Some((id, title, input)) = self.shown.take() {
            if let Err(e) = self.menu.remove(&id) {
                log::warn!("couldn't take {title:?} out of the menu-bar menu: {e}");
                self.shown = Some((id, title, input));
                return;
            }
            routes.retain(|(r, _)| *r != id);
        }
        let Some((title, input)) = offer else { return };
        let at = routes.iter().position(|&(_, i)| i == Input::Quit).unwrap_or(routes.len());
        match self.menu.insert(&title, at) {
            Ok(id) => {
                routes.insert(at, (id.clone(), input));
                self.shown = Some((id, title, input));
            }
            Err(e) => log::warn!("couldn't add {title:?} to the menu-bar menu: {e}"),
        }
    }
}

/// The menu-bar icon and its menu, kept for the app's life; what the updater offers changes the menu while it runs
/// (`connect_tray`).
pub(crate) struct Tray {
    pub(crate) icon: TrayIcon,
    pub(crate) offer: Rc<RefCell<TrayOffer>>,
}

fn build_tray() -> Result<Tray, String> {
    let menu = Menu::new();
    let items: Vec<(MenuItem, Input)> = tray_items().into_iter().map(|(title, i)| (MenuItem::new(&title, true, None), i)).collect();
    for (item, _) in &items {
        menu.append(item).map_err(|e| e.to_string())?;
    }
    let routes: TrayRoutes = Arc::new(std::sync::Mutex::new(items.iter().map(|(item, i)| (item.id().clone(), *i)).collect()));
    let r = routes.clone();
    // Any thread: the Ctl settings hook is the main thread's, so Settings opens through the dispatch queue.
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let raised = r.lock().ok().and_then(|r| r.iter().find(|(id, _)| *id == e.id).map(|&(_, i)| i));
        if let Some(i) = raised {
            dispatch_later(i);
        }
    }));
    let builder = TrayIconBuilder::new().with_menu(Box::new(menu.clone())).with_tooltip(crate::DISPLAY_NAME);
    // macOS draws a template from its alpha alone, tinted for the menu bar and its highlight.
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(tray_icon_image());
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(tray_icon_image());
    let icon = builder.build().map_err(|e| e.to_string())?;
    let offer = TrayOffer::new(Box::new(MudaMenu { menu, added: Vec::new() }), routes);
    Ok(Tray { icon, offer: Rc::new(RefCell::new(offer)) })
}

/// The menu-bar menu follows `u`: what its status offers (`tray_offer`) sits just above Quit, now and at every change.
pub(crate) fn connect_tray(u: &UpdateCtl, t: &Rc<RefCell<TrayOffer>>) {
    t.borrow_mut().offer(tray_offer(&u.status()));
    let w = Rc::downgrade(t);
    u.on_change(move |s| {
        if let Some(t) = w.upgrade() {
            t.borrow_mut().offer(tray_offer(s));
        }
    });
}

/// The panel follows `u`: the first show after an update is ready says so in the footer, once
/// (`UpdateCtl::take_ready_hint`), with Restart, which restarts (`UpdateCtl::restart`); the line ends once the update
/// isn't ready.
pub(crate) fn connect_ready_hint(u: &Rc<UpdateCtl>, ctl: &Rc<Ctl>) {
    let (w, w2) = (Rc::downgrade(u), Rc::downgrade(u));
    ctl.set_ready_hooks(
        move || w.upgrade().and_then(|u| u.take_ready_hint()),
        move || {
            if let Some(u) = w2.upgrade() {
                let _ = u.restart(); // a failure shows as Failed in About, and ends the line
            }
        },
    );
    let c = Rc::downgrade(ctl);
    u.on_change(move |s| {
        if matches!(s, crate::update::Status::Ready(_)) {
            return;
        }
        if let Some(c) = c.upgrade() {
            c.end_ready_hint();
        }
    });
}

/// Shows `u`'s status in `sc`'s About card (and the About window's), now and at every change: its line
/// (`UpdateCtl::line`, which says why a move to Applications failed), its button, which runs what the status offers
/// (`UpdateCtl::act`), and Release notes unless updates are off (a development build). A change of the
/// `check_updates` setting reaches `u` (`UPDATES`).
pub(crate) fn connect_updates(u: &Rc<UpdateCtl>, sc: &Rc<SettingsCtl>) {
    let show = {
        let (sc, w) = (Rc::downgrade(sc), Rc::downgrade(u));
        move |s: &crate::update::Status| {
            if let (Some(sc), Some(u)) = (sc.upgrade(), w.upgrade()) {
                sc.set_update(&u.line(), status_action(s), *s != crate::update::Status::Off);
            }
        }
    };
    show(&u.status());
    u.on_change(show);
    let w = Rc::downgrade(u);
    sc.set_update_action_hook(move || {
        if let Some(u) = w.upgrade() {
            u.act();
        }
    });
    UPDATES.with(|x| *x.borrow_mut() = Some(u.clone()));
}

/// This run's updater: Velopack's (none in a development build), for the bundle where it runs (outside a bundle,
/// where it is), its record beside `settings.toml`, checking on its own as the setting says. Its Restart quits through
/// Quit once the update is handed off, and its Move to Applications (macOS, from a bundle) once the moved copy started
/// (`pump`: the drafts and everything else stored, as on any quit).
fn updater(st: &AppState) -> Rc<UpdateCtl> {
    use crate::update::place::{classify, MacProbe, Placement};
    let bundle = crate::platform::app_paths().bundle.clone();
    let placement = bundle.as_deref().map_or(Placement::Writable, |b| classify(b, &MacProbe));
    let u = UpdateCtl::new(crate::update::velo::velopack_backend(), placement, crate::update::record::path(), st.settings.get().check_updates, env!("CARGO_PKG_VERSION"), crate::slint_loop::ui());
    u.set_quit_hook(|| dispatch_later(Input::Quit));
    #[cfg(target_os = "macos")]
    if let Some(b) = bundle {
        u.set_mover(b, Rc::new(crate::update::mover::MacOps));
    }
    u
}

/// Routes a press of either global shortcut (any thread; once per run: global-hotkey keeps the first handler). Only
/// `Pressed`: global-hotkey also sends `Released`, which would hide the panel the press just showed.
fn set_hotkey_handler(route: impl Fn(u32) -> Option<Slot> + Send + Sync + 'static) {
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        if e.state != HotKeyState::Pressed {
            return;
        }
        match route(e.id) {
            Some(Slot::Open) => {
                trace::log("hotkey");
                dispatch_later(Input::Hotkey);
            }
            Some(Slot::Shot) => {
                trace::log("shot-hotkey");
                dispatch_later(Input::ShotHotkey);
            }
            None => {}
        }
    }));
}

/// Installs Slint's winit backend so an unbundled binary starts as an Accessory app that does not
/// activate itself (winit's default is Regular + `activateIgnoringOtherApps`, which steals focus
/// and flashes a Dock icon at launch). Must run before any component is created.
#[cfg(target_os = "macos")]
fn select_backend() -> Result<(), slint::PlatformError> {
    use slint::winit_030::winit::{
        event_loop::EventLoop,
        platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS},
    };
    let mut b = EventLoop::with_user_event();
    b.with_activation_policy(ActivationPolicy::Accessory);
    b.with_activate_ignoring_other_apps(false);
    // femtovg on wgpu (Metal) so the Metal layer can present with the resize transaction; `NOTRINO_RENDERER=femtovg`
    // selects the GL renderer for A/B.
    let renderer = std::env::var("NOTRINO_RENDERER").unwrap_or_else(|_| "femtovg-wgpu".into());
    slint::BackendSelector::new().with_winit_event_loop_builder(b).renderer_name(renderer).select()
}

#[cfg(not(target_os = "macos"))]
fn select_backend() -> Result<(), slint::PlatformError> {
    Ok(())
}

/// The editor menu's Check Spelling changes the setting as its row does (weak: `sc` holds the panel's `Ctl`).
pub(crate) fn connect_setting_hook(ctl: &Rc<Ctl>, sc: &Rc<SettingsCtl>) {
    let sc_weak = Rc::downgrade(sc);
    ctl.set_setting_hook(move |id, raw| {
        if let Some(sc) = sc_weak.upgrade() {
            sc.change(id, raw);
        }
    });
}

/// Runs the app: stays hidden (menu bar only) until the hotkey or the tray's "New note".
pub fn run(st: AppState) -> Result<(), slint::PlatformError> {
    select_backend()?;
    let st = Arc::new(st);
    // A write not landed in time shows its stalled line from a poll on this thread.
    service::on_stall_listed(stall_poll);
    // The OCR worker, before anything can save: it reads each screenshot a save writes, and runs the launch sweep once
    // the catch-up has filled the index (`watch::spawn_launch_work`).
    let _ = st.ocr_jobs.set(crate::ocrjob::OcrQueue::start(st.clone()));
    // The sync worker, before the watcher and the launch work feed it; the fetch worker too, which they and it ask.
    let _ = st.sync_jobs.set(crate::sync::SyncWorker::start(&st, sync_ran_later));
    let _ = st.fetch_jobs.set(crate::fetch::Fetcher::start(&st, fetched_later));
    let panel = PanelWindow::new()?;
    // The Settings window: Esc, ⌘W and the close button hide it (never quit); ⌘Q quits.
    let settings_win = crate::SettingsWindow::new()?;
    settings_win.on_close_requested(|| dispatch(Input::SettingsClosed));
    settings_win.on_quit(|| dispatch(Input::Quit));
    settings_win.window().on_close_requested(|| {
        dispatch(Input::SettingsClosed);
        slint::CloseRequestResponse::KeepWindowShown
    });
    // The About window: the same, with its own close.
    let about_win = crate::AboutWindow::new()?;
    about_win.on_close_requested(|| dispatch(Input::AboutClosed));
    about_win.on_quit(|| dispatch(Input::Quit));
    about_win.window().on_close_requested(|| {
        dispatch(Input::AboutClosed);
        slint::CloseRequestResponse::KeepWindowShown
    });
    let ctl = Ctl::new(st.clone(), &panel, crate::spell::system(), &MotionConfig::load(&user_path()));
    ctl.history.set_recorder(crate::motion::record::Recorder::from_env());
    if std::env::var_os("NOTRINO_TUNE").is_some_and(|v| v == "1") {
        ctl.history.enable_tune(user_path());
    }
    ctl.connect(&panel);
    // The 300 ms draft autosaves are written on a thread of their own, never this one; where each landed comes back
    // through the event loop.
    st.draft_writer.set_report(ctl.draft_report());
    st.draft_writer.start(&st);
    // Files dragged from Finder onto the panel: the drop line follows the pointer, and they land where it showed.
    FileDrops::install(panel.window(), panel_drops(&ctl, &panel));
    // The browse window: its loader (thread `notrino-browse`) answers through the event loop, and so do the thumbnail
    // worker's deliveries for it. ⌘W and the close button hide it (never quit); ⌘Q quits; Esc never hides it.
    let browse_win = crate::BrowseWindow::new()?;
    let loader = crate::browse::loader::Loader::spawn(st.clone(), crate::platform::preview, |r| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(b) = BROWSE.with(|b| b.borrow().clone()) {
                b.on_reply(r);
            }
        });
    });
    let browse = BrowseCtl::new(st.clone(), &browse_win, loader);
    browse.connect();
    browse.set_hop(|d| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(b) = BROWSE.with(|b| b.borrow().clone()) {
                d(&b);
            }
        });
    });
    // Pictures attached to the block being edited, and a note created with them, copy on the copy thread, and land
    // through the event loop.
    let copier = st.clone();
    browse.set_copier(move |job| {
        crate::attach::on_copy_thread(&copier, &crate::slint_loop::ui(), job, |landed| {
            if let Some(b) = BROWSE.with(|b| b.borrow().clone()) {
                landed(&b);
            }
        });
    });
    // What the browse window says while it is hidden (pictures copied after their edit ended) goes on the menu-bar
    // icon, as the panel's hidden notices do.
    let c = Rc::downgrade(&ctl);
    browse.set_hidden_notice(move |n| {
        if let Some(c) = c.upgrade() {
            c.notify_hidden(n);
        }
    });
    // A delete in either window hides its note in the other too, and its landing reloads both; what browse writes
    // otherwise (a tag, a pin, a save, a rename, a bulk change, a Restore…) shows in the panel at once.
    wire_trash_news(&ctl, &browse);
    wire_browse_writes(&ctl, &browse);
    // The column a block is edited in: its thumbnails come back through the event loop, with the browse window.
    let w = browse_win.as_weak();
    browse.column().set_hop(move |d| {
        let _ = w.upgrade_in_event_loop(move |ui| {
            if let Some(b) = BROWSE.with(|b| b.borrow().clone()) {
                d(&b.column(), &ui);
            }
        });
    });
    BROWSE.with(|b| *b.borrow_mut() = Some(browse.clone()));
    // Files dragged from Finder onto the browse window: into the block being edited, as onto the panel.
    FileDrops::install(browse_win.window(), browse_drops(&browse, &browse_win));
    // The picture viewer: Esc, Space, ⌘W and the close request close it (never quit); ⌘Q quits. Its decoder (thread
    // `viewer`) delivers through the event loop. Its zoom spring and Reduce Motion are the panel's live motion config.
    let viewer_win = crate::ViewerWindow::new()?;
    viewer_win.on_close_requested(|| dispatch(Input::ViewerClosed));
    viewer_win.on_quit(|| dispatch(Input::Quit));
    viewer_win.window().on_close_requested(|| {
        dispatch(Input::ViewerClosed);
        slint::CloseRequestResponse::KeepWindowShown
    });
    let decoder = crate::viewer::decode::Decoder::spawn(st.thumbs.dir().map(Path::to_path_buf), |d| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(v) = VIEWER.with(|v| v.borrow().clone()) {
                v.on_decoded(d);
            }
        });
    });
    let viewer = ViewerCtl::new(&viewer_win, Rc::new(decoder));
    let hist = Rc::downgrade(&ctl.history);
    viewer.set_spring_source(move || {
        hist.upgrade().and_then(|h| h.viewer_zoom()).unwrap_or_else(|| crate::motion::config::ViewerCfg::default().zoom())
    });
    let hist = Rc::downgrade(&ctl.history);
    viewer.set_reduce_source(move || hist.upgrade().is_some_and(|h| h.reduce_motion()));
    // A closed viewer keeps no GPU memory (macOS): a finished close orders the window out and lets it go 30 s later, an
    // open before then keeps it, and one after rebuilds it.
    let w = viewer_win.as_weak();
    viewer.set_graphics_hook(move |g| {
        w.upgrade().is_some_and(|w| match g {
            Graphics::Restore => crate::platform::restore_graphics(w.window()),
            Graphics::Release => {
                crate::platform::release_graphics(w.window());
                true
            }
        })
    });
    VIEWER.with(|v| *v.borrow_mut() = Some(viewer.clone()));
    // Every way of opening a picture shows it in the viewer, among its note's pictures: the panel's column, and the
    // browse window's page and the column a block is edited in. Open in Preview still opens the default app (the
    // column's preview seam, and the loader's).
    ctl.note.column().set_viewer(|pics, i| open_viewer(Opener::Panel, pics, i));
    browse.set_viewer(|pics, i| open_viewer(Opener::Browse, pics, i));
    // A `notrino://` link opens its page there, and so does a link in a note the panel reads that Browse opens for; the
    // OCR worker's reindex reloads it, as a save from the panel does (`Ctl`'s notes hook).
    ctl.set_page_hook(page_link_hook(&ctl, &browse));
    ctl.set_conflicts_hook(conflicts_link_hook(&ctl, &browse));
    ctl.set_browse_link_hook(browse_link_hook(&ctl, &browse));
    if let Some(q) = st.ocr_jobs.get() {
        let hook = ctl.notes_hook();
        q.set_on_indexed(move || hook());
    }
    // The global shortcuts, registered once the app is attached. Lives until the loop returns: dropping its manager
    // unregisters them.
    let hotkeys = HotkeyCtl::new();
    // Shows or hides the menu-bar icon; its sink is the tray, once the tray is built.
    let tray_switch = TraySwitch::new();
    // The settings store (the file the app launched with, and the notes folder in use) behind the Settings window.
    let settings_path = notrino_core::Settings::default_path();
    let apply = AppApply::new(ctl.clone(), &settings_path, hotkeys.clone(), crate::platform::login::system(), tray_switch.clone());
    let store = Rc::new(SettingsStore::new(st.settings.get(), settings_path, Box::new(apply)).running_on(st.store.root()));
    let ledger = LedgerCtl::new(&settings_win);
    let hist = Rc::downgrade(&ctl.history);
    ledger.set_spring_source(move || {
        hist.upgrade().and_then(|h| h.settings_jump()).unwrap_or_else(|| crate::motion::config::SettingsCfg::default().jump())
    });
    let sc = SettingsCtl::new(store, &settings_win, ledger);
    let hist = Rc::downgrade(&ctl.history);
    sc.set_reduce_source(move || hist.upgrade().is_some_and(|h| h.reduce_motion()));
    connect_setting_hook(&ctl, &sc);
    sc.set_recording_hook(recording_hook(hotkeys.clone(), tray_switch.clone(), st.clone()));
    // The window's frame (title bar and edges) follows the colors its `Theme` wears; so does the About window's, its twin.
    let (sw, aw) = (settings_win.as_weak(), about_win.as_weak());
    sc.set_chrome_hook(move |c| {
        if let Some(w) = sw.upgrade() {
            crate::platform::dress_frame(w.window(), Some(c));
        }
        if let Some(w) = aw.upgrade() {
            crate::platform::dress_frame(w.window(), Some(c));
        }
    });
    // The notes folder row: Choose… is the system's folder dialog as a sheet on Settings, Reveal opens Finder (on the
    // folder in use while the stored one isn't available), and Relaunch (once the settings are saved) starts the new
    // Nōtrino before this one quits (`relaunch_now`). First the drafts and settings are stored and the Settings window's
    // spot kept, and the shortcuts and icon let go; once it started, this one quits through the usual path, writing no
    // state. A start that fails takes the shortcuts and icon back, and the folder row says so.
    let sw = settings_win.as_weak();
    sc.set_folder_picker(move |start, done| match sw.upgrade() {
        Some(w) => crate::platform::pick_folder(w.window(), &start, done),
        None => done(None),
    });
    let st4 = st.clone();
    sc.set_reveal_hook(move |p| crate::platform::reveal(&reveal_target(&st4, p)));
    // The About section's buttons: Show in Finder shows a place (the log file selected), Copy Info copies the facts, and
    // the project's page opens in the browser.
    sc.set_locate_hook(crate::platform::show_in_file_manager);
    sc.set_copy_hook(crate::platform::copy_text);
    sc.set_open_url_hook(crate::platform::open_url);
    let (c, sc_weak, hk, ts, st6) = (ctl.clone(), Rc::downgrade(&sc), hotkeys.clone(), tray_switch.clone(), st.clone());
    sc.set_relaunch_hook(move || {
        let prep = || {
            flush_drafts(&c);
            if let Some(sc) = sc_weak.upgrade() {
                let _ = sc.flush(); // a failure is logged; Relaunch saved just before
            }
            APP.with(|a| match a.try_borrow_mut() {
                Ok(mut a) => {
                    if let Some(app) = a.as_mut() {
                        app.host.remember_settings_spot();
                        app.host.remember_browse_frame();
                    }
                }
                Err(_) => log::warn!("relaunch: the Settings and browse windows' places weren't kept (the app was busy)"),
            });
            let_go(&hk, &ts);
        };
        let undo = || take_back(&hk, &ts, &st6.settings.get(), st6.forces_icon());
        match relaunch_now(&RELAUNCH, prep, crate::platform::relaunch, undo) {
            Some(true) => dispatch_later(Input::Quit),
            Some(false) => {
                RELAUNCH_FAILED.store(true, Ordering::SeqCst);
                if let Some(sc) = sc_weak.upgrade() {
                    sc.refresh();
                }
            }
            None => {} // an earlier press started the new Nōtrino; its quit is on the way
        }
    });
    sc.connect();
    // This app's facts in the About section, and the About window as its twin (each show fills it again).
    sc.set_about(about_info(&st));
    sc.attach_about_window(&about_win);
    // The updater: its status in both About cards and, once ready, in the panel's footer once; its first look a minute
    // from now. (The menu-bar menu follows it once the tray is built.)
    let update = updater(&st);
    connect_updates(&update, &sc);
    connect_ready_hint(&update, &ctl);
    update.start();
    connect_system_appearance(&ctl, &panel, &sc);
    // The tray is built later (once the NSWindow exists); toasts reach it through this slot.
    let toaster = Rc::new(RefCell::new(None::<crate::toast::Toaster>));
    let slot = toaster.clone();
    ctl.set_toast_sink(move |n| {
        if let Some(t) = slot.borrow().as_ref() {
            t.show(n);
        }
    });
    ctl.render();
    // The frame clock: a resize whose size Slint learned late lands first and the search results region steps; the history
    // drawer ticks before each render while it is moving. Each asks for the next frame while it moves. After it: the shadow follows a grown card, a hide finishes.
    let hist = Rc::downgrade(&ctl.history);
    let frame = Rc::downgrade(&ctl.frame);
    let pwt_done = std::cell::Cell::new(false);
    if let Err(e) = panel.window().set_rendering_notifier(move |state, _| match state {
        slint::RenderingState::BeforeRendering => {
            if let Some(f) = frame.upgrade() {
                f.before_render();
            }
            if let Some(h) = hist.upgrade() {
                h.frame();
            }
            // The blur under the card takes this frame's card (the ticks above may have moved it).
            sync_see_through_now();
        }
        slint::RenderingState::AfterRendering => {
            if let Some(f) = frame.upgrade() {
                f.after_render();
            }
            // Once, on the first frame after the host is attached (the Metal layer exists by then).
            if !pwt_done.get() {
                APP.with(|a| {
                    if let Ok(a) = a.try_borrow() {
                        if let Some(app) = a.as_ref() {
                            pwt_done.set(true);
                            app.host.panel.enable_present_with_transaction();
                        }
                    }
                });
            }
            if trace::enabled() && AWAIT_FRAME.swap(false, Ordering::SeqCst) {
                trace::log("frame");
            }
            if trace::enabled() {
                if let Ok(len) = usize::try_from(AWAIT_TYPED.swap(-1, Ordering::SeqCst)) {
                    trace::log_typed_frame(len);
                }
            }
        }
        _ => {}
    }) {
        log::warn!("rendering notifier unavailable ({e}); the history drawer will not animate");
    }
    CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));
    // The watcher first, so nothing that changes during the catch-up is missed; all of these report on the main thread.
    // After a wake or a volume mount the drafts waiting in memory are tried again, the watcher is replaced and the
    // folder scanned, and OCR sweeps again, on a worker (`after_wake`); a folder on a network volume is scanned on a
    // timer too.
    crate::watch::start(&st, notes_changed_later);
    crate::watch::spawn_launch_work(st.clone(), notes_changed_later);
    crate::watch::spawn_rescans(&st, crate::watch::RESCAN_EVERY, notes_changed_later);
    let st5 = st.clone();
    crate::platform::on_wake_or_mount(move || {
        let st = st5.clone();
        std::thread::spawn(move || after_wake(&st, notes_changed_later));
    });
    panel.on_escape(|| dispatch(Input::Esc));
    panel.on_quit(|| dispatch(Input::Quit));
    panel.window().on_close_requested(|| {
        dispatch(Input::Close);
        slint::CloseRequestResponse::KeepWindowShown
    });
    // The NSWindow only exists once shown; park it offscreen for the one frame before we restyle and hide it.
    panel.window().set_position(slint::PhysicalPosition::new(-10_000, -10_000));
    panel.show()?;
    // The viewer's too, beside it: from then on `ViewerHost` shows and hides it. Elsewhere it shows only when it opens.
    #[cfg(target_os = "macos")]
    {
        viewer_win.window().set_position(slint::PhysicalPosition::new(-10_000, -10_000));
        viewer_win.show()?;
    }

    let keep = Rc::new(RefCell::new(None::<(PanelWindow, Option<Tray>)>));
    let keep2 = keep.clone();
    let st2 = st.clone();
    let p2 = panel.clone_strong();
    let ctl2 = ctl.clone();
    let sw2 = settings_win.clone_strong();
    let bw2 = browse_win.clone_strong();
    let aw2 = about_win.clone_strong();
    let vw2 = viewer_win.clone_strong();
    let v2 = viewer.clone();
    let b2 = browse.clone();
    let sc2 = sc.clone();
    let up2 = update.clone();
    let hk2 = hotkeys.clone();
    let ts2 = tray_switch.clone();
    // The NSWindows appear a little after the loop starts: poll until the panel's and (macOS) the viewer's window
    // handles exist, then attach once.
    let poll = Rc::new(slint::Timer::default());
    let poll2 = poll.clone();
    poll.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(10), move || {
        if p2.window().window_handle().window_handle().is_err() {
            return;
        }
        #[cfg(target_os = "macos")]
        if vw2.window().window_handle().window_handle().is_err() {
            return;
        }
        poll2.stop();
        let settings = st2.settings.get();
        let behavior = settings.window_behavior;
        let host = Rc::new(PanelHost::attach(&p2, behavior));
        ctl2.frame.attach(Rc::new(SeeThroughOps(host.clone())));
        let hist = Rc::downgrade(&ctl2.history);
        crate::platform::install_scroll_monitor(&host, move |ev| hist.upgrade().is_some_and(|h| h.on_scroll(ev))); // exactly once
        host.observe_focus(|| dispatch(Input::ResignActive), || dispatch(Input::BecameKey));
        crate::platform::on_terminate(will_terminate);
        // Opening Nōtrino again (Finder, Spotlight, a Dock click) opens Settings, or raises it, with the icon on or off.
        // A second launch's hand-off does the same (`main` listens for it with `reopen_later` too).
        crate::platform::on_reopen(reopen_later);
        crate::platform::on_open_url(|url| open_url(&url));
        host.hide();
        host.set_dock(DockPolicy::Accessory);
        // The viewer: losing the keyboard closes it (`Shell`: to another app, a click-away for the panel too), and ←/→
        // refit its window.
        let viewer_host = Rc::new(ViewerHost::attach(vw2.window()));
        viewer_host.observe_resign(|ours| dispatch(Input::ViewerResigned { to: if ours { KeyWent::Ours } else { KeyWent::OtherApp } }));
        // Without its GPU memory from 30 s after launch until the first open (`ViewerCtl::set_graphics_hook`).
        crate::platform::release_graphics(vw2.window());
        viewer_host.hide();
        #[cfg(target_os = "macos")]
        {
            let vh = viewer_host.clone();
            v2.set_frame_hook(move |r| vh.set_frame(r));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let w = vw2.as_weak();
            v2.set_frame_hook(move |r| {
                if let Some(w) = w.upgrade() {
                    place_viewer(w.window(), r);
                }
            });
        }
        let saved = st2.state_path.as_deref().map(crate::statefile::load).unwrap_or_default();
        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                shell: Shell::new(behavior),
                host: AppHost {
                    panel: host,
                    settings_win: sw2.clone_strong(),
                    settings: sc2.clone(),
                    settings_pos: None,
                    settings_spot: saved.settings_window,
                    browse_win: bw2.clone_strong(),
                    browse: b2.clone(),
                    about_win: aw2.clone_strong(),
                    update: up2.clone(),
                    browse_frame: saved.browse.and_then(|b| b.frame),
                    browse_placed: false,
                    viewer_win: vw2.clone_strong(),
                    viewer: v2.clone(),
                    viewer_host,
                    focus: Focus::default(),
                    st: st2.clone(),
                    ui: p2.as_weak(),
                    placement: placement::Placement::new(settings.panel_position, placement::default_path()),
                    gen: 0,
                    live_gen: Arc::new(AtomicU64::new(0)),
                    ctl: ctl2.clone(),
                    see_through: Cell::new(None),
                },
            })
        });
        // Built whatever the icon switch says, and hidden at once when the switch is off and there is no fallback (no
        // flash while the shortcuts attach); the sync below shows it again if Open Nōtrino turns out to be broken.
        let tray = build_tray().map_err(|e| log::warn!("tray failed: {e}")).ok();
        if let Some(t) = &tray {
            connect_tray(&up2, &t.offer);
        }
        let icon = tray.as_ref().map(|t| t.icon.clone());
        if let Some(t) = icon.clone() {
            ts2.set_sink(move |on| {
                if let Err(e) = t.set_visible(on) {
                    log::warn!("couldn't {} the menu-bar icon: {e}", if on { "show" } else { "hide" });
                }
            });
        }
        ts2.sync_unattached(&settings, st2.forces_icon());
        // A degraded toast holds a switched-off icon on until it ends; a plain save pulses the icon.
        let ts = ts2.clone();
        let pulse = save_pulse(icon.as_ref(), &ctl2);
        *toaster.borrow_mut() = Some(crate::toast::Toaster::new(icon, Rc::new(move |on| ts.hold(on)), pulse, crate::slint_loop::ui()));
        // Drafts waiting in memory pin their warning on the icon, held on, until they are written.
        let pin = toaster.clone();
        ctl2.set_waiting_sink(move |line| {
            if let Some(t) = pin.borrow().as_ref() {
                t.pin(line);
            }
        });
        ctl2.sync_waiting();
        if let (Some(wanted), Some(t)) = (st2.unavailable_root.as_deref(), toaster.borrow().as_ref()) {
            t.show(&Notice::Degraded(crate::folder::toast(wanted, st2.store.root(), notrino_core::places::home_dir().as_deref())));
        } else if let (true, Some(t)) = (st2.settings_unreadable, toaster.borrow().as_ref()) {
            t.show(&Notice::Degraded("Settings file has errors · using defaults for now".into()));
        }
        set_hotkey_handler(hk2.router());
        match GlobalHotKeyManager::new() {
            // A bench build registers its test shortcuts only, whatever the settings say.
            #[cfg(feature = "bench")]
            Ok(m) => hk2.attach_bench(Box::new(m)),
            #[cfg(not(feature = "bench"))]
            Ok(m) => hk2.attach(Box::new(m), &settings),
            Err(e) => {
                log::warn!("hotkey manager failed: {e}");
                // Both shortcut rows say so (the error is logged above); the chords are kept for a launch where the
                // manager starts.
                hk2.set_unavailable();
                // A bench build holds no chord even so: Settings can't save one (`BENCH_ONLY`).
                #[cfg(feature = "bench")]
                hk2.lock_bench();
                hk2.sync(&settings);
            }
        }
        // A broken Open Nōtrino or a fallback folder shows the icon whatever the switch says.
        ts2.sync(&settings, &hk2, st2.forces_icon());
        *keep2.borrow_mut() = Some((p2.clone_strong(), tray));
        pump(); // inputs queued before the app existed (an early Esc or Quit) run now, not at some later dispatch
        if trace::enabled() {
            trace::log_ready(std::process::id(), crate::platform::caret_blink_cycle().as_millis() as u64);
        }
    });
    let r = slint::run_event_loop_until_quit();
    drop(poll);
    r
}

#[cfg(test)]
pub(crate) mod key_tests {
    use super::*;
    use crate::error::{Cause, Op};
    use crate::theme::ToSlint;
    use crate::update::ctl::fakes::FakeBackend;
    use crate::update::place::Placement as UpdatePlacement;
    use crate::update::Status;
    use crate::HRow;
    use slint::platform::WindowEvent;
    use std::cell::Cell;

    fn press(w: &slint::Window, x: f32, y: f32, button: slint::platform::PointerEventButton) {
        let position = slint::LogicalPosition::new(x, y);
        // A real mouse sends a stream of moves; the first one into a new item only sets up hover.
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    #[test]
    fn the_menu_bar_icon_is_a_black_template_of_the_mark() {
        assert_eq!(TRAY_ICON_RGBA.len(), (TRAY_ICON_PX * TRAY_ICON_PX * 4) as usize);
        let px: Vec<_> = TRAY_ICON_RGBA.chunks(4).collect();
        assert!(px.iter().all(|p| p[..3] == [0, 0, 0]), "a template image is black; macOS supplies the color");
        let drawn = px.iter().filter(|p| p[3] > 0).count();
        assert!((400..1200).contains(&drawn), "{drawn} drawn pixels");
        let _ = tray_icon_image();
    }

    #[test]
    fn the_icon_shows_when_asked_for_or_when_the_main_shortcut_is_broken() {
        let w = |icon, err, fb| tray_wanted(&notrino_core::Settings { menu_bar_icon: icon, ..Default::default() }, err, fb);
        assert_eq!([w(true, false, false), w(true, true, false), w(false, false, false), w(false, true, false), w(false, false, true)], [true, true, false, true, true]);
        let t = TraySwitch::new();
        let log = Rc::new(RefCell::new(vec![]));
        let l = log.clone();
        t.set_sink(move |on| l.borrow_mut().push(on));
        for on in [true, true, false, false, true] {
            t.show(on);
        }
        assert_eq!(*log.borrow(), [true, false, true]);
    }

    /// At launch a switched-off icon hides as soon as it is built, before the shortcuts attach (no flash); the sync once
    /// they have shows it again when Open Nōtrino is broken. Switched on, or after a fallback, it stays.
    #[test]
    fn a_switched_off_icon_hides_before_the_shortcuts_attach() {
        let log = Rc::new(RefCell::new(vec![]));
        let logged = || {
            let (t, l) = (TraySwitch::new(), log.clone());
            t.set_sink(move |on| l.borrow_mut().push(on));
            t
        };
        let s = |icon| notrino_core::Settings { menu_bar_icon: icon, ..Default::default() };
        let tray = logged();
        tray.sync_unattached(&s(false), false);
        assert_eq!(*log.borrow(), [false], "hidden at once");
        let (reg, _) = crate::hotkey::ctl::fakes::FakeRegistrar::refusing(Rc::new(RefCell::new(vec!["CmdOrCtrl+Shift+Space".into()])));
        let h = HotkeyCtl::new();
        h.attach(Box::new(reg), &s(false));
        tray.sync(&s(false), &h, false);
        assert_eq!(*log.borrow(), [false, true], "Open Nōtrino is broken: it comes back");
        log.borrow_mut().clear();
        logged().sync_unattached(&s(true), false);
        logged().sync_unattached(&s(false), true);
        assert_eq!(*log.borrow(), [true, true]);
    }

    #[test]
    fn a_degraded_toast_shows_a_switched_off_icon_until_it_ends() {
        let (tray, log) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
        let l = log.clone();
        tray.set_sink(move |on| l.borrow_mut().push(on));
        let off = notrino_core::Settings { menu_bar_icon: false, ..Default::default() };
        tray.sync(&off, &HotkeyCtl::new(), false);
        assert_eq!(*log.borrow(), [false]);
        tray.hold(true);
        assert_eq!(*log.borrow(), [false, true]);
        tray.sync(&off, &HotkeyCtl::new(), false);
        assert_eq!(*log.borrow(), [false, true], "a sync while held keeps it shown");
        tray.hold(false);
        assert_eq!(*log.borrow(), [false, true, false]);
    }

    /// The hold ends when the latest toast ends, whatever its kind: a success over a degraded toast releases it.
    #[test]
    fn a_success_after_a_degraded_toast_releases_the_icon() {
        use crate::error::Notice;
        use i_slint_backend_testing::mock_elapsed_time;
        i_slint_backend_testing::init_no_event_loop();
        let (tray, log) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
        let l = log.clone();
        tray.set_sink(move |on| l.borrow_mut().push(on));
        tray.sync_unattached(&notrino_core::Settings { menu_bar_icon: false, ..Default::default() }, false);
        let t = tray.clone();
        let toaster = crate::toast::Toaster::new(None, Rc::new(move |on| t.hold(on)), None, crate::slint_loop::ui());
        toaster.show(&Notice::Degraded("Couldn't append · saved as a new note".into()));
        assert_eq!(*log.borrow(), [false, true], "the icon shows for it");
        mock_elapsed_time(Duration::from_millis(1000));
        toaster.show(&Notice::Success("Saved".into()));
        mock_elapsed_time(Duration::from_millis(1000));
        assert_eq!(*log.borrow(), [false, true], "the success toast still shows");
        mock_elapsed_time(Duration::from_millis(300));
        assert_eq!(*log.borrow(), [false, true, false], "it ended, and the hold with it");
        mock_elapsed_time(Duration::from_secs(5));
        assert_eq!(*log.borrow(), [false, true, false], "the replaced toast's end changes nothing");
        // Alone, a degraded toast holds the icon for its 4 s.
        toaster.show(&Notice::Degraded("Screenshot failed · the note saves without it".into()));
        mock_elapsed_time(Duration::from_millis(3800));
        assert_eq!(*log.borrow(), [false, true, false, true]);
        mock_elapsed_time(Duration::from_millis(300));
        assert_eq!(*log.borrow(), [false, true, false, true, false]);
    }

    /// Relaunch spawns the new Nōtrino only after this one has flushed and let go of its shortcuts and icon. A spawn that
    /// works ends there (the quit follows); one that fails takes them back, so this Nōtrino goes on as before.
    #[test]
    fn relaunch_spawns_after_the_flush_and_undoes_on_failure() {
        let s = notrino_core::Settings { hotkey: "CmdOrCtrl+Shift+Space".into(), hotkey_screenshot: "Alt+KeyS".into(), menu_bar_icon: true, ..Default::default() };
        // Attached shortcuts and a shown icon, each logging what the OS hears.
        let rig = || {
            let (reg, keys) = crate::hotkey::ctl::fakes::FakeRegistrar::new(&[]);
            let h = HotkeyCtl::new();
            h.attach(Box::new(reg), &s);
            let (tray, shown) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
            let l = shown.clone();
            tray.set_sink(move |on| l.borrow_mut().push(on));
            tray.sync(&s, &h, false);
            keys.borrow_mut().clear();
            shown.borrow_mut().clear();
            (h, tray, keys, shown)
        };
        let order = RefCell::new(vec![]);
        let started = AtomicBool::new(false);
        let go = |h: &HotkeyCtl, tray: &TraySwitch, spawned: std::io::Result<()>| {
            started.store(false, Ordering::SeqCst);
            relaunch_now(
                &started,
                || {
                    order.borrow_mut().push("prep");
                    let_go(h, tray);
                },
                || {
                    order.borrow_mut().push("spawn");
                    spawned
                },
                || {
                    order.borrow_mut().push("undo");
                    take_back(h, tray, &s, false);
                },
            )
        };

        let (h, tray, keys, shown) = rig();
        assert_eq!(go(&h, &tray, Ok(())), Some(true));
        assert!(started.load(Ordering::SeqCst), "the quit follows");
        assert_eq!(order.take(), ["prep", "spawn"]);
        assert_eq!(*keys.borrow(), ["-CmdOrCtrl+Shift+Space", "-Alt+KeyS"], "prep let the shortcuts go");
        assert_eq!(*shown.borrow(), [false], "and the icon");

        let (h, tray, keys, shown) = rig();
        assert_eq!(go(&h, &tray, Err(std::io::Error::other("no such file"))), Some(false));
        assert!(!started.load(Ordering::SeqCst), "a later press tries again");
        assert_eq!(order.take(), ["prep", "spawn", "undo"]);
        assert_eq!(*keys.borrow(), ["-CmdOrCtrl+Shift+Space", "-Alt+KeyS", "+CmdOrCtrl+Shift+Space", "+Alt+KeyS"], "the shortcuts come back");
        assert_eq!(*shown.borrow(), [false, true], "and the icon");
    }

    /// A second Relaunch press before the quit runs does nothing: the new Nōtrino was started already, and this one has
    /// let go of its shortcuts and icon.
    #[test]
    fn a_second_relaunch_press_before_the_quit_does_nothing() {
        let (started, order) = (AtomicBool::new(false), RefCell::new(vec![]));
        let press = || {
            relaunch_now(
                &started,
                || order.borrow_mut().push("prep"),
                || {
                    order.borrow_mut().push("spawn");
                    Ok(())
                },
                || order.borrow_mut().push("undo"),
            )
        };
        assert_eq!(press(), Some(true));
        assert_eq!(press(), None);
        assert_eq!(order.take(), ["prep", "spawn"], "started once");
    }

    /// Open Nōtrino's chord taken by another app while a shortcut was being recorded: with the switch off, the icon comes
    /// back as the recording ends.
    #[test]
    fn a_chord_lost_while_recording_brings_the_icon_back() {
        let d = tempfile::tempdir().unwrap();
        let s = notrino_core::Settings { root: d.path().to_path_buf(), menu_bar_icon: false, ..Default::default() };
        let st = Arc::new(AppState::open(s.clone()).unwrap());
        let refuse = Rc::new(RefCell::new(Vec::new()));
        let (reg, _) = crate::hotkey::ctl::fakes::FakeRegistrar::refusing(refuse.clone());
        let h = HotkeyCtl::new();
        h.attach(Box::new(reg), &s);
        let (tray, log) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
        let l = log.clone();
        tray.set_sink(move |on| l.borrow_mut().push(on));
        tray.sync(&s, &h, false);
        let hook = recording_hook(h.clone(), tray, st);
        hook(true);
        refuse.borrow_mut().push("CmdOrCtrl+Shift+Space".into());
        hook(false);
        assert_eq!(*log.borrow(), [false, true]);
    }

    #[test]
    fn card_has_a_hairline_outline() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        assert_eq!(ui.get_card_border_w(), 1.0);
        assert_eq!(ui.get_card_border_color(), slint::Color::from_argb_u8(0x1f, 0xff, 0xff, 0xff));
    }

    #[test]
    fn drag_starts_from_ring_and_bar_gaps_only() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::PointerEventButton::{Left, Right};
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        let drags = Rc::new(Cell::new(0));
        let d = drags.clone();
        ui.on_drag_start(move || d.set(d.get() + 1));
        ui.show().unwrap();
        let w = ui.window();
        let drags_at = |x: f32, y: f32, button| {
            let before = drags.get();
            press(w, x, y, button);
            drags.get() > before
        };
        let (card_top, card_h) = (640.0 - ui.get_card_h(), ui.get_card_h());
        let mid = card_top + card_h / 2.0;
        // The ring: 12 px inside each card edge.
        for (x, y) in [(12.0, mid), (628.0, mid), (300.0, card_top + 12.0), (300.0, 628.0)] {
            assert!(drags_at(x, y, Left), "ring ({x}, {y}) card {card_top} + {card_h}");
        }
        assert!(!drags_at(12.0, mid, Right), "only the primary button");
        assert!(!drags_at(300.0, card_top + 40.0, Left), "the editor");
        assert!(!drags_at(30.0, 612.0, Left), "the search button");
        // The footer from the right: ✓, the gap, then the button left of it.
        let runs = (440..626).rev().map(|x| drags_at(x as f32, 612.0, Left)).fold(Vec::<bool>::new(), |mut v, d| {
            if v.last() != Some(&d) {
                v.push(d);
            }
            v
        });
        assert_eq!(runs[..3], [false, true, false], "✓ | gap | × along the footer");
        // The search bar: the gap between its icon and the input drags; the input and × do not.
        ui.set_view(2);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
        let exit = ElementHandle::find_by_accessible_label(&ui, "Exit search").next().expect("the search bar's ×");
        let (ep, es) = (exit.absolute_position(), exit.size());
        let bar_y = ep.y + es.height / 2.0;
        assert!(drags_at(39.0, bar_y, Left), "the search bar gap");
        assert!(!drags_at(300.0, bar_y, Left), "the search input");
        assert!(!drags_at(ep.x + es.width / 2.0, bar_y, Left), "the search bar's ×");
        // The mode bar: its title area drags, "← Back" does not.
        ui.set_view(3);
        ui.set_note_title("A note".into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
        let bar_y = 640.0 - ui.get_card_h() + 15.0;
        assert!(drags_at(450.0, bar_y, Left), "the mode bar's title area");
        assert!(!drags_at(30.0, bar_y, Left), "← Back");
    }

    /// The first press after a show: the editor has focus (as `focus_ui` leaves it), and compose's shortcut scope
    /// lies over the ring strips. It must neither take that press (for focus) nor the editor's focus.
    #[test]
    fn first_ring_press_after_show_drags_and_keeps_the_editor_focused() {
        use slint::platform::PointerEventButton::Left;
        let (_d, ui, _ctl) = wired();
        let (starts, ends) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (s, e) = (starts.clone(), ends.clone());
        ui.on_drag_start(move || s.set(s.get() + 1));
        ui.on_drag_end(move || e.set(e.get() + 1));
        press(ui.window(), 12.0, 640.0 - ui.get_card_h() / 2.0, Left);
        assert_eq!((starts.get(), ends.get()), (1, 1), "the first press starts the drag");
        typed(ui.window(), "hi");
        assert_eq!(ui.get_text(), "hi", "the editor kept the keyboard");
    }

    #[test]
    fn compact_card_is_compact_h() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        assert_eq!(ui.get_base_h(), placement::COMPACT_H as f32, "R7: the Slint card and placement agree");
    }

    #[test]
    fn esc_and_cmd_q_reach_the_panel() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        let (esc, quit) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (e, q) = (esc.clone(), quit.clone());
        ui.on_escape(move || e.set(e.get() + 1));
        ui.on_quit(move || q.set(q.get() + 1));
        ui.show().unwrap();
        ui.invoke_focus_panel();
        let w = ui.window();
        w.dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
        assert_eq!(esc.get(), 1);
        w.dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Control.into() });
        w.dispatch_event(WindowEvent::KeyPressed { text: "q".into() });
        assert_eq!(quit.get(), 1);
    }

    pub(crate) fn chord(w: &slint::Window, mods: &[slint::platform::Key], key: impl Into<slint::SharedString>) {
        let key: slint::SharedString = key.into();
        for m in mods {
            w.dispatch_event(WindowEvent::KeyPressed { text: (*m).into() });
        }
        w.dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        w.dispatch_event(WindowEvent::KeyReleased { text: key });
        for m in mods.iter().rev() {
            w.dispatch_event(WindowEvent::KeyReleased { text: (*m).into() });
        }
    }

    pub(crate) fn typed(w: &slint::Window, s: &str) {
        for ch in s.chars() {
            w.dispatch_event(WindowEvent::KeyPressed { text: ch.to_string().into() });
            w.dispatch_event(WindowEvent::KeyReleased { text: ch.to_string().into() });
        }
    }

    #[test]
    fn esc_bubbles_from_the_focused_editor_and_show_focuses_it() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        let esc = Rc::new(Cell::new(0));
        let e = esc.clone();
        ui.on_escape(move || e.set(e.get() + 1));
        ui.show().unwrap();
        ui.invoke_focus_panel();
        typed(ui.window(), "hi");
        assert_eq!(ui.get_text(), "hi", "typing reached the editor");
        chord(ui.window(), &[], slint::platform::Key::Escape);
        assert_eq!(esc.get(), 1);
    }

    /// A re-show (the hotkey after ⌘-Tab) with search open puts the caret back in the search input, not the editor.
    #[test]
    fn show_focuses_the_search_input_while_search_is_open() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        let q = Rc::new(RefCell::new(String::new()));
        let q2 = q.clone();
        ui.on_search_edited(move |s| *q2.borrow_mut() = s.to_string());
        ui.show().unwrap();
        ui.set_view(2);
        ui.invoke_focus_panel();
        typed(ui.window(), "ab");
        assert_eq!(*q.borrow(), "ab", "typing reached the search input");
        assert_eq!(ui.get_text(), "", "and not the editor");
    }

    #[test]
    fn compose_shortcuts_fire_their_callbacks() {
        use slint::platform::Key;
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        let log = Rc::new(RefCell::new(Vec::<String>::new()));
        let l = log.clone();
        ui.on_save(move || l.borrow_mut().push("save".into()));
        let l = log.clone();
        ui.on_restore(move || l.borrow_mut().push("restore".into()));
        let l = log.clone();
        ui.on_toggle_shot(move || l.borrow_mut().push("shot".into()));
        let l = log.clone();
        ui.on_wrap(move |m, _| l.borrow_mut().push(format!("wrap{m}")));
        ui.show().unwrap();
        ui.invoke_focus_panel();
        let w = ui.window();
        // Blank editor: Cmd-Z restores.
        chord(w, &[Key::Control], "z");
        // Non-blank editor: Cmd-Z is the editor's own undo, and Cmd-Return saves without inserting a newline.
        typed(w, "abc");
        chord(w, &[Key::Control], "z");
        chord(w, &[Key::Control], Key::Return);
        chord(w, &[Key::Control, Key::Shift], "s");
        chord(w, &[Key::Control], "b");
        chord(w, &[Key::Control], "i");
        assert_eq!(*log.borrow(), ["restore", "save", "shot", "wrap**", "wrap*"]);
        assert!(!ui.get_text().contains('\n'));
    }

    #[test]
    fn card_grows_from_compact_minimum_to_cap_then_scrolls() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        ui.show().unwrap();
        assert_eq!(ui.get_card_h(), placement::COMPACT_H as f32);
        ui.set_text("line\n".repeat(40).into());
        assert_eq!(ui.get_card_h(), 393.0, "40 padding + 320 editor cap + 33 footer");
        ui.set_shot_on(true);
        assert_eq!(ui.get_card_h(), 463.0);
    }

    /// Each attached picture is a 24 px row below the screenshot chip, read as "Picture <name>", whose × removes it by
    /// index. An append shows them; an edit doesn't. The footer's button asks for the picker.
    #[test]
    fn picture_chips_take_their_rows_and_remove_by_index() {
        use i_slint_backend_testing::ElementHandle;
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        ui.show().unwrap();
        let chips = |labels: &[&str]| slint::ModelRc::new(slint::VecModel::from(labels.iter().map(|l| PictureChip { label: (*l).into() }).collect::<Vec<_>>()));
        let label = |ui: &PanelWindow, l: &str| ElementHandle::find_by_accessible_label(ui, l).next();
        let bare = ui.get_base_want();
        ui.set_pictures(chips(&["a.heic", "Pasted picture"]));
        assert_eq!(ui.get_base_want(), bare + 48.0);
        assert!(label(&ui, "Picture a.heic").is_some() && label(&ui, "Picture Pasted picture").is_some());
        let removed = Rc::new(Cell::new(-1));
        let r = removed.clone();
        ui.on_remove_picture(move |i| r.set(i));
        label(&ui, "Remove picture Pasted picture").expect("its ×").invoke_accessible_default_action();
        assert_eq!(removed.get(), 1);
        let asked = Rc::new(Cell::new(false));
        let a = asked.clone();
        ui.on_attach_picture(move || a.set(true));
        label(&ui, "Attach picture").expect("the footer button").invoke_accessible_default_action();
        assert!(asked.get());
        ui.set_view(3);
        ui.set_note_mode(1);
        let append = ui.get_base_want();
        assert!(label(&ui, "Picture a.heic").is_some(), "an append takes them");
        ui.set_note_mode(0);
        assert_eq!(ui.get_base_want(), append - 48.0, "an edit never does");
        assert!(label(&ui, "Picture a.heic").is_none());
    }

    /// The footer's buttons have names a screen reader (and the smoke run) finds them by; Save's is its label: "Save
    /// edit" in an edit.
    #[test]
    fn the_footer_buttons_have_names() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        ui.show().unwrap();
        let button = |ui: &PanelWindow, l: &str| ElementHandle::find_by_accessible_label(ui, l).any(|e| e.accessible_role() == Some(AccessibleRole::Button));
        for l in ["Search", "Recent notes", "Attach screenshot", "Text size", "Close", "Save"] {
            assert!(button(&ui, l), "{l}");
        }
        ui.set_save_label("Save edit".into());
        assert!(button(&ui, "Save edit"));
    }

    #[test]
    fn thumb_fits_the_chip_box() {
        assert_eq!(fit_thumb(320, 200), (102.0, 64.0));
        assert_eq!(fit_thumb(2, 2), (2.0, 2.0));
        assert_eq!(fit_thumb(400, 50), (160.0, 20.0));
    }

    // ---- editing through the real `Ctl` wiring ----

    /// Flags "Ths" and suggests "This".
    struct FakeSpell;
    thread_local!(static ASKED: Cell<usize> = const { Cell::new(0) });
    impl crate::spell::SpellChecker for FakeSpell {
        fn misspelled(&self, text: &str) -> Vec<std::ops::Range<usize>> {
            ASKED.with(|n| n.set(n.get() + 1));
            text.match_indices("Ths").map(|(i, w)| i..i + w.len()).collect()
        }
        fn guesses(&self, _: &str, _: std::ops::Range<usize>) -> Vec<String> {
            vec!["This".into(), "Thus".into()]
        }
        fn learn(&self, _: &str) {}
        fn ignore(&self, _: &str) {}
    }

    /// A panel in a fixed 640 x 640 window, as before the card-sized window: unattached (no host sizes it), these
    /// tests keep that geometry.
    pub(crate) fn panel() -> PanelWindow {
        let ui = PanelWindow::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(640.0, 640.0));
        ui
    }

    pub(crate) fn wired() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        wired_with(|_| {})
    }

    /// `wired()`, with `prep` run on the app state before the panel's `Ctl` takes it. A test may wire twice (the testing
    /// backend is set up once per thread): both wirings' toasts land in the one `CAPTURED`, which the later one clears.
    pub(crate) fn wired_with(prep: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        backend();
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        prep(&mut st);
        let ui = panel();
        let ctl = Ctl::new(Arc::new(st), &ui, Box::new(FakeSpell), &MotionConfig::default());
        ctl.connect(&ui);
        let me = Rc::downgrade(&ctl);
        let hop = crate::io_worker::TestHop::new(move |d: panel_trash::TrashDelivery| {
            if let Some(c) = me.upgrade() {
                d(&c);
            }
        });
        let h = hop.clone();
        ctl.set_trash_hop(move |d| h.push(d));
        ctl.nav.set_hop(ctl.nav_hop()); // the router's reads land through it too
        ctl.st.draft_writer.set_report(ctl.draft_report()); // and the draft writer's reports, once a test starts it
        PANEL_HOP.with(|p| *p.borrow_mut() = Some(hop));
        CAPTURED.with(|c| c.borrow_mut().clear());
        ctl.set_toast_sink(|n| CAPTURED.with(|c| c.borrow_mut().push(n.text().to_string())));
        ui.show().unwrap();
        ui.invoke_focus_panel();
        (d, ui, ctl)
    }

    thread_local! {
        /// The panel's hop (`wired_with`): a landing made here (a write landing in place on the inline worker) runs at
        /// once; one from another thread waits for `land`.
        static PANEL_HOP: RefCell<Option<Arc<crate::io_worker::TestHop<panel_trash::TrashDelivery>>>> = const { RefCell::new(None) };
        /// The texts the menu-bar icon would have shown, in order (one test, one thread).
        static CAPTURED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        /// `backend` set up the testing backend on this thread (one test, one thread).
        static BACKEND_UP: Cell<bool> = const { Cell::new(false) };
    }

    /// Sets up the testing backend on this thread, once: a test may make several windows (the panel, the browse
    /// window).
    pub(crate) fn backend() {
        if !BACKEND_UP.replace(true) {
            i_slint_backend_testing::init_no_event_loop();
        }
    }

    /// Lands what the panel sent, as the event loop would: waits until the I/O worker ran it (`IoWorker::settle`), runs
    /// the landings the panel's hop queued meanwhile, here, then the stalled lines due (`service::poll_stalled`), then
    /// the compose saves that came back (`Ctl::land_came_back`).
    pub(crate) fn land(ctl: &Ctl) {
        ctl.st.io.settle();
        if let Some(hop) = PANEL_HOP.with(|p| p.borrow().clone()) {
            hop.run_queued();
        }
        service::poll_stalled();
        ctl.land_came_back();
    }

    pub(crate) fn captured() -> Vec<String> {
        CAPTURED.with(|c| c.borrow().clone())
    }

    #[test]
    fn compose_save_toasts_saved_after_hide() {
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "hello");
        ui.invoke_save();
        land(&ctl);
        assert_eq!(captured(), ["Saved"], "an info toast goes to the tray");
    }

    /// Only a cut footer line opens in full. With no line a click opens nothing; a line that fits takes no click (its
    /// press drags the panel, as the gap's does); one cut by the footer's width opens the bubble, the line whole.
    #[test]
    fn only_a_cut_footer_line_opens_in_full() {
        use slint::platform::PointerEventButton::Left;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let drags = Rc::new(Cell::new(0));
        let d = drags.clone();
        ui.on_drag_start(move || d.set(d.get() + 1));
        ui.on_drag_end(|| {});
        // The footer's line: of the elements that read it, the lowest (the bubble's, hidden or not, is above it).
        let press_line = |ui: &PanelWindow| {
            let el = i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, &ui.get_toast())
                .max_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y))
                .expect("the line");
            let (at, size) = (el.absolute_position(), el.size());
            press(ui.window(), at.x + size.width / 2.0, at.y + size.height / 2.0, Left);
        };
        ui.invoke_toast_clicked();
        assert!(!ui.get_line_open(), "no line, nothing to open");
        ctl.notify(Notice::Success("Saved".into()));
        press_line(&ui);
        assert!(!ui.get_line_open(), "a line that fits");
        assert_eq!(drags.get(), 1, "its press drags the panel");
        let long = "Notes folder isn't responding · text kept here";
        ctl.notify(Notice::Blocked(long.into()));
        press_line(&ui);
        assert!(ui.get_line_open(), "a line cut by the footer's width");
        assert_eq!((drags.get(), ui.get_toast_full().as_str()), (1, long), "the same line, whole");
    }

    /// How many note files are under `root`, outside the hidden folder.
    fn note_files(root: &Path) -> usize {
        walk_md(root).len()
    }

    /// `wired_with`, with saves that give up on the notes folder after 20 ms: only held ones, which never answer sooner.
    /// Draft writes keep their timeout: the ones these tests make while a save is late are refused at once, and the
    /// others must not race 20 ms.
    fn wired_with_short_timeouts() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        wired_with(|st| st.timeouts.save = Duration::from_millis(20))
    }

    fn now() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::Local::now().fixed_offset()
    }

    /// The notes folder stops answering (held here) during a save: nothing waits for it. The panel lets go at once,
    /// with no line (the save isn't past its limit), the worker isn't stalled, and the save lands later.
    #[test]
    fn a_save_that_stalls_lets_the_panel_go_and_lands_later() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        assert_eq!((ctl.compose.borrow().line(), ctl.st.io.stalled()), (None, false));
        assert!(captured().is_empty() && note_files(d.path()) == 0, "nothing saved yet");
        drop(hold);
        land(&ctl);
        assert_eq!(note_files(d.path()), 1, "it lands later");
    }

    /// Review scenario 2, with the panel staying (the drafts folder refused the text at ⌘↩): the save lands while the
    /// user typed more. One note, one "Saved", and the newer text stays. Landing with the text as it was, the editor is
    /// cleared as a save would.
    #[test]
    fn a_late_save_clears_the_editor_only_if_the_text_is_unchanged() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        ctl.st.refuse_drafts();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        assert!(queued().is_empty(), "the panel stays");
        typed(ui.window(), "b");
        drop(hold);
        land(&ctl);
        assert_eq!(ui.get_text(), "ab");
        assert_eq!(ui.get_toast(), "Saved");
        assert_eq!(note_files(d.path()), 1);
        let hold = ctl.st.io.hold();
        ctl.save();
        drop(hold);
        land(&ctl);
        ctl.st.allow_drafts();
        assert_eq!((ui.get_text().as_str(), ctl.compose.borrow().text.as_str()), ("", ""));
        assert_eq!(note_files(d.path()), 2);
    }

    /// Ruling (fix round 1): a save clears only a current draft holding the text it saved. Text typed in the panel
    /// opened again while it ran, autosaved meanwhile, keeps its copy on disk even before the save lands (a Quit then
    /// loses nothing).
    #[test]
    fn a_late_save_leaves_the_current_draft_of_text_typed_meanwhile() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        ctl.fresh_show();
        typed(ui.window(), "b");
        ctl.compose.borrow_mut().flush_autosave(&ctl.st); // drafts never wait on the notes folder
        drop(hold);
        ctl.st.io.settle();
        let cur = std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap();
        assert!(cur.contains('b'), "{cur:?}");
    }

    // ---- ⌘↩ never waits (phase 2, spec §4): the panel lets go at once, its text a kept draft until the save lands.

    /// Lands the first panel save that came back, as the event loop would, leaving the others.
    fn land_first(ctl: &Ctl) {
        match ctl.came_back.lock().unwrap().remove(0) {
            CameBack::Compose(seq, text, pictures, r) => ctl.late_saved(seq, text, pictures, r),
            CameBack::Note(seq, r) => ctl.note_late_saved(seq, r),
        }
    }

    /// The dismissed drafts, newest first.
    fn drafts(ctl: &Ctl) -> Vec<service::DraftDto> {
        service::list_drafts_logic(&ctl.st).unwrap()
    }

    /// The bodies of the notes under `root`, outside the hidden folder, each with its `created` front matter line.
    fn notes_created(root: &Path) -> Vec<(String, String)> {
        let read = |p: PathBuf| {
            let f = std::fs::read_to_string(p).unwrap();
            let created = f.lines().find(|l| l.starts_with("created:")).unwrap_or_default().to_string();
            (f.rsplit("---\n").next().unwrap_or_default().trim().to_string(), created)
        };
        walk_md(root).into_iter().map(read).collect()
    }

    /// ⌘↩ on a notes folder that doesn't answer (held here): the panel hides at once, its text a kept draft and nothing
    /// said yet. Once the save lands, "Saved" goes to the icon and the draft goes: the note has it.
    #[test]
    fn cmd_return_hides_at_once_and_saved_follows() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        assert_eq!(ctl.compose.borrow().text, "", "the hide took the text");
        assert!(captured().is_empty(), "nothing said yet");
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a", "a kept draft holds it: {kept:?}");
        assert_eq!(note_files(d.path()), 0);
        drop(hold);
        land(&ctl);
        assert_eq!(captured(), ["Saved"]);
        assert_eq!(note_files(d.path()), 1);
        assert!(drafts(&ctl).is_empty(), "the note has it");
        ctl.fresh_show();
        assert_eq!(ui.get_text(), "", "the next show is blank");
    }

    /// Two saves sent while the notes folder doesn't answer land in the order sent: the note of "a" is the older.
    #[test]
    fn saves_land_in_send_order() {
        let (d, ui, ctl) = wired();
        let t = chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00+01:00").unwrap();
        let hold = ctl.st.io.hold();
        for (i, text) in ["a", "b"].into_iter().enumerate() {
            ctl.set_now(t + chrono::Duration::minutes(i as i64));
            ctl.fresh_show();
            typed(ui.window(), text);
            ctl.save();
            hide_after_save(&ctl);
        }
        drop(hold);
        land(&ctl);
        assert_eq!(captured(), ["Saved", "Saved"]);
        let mut notes = notes_created(d.path());
        notes.sort_by(|x, y| x.1.cmp(&y.1));
        assert_eq!(notes.iter().map(|n| n.0.as_str()).collect::<Vec<_>>(), ["a", "b"], "{notes:?}");
    }

    /// Review Focus 1: two saves in flight, each with its kept draft. Each landing takes back only its own.
    #[test]
    fn two_saves_in_flight_each_take_back_their_own_draft() {
        let (d, ui, ctl) = wired();
        let hold = ctl.st.io.hold();
        for text in ["a", "b"] {
            ctl.fresh_show();
            typed(ui.window(), text);
            ctl.save();
            hide_after_save(&ctl);
        }
        assert_eq!(drafts(&ctl).len(), 2);
        drop(hold);
        ctl.st.io.settle();
        land_first(&ctl);
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].text.trim() == "b", "the first took back its own: {kept:?}");
        assert_eq!(captured(), ["Saved"]);
        land(&ctl);
        assert!(drafts(&ctl).is_empty());
        assert_eq!((captured(), note_files(d.path())), (vec!["Saved".to_string(), "Saved".to_string()], 2));
    }

    /// The notes folder goes away (renamed, held until then) after the hide: the draft stays, and the icon says so with
    /// the way back.
    // Unix only: it moves the notes folder with the rig's index open in it, which Windows refuses (a file is open).
    #[cfg(unix)]
    #[test]
    fn a_failed_save_after_the_hide_leaves_the_draft_and_the_restore_toast() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        let away = d.path().with_extension("away");
        std::fs::rename(d.path(), &away).unwrap();
        drop(hold);
        land(&ctl);
        std::fs::rename(&away, d.path()).unwrap();
        assert_eq!(captured(), ["Notes folder isn't available · text kept · ⌥⌘Z to restore"]);
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a", "{kept:?}");
        assert_eq!(note_files(d.path()), 0);
    }

    /// The panel opened again while the save is out, and its kept draft restored (⌥⌘Z): once the save lands, the editor
    /// still holds the text (saving it again makes the note twice; nothing is lost).
    #[test]
    fn a_draft_restored_meanwhile_is_not_deleted_when_its_save_lands() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        ctl.fresh_show();
        assert!(ctl.restore_draft(None));
        assert_eq!(ui.get_text(), "a");
        drop(hold);
        land(&ctl);
        assert_eq!((ui.get_text().as_str(), ctl.compose.borrow().text.as_str()), ("a", "a"));
        assert_eq!(note_files(d.path()), 1);
    }

    /// Review Focus 4: ⌘↩ while an earlier write is out past its limit (100 ms here; no poll ran, so no line was up
    /// before). The save is refused at once: the panel stays with its text and today's line, and nothing is sent.
    #[test]
    fn a_refused_save_keeps_the_panel_and_its_text() {
        let (d, ui, ctl) = wired_with(|st| st.timeouts.save = Duration::from_millis(100));
        ctl.fresh_show();
        let hold = ctl.st.io.hold();
        let earlier = service::send_save(&ctl.st, || Ok::<(), AppError>(())).ok();
        std::thread::sleep(Duration::from_millis(150));
        typed(ui.window(), "a");
        let sent = ctl.st.io.queued();
        ctl.save();
        assert!(queued().is_empty(), "the panel stays");
        assert_eq!(ui.get_text(), "a");
        assert_eq!(ui.get_toast(), "Notes folder isn't responding · text kept here");
        assert!(ui.get_toast_error());
        assert_eq!(ctl.st.io.queued(), sent, "nothing was sent");
        drop(hold);
        drop(earlier);
        land(&ctl);
        assert_eq!(note_files(d.path()), 0);
    }

    /// Review Focus 5: the drafts folder refuses the keep at ⌘↩. The save is still sent, but the panel stays with the
    /// text and the draft line until it lands; then the editor clears and "Saved" shows.
    #[test]
    fn a_refused_keep_at_save_keeps_the_panel_open_until_the_save_lands() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        ctl.st.refuse_drafts();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        assert!(queued().is_empty(), "the panel stays");
        assert_eq!(ui.get_text(), "a");
        assert_eq!(ui.get_toast(), "Draft couldn't be saved anywhere · text kept here");
        assert_eq!(ctl.st.io.queued(), 1, "the save went");
        drop(hold);
        land(&ctl);
        ctl.st.allow_drafts();
        assert_eq!(note_files(d.path()), 1);
        assert_eq!((ui.get_text().as_str(), ctl.compose.borrow().text.as_str()), ("", ""));
        assert_eq!(ui.get_toast(), "Saved");
        assert!(captured().is_empty(), "the panel showed it");
    }

    /// A save not landed `timeouts.save` (1 s here) after it was sent, with the panel hidden: the icon says so. The limit
    /// runs from the send, and the save, its release and its hide write drafts (each a full sync) before the check that
    /// it isn't past it yet: that check holds only while less than the limit went by since before the send, which a
    /// second leaves room for even under load, so it never races them.
    #[test]
    fn the_stuck_toast_shows_after_the_limit_with_the_panel_hidden() {
        let limit = Duration::from_secs(1);
        let (_d, ui, ctl) = wired_with(|st| st.timeouts.save = limit);
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        let before = Instant::now();
        ctl.save();
        hide_after_save(&ctl);
        service::poll_stalled();
        if before.elapsed() < limit {
            assert!(captured().is_empty(), "not past its limit yet");
        }
        std::thread::sleep((limit + Duration::from_millis(50)).saturating_sub(before.elapsed()));
        service::poll_stalled();
        assert_eq!(captured(), ["Notes folder isn't responding · text kept · ⌥⌘Z to restore"]);
        drop(hold);
        land(&ctl);
        assert_eq!(captured().last().map(String::as_str), Some("Saved"));
    }

    /// Final review I2 (T6 M9): a save not landed by its limit (100 ms here) with the panel hidden, but no kept draft
    /// holds what it saves (a screenshot alone, which the drafts folder refused at the hide: the hide holds it for the
    /// next show). The icon promises no ⌥⌘Z: the panel's own line waits for the next show, which brings it back.
    #[test]
    fn the_stuck_line_promises_no_restore_without_a_kept_draft() {
        let (_d, _ui, ctl) = wired_with(|st| {
            st.timeouts.save = Duration::from_millis(100);
            st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted());
        });
        ctl.fresh_show();
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        ctl.render_shot();
        ctl.st.refuse_drafts();
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        std::thread::sleep(Duration::from_millis(150));
        service::poll_stalled();
        assert!(captured().iter().all(|t| !t.contains("⌥⌘Z")), "{:?}", captured());
        assert_eq!(ctl.compose.borrow().line(), Some("Notes folder isn't responding · text kept here"));
        assert!(ctl.compose.borrow().retained.as_ref().is_some_and(|r| r.shot.is_some()), "the next show brings it back");
        drop(hold);
        land(&ctl);
        ctl.st.allow_drafts();
    }

    /// The panel opened again before the limit: past it, today's line shows in the panel, and it goes as the save lands.
    #[test]
    fn the_stuck_line_shows_in_an_open_panel_and_clears_when_the_save_lands() {
        let (_d, ui, ctl) = wired_with(|st| st.timeouts.save = Duration::from_millis(100));
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        ctl.fresh_show();
        std::thread::sleep(Duration::from_millis(150));
        service::poll_stalled();
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("Notes folder isn't responding · text kept here", true));
        assert!(captured().is_empty());
        drop(hold);
        land(&ctl);
        assert!(!ctl.compose.borrow().line_is_error(), "{:?}", ctl.compose.borrow().line());
        assert_eq!(ui.get_toast(), "Saved");
    }

    /// After-save set to List: an append pops back at once, and "Added to …" follows once it lands.
    #[test]
    fn an_append_pops_at_once_and_added_to_follows() {
        let (_d, ui, ctl) = wired();
        ctl.st.settings.set(notrino_core::Settings { after_save_earlier: notrino_core::AfterSave::List, ..ctl.st.settings.get() });
        ctl.fresh_show();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, true);
        typed(ui.window(), "more");
        let hold = ctl.st.io.hold();
        ctl.save();
        assert!(queued().is_empty(), "the panel stays open: the list setting");
        assert_eq!((ctl.nav.top_view(), ctl.nav.levels()), (0, 1), "the note level popped at once");
        drop(hold);
        land(&ctl);
        assert!(ui.get_toast().starts_with("Added to "), "{}", ui.get_toast());
        let f = std::fs::read_to_string(ctl.st.store.root().join(&n.rel_path)).unwrap();
        assert!(f.contains("note one") && f.contains("more"), "{f}");
    }

    /// An edit whose note changed elsewhere so that they can't merge: nothing is written, the edit's draft stays, and
    /// the icon says so.
    #[test]
    fn an_edit_conflict_that_cant_merge_writes_nothing_and_keeps_the_draft() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        typed(ui.window(), "X");
        let path = ctl.st.store.root().join(&n.rel_path);
        let was = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, was.replace("note one", "changed elsewhere")).unwrap();
        let theirs = std::fs::read_to_string(&path).unwrap();
        ctl.save();
        hide_after_save(&ctl);
        land(&ctl);
        assert_eq!(captured(), ["Note changed elsewhere · not saved · ⌥⌘Z to restore"]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs, "nothing written");
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].text.contains("note oneX"), "{kept:?}");
    }

    /// After-save set to List: the save never indexes on the window's thread (the index's writer held here).
    #[test]
    fn after_save_list_never_indexes_on_the_window_thread() {
        let (_d, ui, ctl, n) = stall_wired();
        ctl.st.settings.set(notrino_core::Settings { after_save_earlier: notrino_core::AfterSave::List, ..ctl.st.settings.get() });
        open(&ctl, &n, false);
        typed(ui.window(), "✎");
        let st = &*ctl.st;
        crate::stall::on_window("index_after_save_list", || st.hold_index_write(), || ctl.save());
        assert_ne!(ctl.nav.top_view(), 3);
    }

    /// A finished screenshot is taken as the save goes: the hide that follows clears the pending one, and the note has
    /// it all the same.
    #[test]
    fn a_save_with_a_screenshot_takes_it_before_the_hide() {
        let (d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        assert!(ctl.st.shots.take(Duration::ZERO).is_none(), "taken by the save, none pending");
        drop(hold);
        land(&ctl);
        assert_eq!(captured(), ["Saved"], "not \"no screenshot\"");
        let f = notes_created(d.path());
        assert_eq!(f.len(), 1);
        assert!(f[0].0.contains("screen-"), "{f:?}");
    }

    /// 📷 pressed just before ⌘↩, the capture still being taken (slow here): the save claims it, the hide leaves it
    /// alone, and the note has it once the capture finished.
    #[test]
    fn a_capture_in_flight_at_save_is_claimed_not_dropped() {
        let (d, ui, ctl) = wired_with(|st| st.capturer = Arc::new(crate::capture::fakes::FakeCapture { delay: Duration::from_millis(200), ..crate::capture::fakes::FakeCapture::granted() }));
        ctl.fresh_show();
        let capturing = Rc::new(RefCell::new(Vec::new()));
        let (c, st) = (capturing.clone(), ctl.st.clone());
        ctl.set_shot_runner(move |job| {
            let st = st.clone();
            c.borrow_mut().push(std::thread::spawn(move || drop(job(&st))));
        });
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.toggle_shot();
        std::thread::sleep(Duration::from_millis(50)); // the capture is under way
        ctl.save();
        hide_after_save(&ctl);
        for t in capturing.borrow_mut().drain(..) {
            t.join().unwrap();
        }
        drop(hold);
        land(&ctl);
        assert_eq!(captured(), ["Saved"], "not \"no screenshot\"");
        let f = notes_created(d.path());
        assert!(f.len() == 1 && f[0].0.contains("screen-"), "{f:?}");
    }

    /// A screen capture that takes `first` for its first frame, at once after, each frame of a shade of its own: tells
    /// one screenshot from another.
    struct Shades {
        n: std::sync::atomic::AtomicUsize,
        first: Duration,
    }

    impl crate::platform::ScreenCapture for Shades {
        fn permission(&self) -> crate::platform::Permission {
            crate::platform::Permission::Granted
        }
        fn request_permission(&self) -> crate::platform::Permission {
            crate::platform::Permission::Granted
        }
        fn capture(&self) -> Result<notrino_core::image::Frame, crate::platform::CaptureError> {
            let i = self.n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if i == 0 {
                std::thread::sleep(self.first);
            }
            Ok(notrino_core::image::Frame { width: 2, height: 2, rgba: vec![(10 + 40 * i) as u8; 16].into() })
        }
    }

    /// `wired`, its screenshots `Shades` whose first takes 200 ms, run each on a thread of its own: their landings wait
    /// in the list for `shots_landed` to run them here.
    fn wired_with_shades() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>, ShotsOut) {
        let (d, ui, ctl) = wired_with(|st| st.capturer = Arc::new(Shades { n: Default::default(), first: Duration::from_millis(200) }));
        let out: ShotsOut = Rc::new(RefCell::new(Vec::new()));
        let (o, st) = (out.clone(), ctl.st.clone());
        ctl.set_shot_runner(move |job| {
            let st = st.clone();
            o.borrow_mut().push(std::thread::spawn(move || job(&st)));
        });
        (d, ui, ctl, out)
    }

    /// The screenshots taken off the main thread (`wired_with_shades`), until they land.
    type ShotsOut = Rc<RefCell<Vec<std::thread::JoinHandle<attach::Landed<Ctl>>>>>;

    /// Waits for the screenshots out and lands them here, as the event loop does.
    fn shots_landed(ctl: &Ctl, out: &ShotsOut) {
        let landed: Vec<_> = out.borrow_mut().drain(..).map(|t| t.join().unwrap()).collect();
        for l in landed {
            l(ctl);
        }
    }

    /// The screenshots the notes under `root` hold, by the note's text.
    fn screenshots_by_note(root: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for p in walk_md(root) {
            let f = std::fs::read_to_string(&p).unwrap();
            let body = f.rsplit("---\n").next().unwrap_or_default();
            let Some(at) = body.find("](") else { continue };
            let link = &body[at + 2..body[at..].find(')').map_or(body.len(), |e| at + e)];
            let png = std::fs::read(p.parent().unwrap().join(link)).unwrap();
            out.push((body.lines().next().unwrap_or_default().to_string(), png));
        }
        out.sort();
        out
    }

    /// I1: a claimed capture whose save fails after the hide comes back with the text: the kept draft has it, nothing is
    /// left pending for the next show, and ⌥⌘Z brings back both.
    // Unix only: it moves the notes folder with the rig's index open in it, which Windows refuses (a file is open).
    #[cfg(unix)]
    #[test]
    fn a_claimed_capture_whose_save_fails_after_the_hide_comes_back_with_its_draft() {
        let (d, ui, ctl, shots) = wired_with_shades();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.toggle_shot();
        std::thread::sleep(Duration::from_millis(50)); // under way
        ctl.save();
        hide_after_save(&ctl);
        shots_landed(&ctl, &shots);
        let away = d.path().with_extension("away");
        std::fs::rename(d.path(), &away).unwrap();
        drop(hold);
        land(&ctl);
        std::fs::rename(&away, d.path()).unwrap();
        assert_eq!(captured(), ["Notes folder isn't available · text kept · ⌥⌘Z to restore"]);
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "{kept:?}");
        assert!(ctl.st.shots.take(Duration::ZERO).is_none(), "nothing pending for the next show");
        ctl.fresh_show();
        assert!(ctl.restore_draft(None));
        assert_eq!(ui.get_text(), "a");
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on(), "with its screenshot");
    }

    /// I2: an append that claimed a capture lands after the panel was opened again and a screenshot taken there: that
    /// screenshot stays the new show's, and its save has it.
    #[test]
    fn a_claimed_appends_landing_leaves_the_next_shows_screenshot_alone() {
        let (d, ui, ctl, shots) = wired_with_shades();
        ctl.fresh_show();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, true);
        typed(ui.window(), "more");
        let hold = ctl.st.io.hold();
        ctl.toggle_shot();
        std::thread::sleep(Duration::from_millis(50)); // under way
        ctl.save();
        hide_after_save(&ctl);
        shots_landed(&ctl, &shots);
        ctl.fresh_show();
        ctl.toggle_shot();
        shots_landed(&ctl, &shots);
        assert!(ctl.compose.borrow().shot.is_some(), "the new show's chip");
        drop(hold);
        land(&ctl);
        typed(ui.window(), "b");
        ctl.save();
        hide_after_save(&ctl);
        land(&ctl);
        assert_eq!(captured().last().map(String::as_str), Some("Saved"), "not \"no screenshot\": {:?}", captured());
        let by_note = screenshots_by_note(d.path());
        assert_eq!(by_note.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["b", "note one"], "{:?}", by_note.iter().map(|x| &x.0).collect::<Vec<_>>());
        assert_ne!(by_note[0].1, by_note[1].1, "each has its own");
    }

    /// I3: a claimed screenshot is its save's, even while that save waits behind a held worker and the panel opens again,
    /// its precapture and 📷 taking screenshots of their own: each note has its own.
    #[test]
    fn a_claimed_screenshot_is_its_saves_while_the_next_show_takes_its_own() {
        let (d, ui, ctl, shots) = wired_with_shades();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.toggle_shot();
        std::thread::sleep(Duration::from_millis(50)); // under way
        ctl.save();
        hide_after_save(&ctl);
        shots_landed(&ctl, &shots);
        ctl.fresh_show();
        assert!(crate::capture::precapture(&ctl.st.shots, &*ctl.st.capturer, true, ctl.st.shots.gen(), now()), "the new show's precapture");
        ctl.toggle_shot();
        shots_landed(&ctl, &shots);
        assert!(ctl.compose.borrow().shot.is_some(), "the new show's chip");
        typed(ui.window(), "b");
        ctl.save();
        hide_after_save(&ctl);
        drop(hold);
        land(&ctl);
        assert_eq!(captured(), ["Saved", "Saved"], "neither went without");
        let by_note = screenshots_by_note(d.path());
        assert_eq!(by_note.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_ne!(by_note[0].1, by_note[1].1, "each has its own");
    }

    /// I4: a compose save that lands after the panel was opened again, Recent open: once the index has the note, the list
    /// shows it.
    #[test]
    fn a_compose_save_landing_reloads_recent_in_a_panel_opened_again() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        ctl.fresh_show();
        ctl.history.open(false);
        assert!(ctl.history.note_texts().is_empty(), "not saved yet");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        ctl.set_notes_hook(move || {
            let _ = tx.lock().unwrap().send(());
        });
        drop(hold);
        land(&ctl);
        rx.recv_timeout(Duration::from_secs(10)).expect("indexed");
        land(&ctl);
        assert_eq!(ctl.history.note_texts(), ["a"]);
    }

    /// The save runs after the hide that let the show's app context go: the note has the context all the same, the one
    /// the show had as the save went.
    #[test]
    fn a_save_that_runs_after_the_hide_keeps_the_shows_app_context() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        ctl.st.show_ctx.begin(1);
        ctl.st.show_ctx.set(1, notrino_core::note::AppContext { app: "PyCharm".into(), bundle: None, window: None });
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        assert!(ctl.st.show_ctx.current().is_none(), "the hide let it go");
        drop(hold);
        land(&ctl);
        let files = walk_md(d.path());
        assert_eq!(files.len(), 1);
        let file = std::fs::read_to_string(&files[0]).unwrap();
        assert!(file.contains("app_context:") && file.contains("PyCharm"), "{file}");
    }

    /// The note files under `root`, outside the hidden folder.
    fn walk_md(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if e.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "md") {
                    out.push(p);
                }
            }
        }
        out
    }

    /// Quit with a save in flight that lands within the wait (the notes folder answers 50 ms in): the note has it, and
    /// no draft repeats it.
    #[test]
    fn quit_waits_for_a_save_in_flight() {
        let (d, ui, ctl) = wired_with(|st| st.io = crate::io_worker::IoWorker::new());
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(hold);
        });
        flush_before_exit(&ctl);
        answer.join().unwrap();
        assert_eq!(note_files(d.path()), 1);
        assert!(drafts(&ctl).is_empty());
    }

    /// Quit with a save still out past the wait (100 ms here): Quit goes, and the draft holds the text.
    #[test]
    fn quit_past_the_wait_leaves_the_draft() {
        let (d, ui, ctl) = wired_with(|st| {
            st.io = crate::io_worker::IoWorker::new();
            st.timeouts.save = Duration::from_millis(100);
        });
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        flush_before_exit(&ctl);
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].text.trim() == "a", "{kept:?}");
        assert_eq!(note_files(d.path()), 0);
        drop(hold);
    }

    /// A picture file `name` outside the notes folder, as a compose picture.
    fn source_picture(dir: &tempfile::TempDir, name: &str) -> PictureSource {
        std::fs::write(dir.path().join(name), format!("picture bytes of {name}")).unwrap();
        PictureSource::File(dir.path().join(name))
    }

    /// An append carrying the compose pictures is out (on the copy thread), then lands: they leave compose (chips and the
    /// append's Save), so neither another append nor a compose save copies them again.
    #[test]
    fn a_late_append_takes_its_pictures_out_of_compose() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        let src = tempfile::tempdir().unwrap();
        ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "a.heic")]);
        open(&ctl, &n, true);
        typed(ui.window(), "added");
        let lates = Rc::new(RefCell::new(Vec::new()));
        let l = lates.clone();
        ctl.note.set_on_late(move |late| l.borrow_mut().push(late));
        ctl.save_note(Resolve::None);
        let sent = lates.borrow_mut().pop().unwrap();
        land_note(&ctl, sent);
        assert!(ctl.compose.borrow().pictures.is_empty());
        assert_eq!(slint::Model::row_count(&ui.get_pictures()), 0, "the chips went");
        assert_eq!((ui.get_text().as_str(), ui.get_can_save()), ("", false), "nothing to append again");
        let f = std::fs::read_to_string(ctl.st.store.root().join(&n.rel_path)).unwrap();
        assert!(f.matches("a.heic)").count() == 1 && !f.contains("a-2.heic"), "{f}");
    }

    /// A compose save carrying a picture is out, a note is opened over it, then the save lands: the picture leaves
    /// compose all the same, and saves start again.
    #[test]
    fn a_late_save_that_lands_under_a_note_takes_its_pictures_out_of_compose() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        let src = tempfile::tempdir().unwrap();
        let p = source_picture(&src, "a.heic");
        ctl.compose.borrow_mut().add_pictures(vec![p.clone()]);
        typed(ui.window(), "a");
        let go = attach::hold_copy_thread(&ctl.st);
        let (seq, late) = ctl.compose.borrow_mut().save(&ctl.st, now()).expect("sent");
        open(&ctl, &n, true);
        drop(go);
        ctl.late_saved(seq, "a".into(), vec![p], late.wait());
        assert!(ctl.compose.borrow().pictures.is_empty());
        assert!(!ctl.compose.borrow().attaching());
    }

    /// A compose save carrying pictures runs on the copy thread (held here, as a large file's copy would hold it) and
    /// nothing waits for it: the panel hides at once. Opened again meanwhile, its line says they are being attached,
    /// never that the notes folder isn't responding, and no other save starts, an append neither. Once it lands, the
    /// note has the picture, one left out says so, the text typed since stays, and saves start again.
    #[test]
    fn a_save_carrying_pictures_never_waits_for_their_copy() {
        use crate::panel::nav::NavKey;
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        let n = seed_note(&ctl, "note one");
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        let gone = PictureSource::File(src.path().join("gone.png"));
        ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "a.heic"), gone]);
        typed(ui.window(), "a");
        let go = attach::hold_copy_thread(&ctl.st);
        let notes = note_files(d.path());
        ctl.save();
        hide_after_save(&ctl);
        assert!(!ctl.st.io.stalled(), "the notes folder answers");
        ctl.fresh_show();
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), (attach::ATTACHING, false));
        typed(ui.window(), "b");
        ctl.save();
        assert!(queued().is_empty(), "no hide");
        open(&ctl, &n, true);
        typed(ui.window(), "more");
        ctl.save_note(Resolve::None);
        assert_eq!(note_files(d.path()), notes, "no save started");
        assert!(!std::fs::read_to_string(ctl.st.store.root().join(&n.rel_path)).unwrap().contains("more"), "no append either");
        assert_eq!(ui.get_toast(), attach::ATTACHING);
        ctl.nav.on_key(NavKey::Esc, false);
        drop(go);
        land_held(&ctl, &lates);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("Couldn't attach gone.png · it's gone", false));
        assert_eq!(note_files(d.path()), notes + 1);
        assert_eq!(ui.get_text(), "b");
        ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "b.heic")]);
        assert!(ctl.compose.borrow_mut().save(&ctl.st, now()).is_ok(), "saves start again");
    }

    /// An append carrying the compose pictures and the screenshot runs on the copy thread too: the note stays, attaching
    /// them, and no other save starts until it lands. Then the chips and the screenshot go (the note has them, once),
    /// and the line says where they went.
    #[test]
    fn an_append_carrying_pictures_never_waits_for_their_copy() {
        let (_d, ui, ctl) = wired_with(|st| st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted()));
        ctl.fresh_show();
        let n = seed_note(&ctl, "note one");
        let src = tempfile::tempdir().unwrap();
        ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "a.heic")]);
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        ctl.render_shot();
        open(&ctl, &n, true);
        typed(ui.window(), "added");
        let lates = Rc::new(RefCell::new(Vec::new()));
        let l = lates.clone();
        ctl.note.set_on_late(move |late| l.borrow_mut().push(late));
        let go = attach::hold_copy_thread(&ctl.st);
        ctl.save_note(Resolve::None);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), (attach::ATTACHING, false));
        assert_eq!(ctl.nav.top_view(), 3, "the note stays");
        assert!(!ctl.st.io.stalled());
        ctl.save_note(Resolve::None);
        assert_eq!(lates.borrow().len(), 1, "no second append");
        assert!(ctl.compose.borrow_mut().save(&ctl.st, now()).is_err(), "no compose save");
        drop(go);
        let sent = lates.borrow_mut().pop().unwrap();
        land_note(&ctl, sent);
        assert!(ui.get_toast().starts_with("Added to "), "{}", ui.get_toast());
        assert!(ctl.compose.borrow().pictures.is_empty() && chip_labels(&ui).is_empty(), "the append took the pictures");
        assert!(ctl.compose.borrow().shot.is_none() && !ui.get_shot_on(), "and the screenshot");
        let f = std::fs::read_to_string(ctl.st.store.root().join(&n.rel_path)).unwrap();
        assert!(f.matches("a.heic)").count() == 1 && f.contains("screen-1-"), "{f}");
    }

    /// A compose save sent (`Ctl::late_hook`): its number, its result to come, and the text and pictures it saves.
    type HeldLate = (u64, Sent, String, Vec<PictureSource>);

    /// Holds the compose saves `ctl` sends out (`Ctl::late_hook`) until the test lands them (`land_held`).
    fn hold_lates(ctl: &Ctl) -> Rc<RefCell<Vec<HeldLate>>> {
        let held = Rc::new(RefCell::new(Vec::new()));
        let h = held.clone();
        ctl.set_late_hook(move |seq, late, text, pictures| h.borrow_mut().push((seq, late, text, pictures)));
        held
    }

    /// Waits for the compose save `held` holds and lands it, as the event loop does in the app.
    fn land_held(ctl: &Ctl, held: &RefCell<Vec<HeldLate>>) {
        let (seq, late, text, pictures) = held.borrow_mut().pop().expect("a compose save out");
        ctl.late_saved(seq, text, pictures, late.wait());
    }

    /// Waits for the note save `sent` and lands it, as the event loop does in the app.
    fn land_note(ctl: &Ctl, sent: NoteSent) {
        ctl.note_late_saved(sent.seq, sent.late.wait());
    }

    /// Takes the inputs `dispatch` queued for the Shell: no app runs them in these tests.
    fn queued() -> Vec<Input> {
        QUEUE.with(|q| q.borrow_mut().drain(..).collect())
    }

    /// What a hide does once the Shell asked `release` (`AppHost::hide`, without the window).
    fn hide_as_the_app(ctl: &Ctl) {
        ctl.hidden(|| {});
    }

    /// The save just made asked the Shell to hide the panel (`Input::Saved`), and the hide follows as in the app.
    fn hide_after_save(ctl: &Ctl) {
        assert_eq!(queued(), [Input::Saved { keep_open: false }], "the save hides the panel");
        ctl.release();
        hide_as_the_app(ctl);
    }

    /// Waits until the copy thread has run all that was sent to it so far.
    fn copies_done(st: &AppState) {
        let (tx, rx) = std::sync::mpsc::channel();
        st.copies.send(move || {
            let _ = tx.send(());
        });
        rx.recv().unwrap();
    }

    /// `wired`, with screenshots that can be taken.
    fn wired_with_shots() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        wired_with(|st| st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted()))
    }

    /// Attaches a picture from `src` and a screenshot to compose, and types `text`.
    fn compose_with_shot(ctl: &Ctl, ui: &PanelWindow, src: &tempfile::TempDir, text: &str) {
        ctl.compose.borrow_mut().add_pictures(vec![source_picture(src, "a.heic")]);
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        ctl.render_shot();
        typed(ui.window(), text);
    }

    /// Makes the next note's year folder impossible to create: a save fails once it runs.
    fn block_saves(root: &Path) {
        std::fs::write(root.join(now().format("%Y").to_string()), "in the way").unwrap();
    }

    /// ⌘↩ with pictures attached hides the panel at once, as a save that is done does, though their copy runs on (held
    /// here, as a large file's would hold it): the hide takes the text and pictures into a draft kept in case the save
    /// fails, and nothing is said yet. Once it lands, that draft goes (the note has it all), the icon says "Saved" and
    /// that a picture was left out, and the next show is blank.
    #[test]
    fn a_save_carrying_pictures_hides_the_panel_at_once() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        let gone = PictureSource::File(src.path().join("gone.png"));
        ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "a.heic"), gone]);
        typed(ui.window(), "a");
        let go = attach::hold_copy_thread(&ctl.st);
        ctl.save();
        hide_after_save(&ctl);
        assert_eq!((ctl.compose.borrow().text.as_str(), ctl.compose.borrow().pictures.len()), ("", 0), "the hide took them");
        let kept = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(kept.len() == 1 && kept[0].text.trim() == "a", "kept, in case the save fails: {kept:?}");
        assert!(captured().is_empty(), "nothing said yet: the save may still write it all");
        drop(go);
        land_held(&ctl, &lates);
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty(), "the note has it all");
        assert_eq!(captured(), ["Saved", "Couldn't attach gone.png · it's gone"]);
        assert_eq!(note_files(d.path()), 1);
        ctl.fresh_show();
        assert_eq!((ui.get_text().as_str(), chip_labels(&ui).len(), ctl.compose.borrow().line()), ("", 0, None));
        assert!(!ctl.compose.borrow().has_drafts);
    }

    /// A picture and a screenshot, no text: ⌘↩ hides the panel at once all the same. Opened again while they copy, with
    /// a screenshot taken in that show, the landing leaves that screenshot and the blank editor be, and no draft is left.
    #[test]
    fn a_save_of_pictures_alone_hides_and_leaves_a_newer_shows_screenshot() {
        let (d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&ctl, &ui, &src, "");
        let go = attach::hold_copy_thread(&ctl.st);
        ctl.save();
        hide_after_save(&ctl);
        assert_eq!(service::list_drafts_logic(&ctl.st).unwrap().len(), 1);
        ctl.fresh_show();
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        ctl.render_shot();
        drop(go);
        land_held(&ctl, &lates);
        assert_eq!((ui.get_toast().as_str(), note_files(d.path())), ("Saved", 1));
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty());
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on(), "the newer show's screenshot stays");
        assert!(ctl.st.shots.take(Duration::ZERO).is_some(), "pending: a save attaches it");
    }

    /// As above with the screenshot attached too, and the save fails once it runs, after the hide: nothing is lost. The
    /// draft the hide kept has the text, the picture and the screenshot, and "Draft kept" says so on the icon. The save's
    /// line waits for the next show, where a restore brings it all back.
    #[test]
    fn a_save_carrying_pictures_that_fails_after_its_hide_keeps_it_all_as_a_draft() {
        let (d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&ctl, &ui, &src, "a");
        let go = attach::hold_copy_thread(&ctl.st);
        ctl.save();
        hide_after_save(&ctl);
        block_saves(d.path());
        drop(go);
        land_held(&ctl, &lates);
        assert_eq!(note_files(d.path()), 0);
        let kept = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "its draft has it all: {kept:?}");
        assert_eq!(captured(), [crate::toast::DRAFT_KEPT]);
        ctl.fresh_show();
        assert_eq!(ui.get_text(), "");
        assert!(ctl.compose.borrow().line_is_error(), "{:?}", ctl.compose.borrow().line());
        assert!(ctl.restore_draft(None));
        assert_eq!(ui.get_text().trim(), "a");
        assert_eq!(chip_labels(&ui).len(), 1, "the picture is back");
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on(), "and the screenshot");
    }

    /// As above, but the save fails at once, before the hide (the copy thread idle, the notes folder refusing): the
    /// screenshot it hands back is pending again in the show that is ending. The hide's draft keeps it all the same, and
    /// "Draft kept" says so once the save lands.
    #[test]
    fn a_save_carrying_pictures_that_fails_before_its_hide_keeps_its_screenshot() {
        let (d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&ctl, &ui, &src, "a");
        block_saves(d.path());
        ctl.save();
        copies_done(&ctl.st);
        hide_after_save(&ctl);
        land_held(&ctl, &lates);
        let kept = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "its draft has it all: {kept:?}");
        assert_eq!(captured(), [crate::toast::DRAFT_KEPT]);
    }

    /// ⌘↩ with pictures while the drafts folder refuses drafts: the hide keeps the text, picture and screenshot for the
    /// next show instead. Saved, nothing of them comes back; failed, the next show brings them all back.
    #[test]
    fn a_save_carrying_pictures_whose_draft_is_refused_brings_it_back_only_if_it_fails() {
        for fails in [false, true] {
            let (d, ui, ctl) = wired_with_shots();
            ctl.fresh_show();
            let lates = hold_lates(&ctl);
            let src = tempfile::tempdir().unwrap();
            compose_with_shot(&ctl, &ui, &src, "a");
            ctl.st.refuse_drafts();
            if fails {
                block_saves(d.path());
            }
            let go = attach::hold_copy_thread(&ctl.st);
            ctl.save();
            hide_after_save(&ctl);
            assert!(ctl.compose.borrow().retained.is_some(), "kept for the next show");
            drop(go);
            land_held(&ctl, &lates);
            ctl.st.allow_drafts();
            ctl.fresh_show();
            let c = ctl.compose.borrow();
            let back = (c.text.trim(), c.pictures.len(), c.shot.is_some());
            assert_eq!(back, if fails { ("a", 1, true) } else { ("", 0, false) }, "fails {fails}");
            assert_eq!(note_files(d.path()), usize::from(!fails));
        }
    }

    /// A save carrying pictures and the screenshot waits on the copy thread behind another copy (held here): the hide's
    /// draft keeps the screenshot too, in case the save fails, and the save writes it. Once it lands, the note has the
    /// screenshot (the icon says "Saved", not "no screenshot"), and no draft is left. A screenshot taken in a show opened
    /// meanwhile is that show's: it stays.
    #[test]
    fn a_save_carrying_pictures_keeps_its_screenshot_through_the_hide() {
        let (_d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&ctl, &ui, &src, "a");
        let go = attach::hold_copy_thread(&ctl.st);
        ctl.save();
        hide_after_save(&ctl);
        assert!(service::list_drafts_logic(&ctl.st).unwrap()[0].has_screenshot, "kept, in case the save fails");
        ctl.fresh_show();
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        ctl.render_shot();
        drop(go);
        land_held(&ctl, &lates);
        assert_eq!(ui.get_toast(), "Saved");
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty());
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on(), "the newer show's screenshot stays");
        assert!(ctl.st.shots.take(Duration::ZERO).is_some(), "pending: a save attaches it");
    }

    /// Quit while a save carrying pictures and the screenshot is still copying (held here): the hide's draft keeps the
    /// text, picture and screenshot, so the quit loses none of them. Quit once that save wrote its note but before it
    /// landed: the quit lands it, so no draft repeats the note.
    #[test]
    fn a_quit_while_pictures_copy_loses_nothing_and_leaves_no_duplicate() {
        for wrote in [false, true] {
            let (d, ui, ctl) = wired_with_shots();
            ctl.fresh_show();
            let src = tempfile::tempdir().unwrap();
            compose_with_shot(&ctl, &ui, &src, "a");
            let go = attach::hold_copy_thread(&ctl.st);
            ctl.save();
            hide_after_save(&ctl);
            if wrote {
                drop(go);
                copies_done(&ctl.st);
                flush_before_exit(&ctl);
                assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty(), "the note has it all");
                assert_eq!(note_files(d.path()), 1);
            } else {
                flush_before_exit(&ctl);
                let kept = service::list_drafts_logic(&ctl.st).unwrap();
                assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "{kept:?}");
                assert_eq!(note_files(d.path()), 0);
            }
        }
    }

    /// The panel opened again while a save carrying pictures is out: it is blank, its line says they are being attached,
    /// and the draft the hide kept can be restored. Restored, its text and pictures are in the editor and no longer the
    /// save's to take back; a save of them is refused while the first is out. Once that one lands, nothing offers them
    /// again: an editor still holding them is cleared, and a hide meanwhile kept them in a draft the landing takes back,
    /// which nothing said was kept.
    #[test]
    fn opening_the_panel_while_pictures_are_attached_offers_nothing_to_save_twice() {
        for hide in [false, true] {
            let (d, ui, ctl) = wired();
            ctl.fresh_show();
            let lates = hold_lates(&ctl);
            let src = tempfile::tempdir().unwrap();
            ctl.compose.borrow_mut().add_pictures(vec![source_picture(&src, "a.heic")]);
            typed(ui.window(), "a");
            let go = attach::hold_copy_thread(&ctl.st);
            ctl.save();
            hide_after_save(&ctl);
            ctl.fresh_show();
            assert_eq!((ui.get_text().as_str(), ui.get_toast().as_str()), ("", attach::ATTACHING));
            assert!(ctl.restore_draft(None));
            assert_eq!((ui.get_text().as_str(), chip_labels(&ui).len()), ("a", 1));
            ctl.save();
            assert!(queued().is_empty(), "refused: no hide");
            assert_eq!((ui.get_text().as_str(), chip_labels(&ui).len()), ("a", 1));
            if hide {
                assert!(ctl.release());
                hide_as_the_app(&ctl);
                assert_eq!(service::list_drafts_logic(&ctl.st).unwrap().len(), 1);
                assert!(captured().is_empty(), "the save takes it back: nothing said yet");
            }
            drop(go);
            land_held(&ctl, &lates);
            assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty(), "hide {hide}: no draft holds it");
            assert_eq!(note_files(d.path()), 1);
            ctl.fresh_show();
            assert_eq!((ui.get_text().as_str(), chip_labels(&ui).len(), ui.get_can_save()), ("", 0, false), "hide {hide}");
        }
    }

    /// As above with the screenshot: the restore brings it back pending with its text. Once the save lands, the editor
    /// clears and that copy goes too, so neither 📷 nor a save can bring the saved screenshot back into another note.
    #[test]
    fn a_restored_screenshot_goes_with_its_text_once_the_save_lands() {
        let (_d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&ctl, &ui, &src, "a");
        let go = attach::hold_copy_thread(&ctl.st);
        ctl.save();
        hide_after_save(&ctl);
        ctl.fresh_show();
        assert!(ctl.restore_draft(None));
        assert!(ctl.compose.borrow().shot.is_some());
        drop(go);
        land_held(&ctl, &lates);
        assert_eq!(ui.get_text(), "");
        assert!(ctl.compose.borrow().shot.is_none() && !ui.get_shot_on());
        assert!(ctl.st.shots.take(Duration::ZERO).is_none(), "no copy left pending");
    }

    /// As above, hidden again after the restore, and the save fails: the draft that hide kept stays, with the text, the
    /// picture and the screenshot, and "Draft kept" is said once, when the save lands.
    #[test]
    fn a_draft_restored_and_hidden_again_while_its_save_fails_is_said_kept_once() {
        let (d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        let src = tempfile::tempdir().unwrap();
        compose_with_shot(&ctl, &ui, &src, "a");
        let go = attach::hold_copy_thread(&ctl.st);
        ctl.save();
        hide_after_save(&ctl);
        ctl.fresh_show();
        assert!(ctl.restore_draft(None));
        assert!(ctl.release());
        hide_as_the_app(&ctl);
        assert!(captured().is_empty());
        block_saves(d.path());
        drop(go);
        land_held(&ctl, &lates);
        let kept = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "{kept:?}");
        assert_eq!(captured(), [crate::toast::DRAFT_KEPT]);
    }

    /// A save without pictures is out (the notes folder held) and its hide keeps its text as the draft it takes back.
    /// The panel opened again, that draft is restored and Esc hides it again: the new draft is the one the save takes
    /// back, so nothing says "Draft kept", and once the save lands no draft repeats the note.
    #[test]
    fn a_draft_restored_while_a_save_stalls_is_taken_back_once_it_lands() {
        let (d, ui, ctl) = wired_with_short_timeouts();
        ctl.fresh_show();
        let lates = hold_lates(&ctl);
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        ctl.save();
        assert!(ctl.release());
        hide_as_the_app(&ctl);
        ctl.fresh_show();
        assert!(ctl.restore_draft(None));
        assert_eq!(ui.get_text().as_str(), "a");
        assert!(ctl.release());
        hide_as_the_app(&ctl);
        assert!(captured().is_empty(), "the save may still write it all");
        drop(hold);
        land_held(&ctl, &lates);
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty());
        assert_eq!((captured(), note_files(d.path())), (vec!["Saved".to_string()], 1));
    }

    // ---- "Attach Picture…" and a paste (`attach_picture`, `paste_pictures`)

    /// Stand-ins for the dialog and the pasteboard, set on `ctl`.
    fn fake_ways_in(ctl: &Ctl) -> Rc<attach::FakeWaysIn> {
        let ways = Rc::new(attach::FakeWaysIn::default());
        ctl.set_ways_in(ways.ways_in());
        ways
    }

    /// A pasteboard holding image data of type `uti` alone.
    fn image_offer(uti: &str, bytes: &[u8]) -> attach::PasteOffer {
        attach::PasteOffer { images: vec![(uti.into(), bytes.to_vec())], ..Default::default() }
    }

    /// The compose chips' labels.
    fn chip_labels(ui: &PanelWindow) -> Vec<String> {
        use slint::Model;
        ui.get_pictures().iter().map(|c| c.label.to_string()).collect()
    }

    /// ⌘V in compose: image data on the pasteboard becomes a chip and types nothing; the pictures among a Finder copy's
    /// files become chips and the rest are counted; text pastes as ever. The editor's Paste asks the same.
    #[test]
    fn a_paste_in_compose_adds_its_pictures_as_chips_and_text_pastes_as_ever() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let ways = fake_ways_in(&ctl);
        let w = ui.window();
        typed(w, "abc");
        ui.invoke_set_selection(0, 3);
        chord(w, &[Key::Control], "c");
        ui.invoke_set_selection(3, 3);
        *ways.offer.borrow_mut() = attach::PasteOffer { has_text: true, images: vec![("public.png".into(), b"png".to_vec())], ..Default::default() };
        chord(w, &[Key::Control], "v");
        assert_eq!((ui.get_text().as_str(), chip_labels(&ui).len()), ("abcabc", 0), "text with image data: the text");
        *ways.offer.borrow_mut() = image_offer("public.png", b"png");
        chord(w, &[Key::Control], "v");
        assert_eq!(ui.get_text(), "abcabc", "nothing typed");
        assert_eq!(ctl.compose.borrow().pictures, [PictureSource::Pasted { bytes: Arc::new(b"png".to_vec()), ext: "png".into() }]);
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        let PictureSource::File(pdf) = source_picture(&src, "paper.pdf") else { unreachable!() };
        *ways.offer.borrow_mut() = attach::PasteOffer { files: vec![pdf, shot.clone()], has_text: true, images: vec![("public.tiff".into(), b"icon".to_vec())] };
        chord(w, &[Key::Control], "v");
        assert_eq!(chip_labels(&ui), ["Pasted picture", "shot.png"]);
        assert_eq!(ui.get_toast(), "Didn't attach 1 file · it isn't a picture");
        assert_eq!(ui.get_text(), "abcabc");
        // The editor's menu: Paste.
        *ways.offer.borrow_mut() = image_offer("public.jpeg", b"jpeg");
        ui.invoke_show_spell_menu();
        element(&ui, "Paste").invoke_accessible_default_action();
        assert_eq!(chip_labels(&ui), ["Pasted picture", "shot.png", "Pasted picture"]);
        assert_eq!(ui.get_text(), "abcabc");
    }

    /// "Attach Picture…" in compose (⌘⇧A, the footer's button, the editor's menu): the dialog's pictures become chips,
    /// the rest counted; a canceled dialog adds none. The menu has room for its new row.
    #[test]
    fn attach_picture_in_compose_adds_the_pictures_picked() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let ways = fake_ways_in(&ctl);
        chord(ui.window(), &[Key::Control, Key::Shift], "a");
        assert_eq!((ways.asked.get(), chip_labels(&ui).len()), (1, 0), "canceled: none");
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        let PictureSource::File(pdf) = source_picture(&src, "paper.pdf") else { unreachable!() };
        *ways.picks.borrow_mut() = vec![shot, pdf];
        chord(ui.window(), &[Key::Control, Key::Shift], "a");
        assert_eq!(chip_labels(&ui), ["shot.png"]);
        assert_eq!(ui.get_toast(), "Didn't attach 1 file · it isn't a picture");
        element(&ui, "Attach picture").invoke_accessible_default_action();
        assert_eq!((ways.asked.get(), chip_labels(&ui)), (3, vec!["shot.png".to_string(); 2]));
        ui.invoke_show_spell_menu();
        let (cut, all) = (element(&ui, "Cut"), element(&ui, "Select All"));
        assert!(all.absolute_position().y + all.size().height - cut.absolute_position().y <= ui.get_spell_menu_h() - 10.0, "the menu fits its rows");
        element(&ui, "Attach Picture…").invoke_accessible_default_action();
        assert_eq!((ways.asked.get(), chip_labels(&ui).len()), (4, 3));
        assert!(ui.get_can_save(), "pictures alone save");
    }

    /// In a note being edited, a paste and "Attach Picture…" attach to the note after the caret's line (the copy lands
    /// later), never to compose; the files that aren't pictures are counted.
    #[test]
    fn a_paste_or_a_pick_in_an_edit_lands_in_the_note_after_the_caret() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let ways = fake_ways_in(&ctl);
        let copies = attach::Held::new(&ctl.st);
        ctl.note.set_copier(copies.copier());
        let n = seed_note(&ctl, "first\nsecond");
        open(&ctl, &n, false);
        assert_eq!(ui.get_text(), "first\nsecond");
        ui.invoke_reading_line_clicked(-1); // a click in the formatted note: editing starts
        ui.invoke_set_selection(2, 2);
        *ways.offer.borrow_mut() = image_offer("public.png", &crate::thumbs::test_png(40, 20));
        chord(ui.window(), &[Key::Control], "v");
        assert_eq!((ui.get_text().as_str(), copies.len()), ("first\nsecond", 1), "nothing typed; the copy is out");
        copies.land(&ctl.note);
        settle(&ui);
        let stem = Path::new(&n.rel_path).file_stem().unwrap().to_string_lossy().into_owned();
        let pasted = format!("![]({stem}.assets/pasted-1-{}.png)", &blake3::hash(&crate::thumbs::test_png(40, 20)).to_hex()[..6]);
        assert_eq!(ui.get_text(), format!("first\n{pasted}\nsecond"));
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        let PictureSource::File(pdf) = source_picture(&src, "paper.pdf") else { unreachable!() };
        *ways.picks.borrow_mut() = vec![pdf, shot];
        focus_run(&ui, 0, 0);
        chord(ui.window(), &[Key::Control, Key::Shift], "a");
        assert_eq!(ui.get_toast(), "Didn't attach 1 file · it isn't a picture");
        copies.land(&ctl.note);
        settle(&ui);
        assert_eq!(ui.get_text(), format!("first\n![]({stem}.assets/shot.png)\n{pasted}\nsecond"));
        assert!(ctl.compose.borrow().pictures.is_empty(), "never compose's");
    }

    /// The dialog opened in an edit answers once the note has left: its picture goes nowhere, not to compose's chips
    /// either, and the notice says the note was closed. While the dialog is up the Shell knows (it is no click away),
    /// and it is told when it closes. Answered where it opened, the picture lands; opened in compose and answered after a
    /// hide, it doesn't.
    #[test]
    fn pictures_picked_after_the_panel_left_their_note_are_not_attached() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let ways = fake_ways_in(&ctl);
        ways.hold.set(true);
        let told = Rc::new(RefCell::new(Vec::new()));
        let t = told.clone();
        ctl.set_picker_hook(move |open| t.borrow_mut().push(open));
        let copies = attach::Held::new(&ctl.st);
        ctl.note.set_copier(copies.copier());
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        *ways.picks.borrow_mut() = vec![shot];
        let n = seed_note(&ctl, "first");
        open(&ctl, &n, false);
        chord(ui.window(), &[Key::Control, Key::Shift], "a");
        assert_eq!(*told.borrow(), [true], "the Shell knows it is up");
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        assert_eq!(ctl.nav.top_view(), 0, "the note left");
        ways.answer();
        assert_eq!(*told.borrow(), [true, false], "and that it closed");
        assert_eq!(ui.get_toast(), "Didn't attach shot.png · the note was closed");
        assert!(ctl.compose.borrow().pictures.is_empty() && copies.len() == 0, "nowhere");
        // Opened in compose and answered there: a chip.
        chord(ui.window(), &[Key::Control, Key::Shift], "a");
        ways.answer();
        assert_eq!(chip_labels(&ui), ["shot.png"]);
        // Opened in compose, answered after a hide: nothing joins the hidden panel (the hide kept its chip as a draft).
        chord(ui.window(), &[Key::Control, Key::Shift], "a");
        ctl.visible.set(false); // what `AppHost::hide` does
        ctl.dismiss();
        ways.answer();
        assert_eq!(ctl.compose.borrow().pictures.len(), 0, "nothing joined the hidden panel");
        assert_eq!(captured().last().map(String::as_str), Some("Didn't attach shot.png · the note was closed"));
        assert_eq!(*told.borrow(), [true, false, true, false, true, false]);
    }

    /// An append takes a pasted picture as a chip (it saves compose's), and its Save follows with no text.
    #[test]
    fn a_paste_in_an_append_adds_a_chip_its_save_takes() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let ways = fake_ways_in(&ctl);
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, true);
        assert!(!ui.get_can_save());
        *ways.offer.borrow_mut() = image_offer("public.png", b"png");
        chord(ui.window(), &[Key::Control], "v");
        assert_eq!(chip_labels(&ui), ["Pasted picture"]);
        assert!(ui.get_can_save(), "a picture alone appends");
        element(&ui, "Remove picture Pasted picture").invoke_accessible_default_action();
        assert!(!ui.get_can_save(), "and none doesn't");
    }

    /// Over the history list or search, the panel takes no pictures (ruling R20, as R17 for a drop): ⌘⇧A opens no
    /// dialog, and a paste of a picture is the text paste's.
    #[test]
    fn the_history_list_and_search_take_no_picture_picked_or_pasted() {
        use crate::panel::nav::NavKey;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let ways = fake_ways_in(&ctl);
        *ways.offer.borrow_mut() = image_offer("public.png", b"png");
        ctl.history.on_show();
        ctl.nav.on_key(NavKey::Up, true);
        assert_eq!(ctl.nav.top_view(), 1, "the history list shows");
        ctl.attach_picture();
        assert!(!ctl.paste_pictures(), "a paste is the text's");
        ctl.nav.on_key(NavKey::Esc, false);
        assert!(ctl.nav.on_key(NavKey::CmdF, false));
        assert_eq!(ctl.nav.top_view(), 2, "search shows");
        ctl.attach_picture();
        assert!(!ctl.paste_pictures(), "a paste is the text's");
        assert_eq!(ways.asked.get(), 0, "no dialog");
        assert!(ctl.compose.borrow().pictures.is_empty() && chip_labels(&ui).is_empty(), "no chips");
    }

    /// A note that can't be edited takes no pictures: a paste is the editor's (which takes nothing), the dialog never
    /// opens, and the menu's "Attach Picture…" is off.
    #[test]
    fn a_read_only_note_takes_no_pictures() {
        use slint::platform::Key;
        let (d, ui, ctl) = wired();
        let ways = fake_ways_in(&ctl);
        std::fs::write(d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
        let t = service::NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
        assert!(ctl.nav.open_note(t, "bad".into(), None, false));
        assert!(ui.get_read_only());
        let text = ui.get_text();
        *ways.offer.borrow_mut() = image_offer("public.png", b"png");
        chord(ui.window(), &[Key::Control], "v");
        assert!(!ctl.paste_pictures(), "refused");
        chord(ui.window(), &[Key::Control, Key::Shift], "a");
        element(&ui, "Attach picture").invoke_accessible_default_action();
        assert_eq!(ways.asked.get(), 0, "no dialog");
        ui.invoke_show_spell_menu();
        assert!(!enabled(&ui, "Attach Picture…"));
        assert!(ctl.compose.borrow().pictures.is_empty());
        assert_eq!(ui.get_text(), text);
    }

    // ---- Files dragged from Finder (`FileDrops`)

    /// The panel's drops (`panel_drops`), the pointer at the y `at` holds in place of the system's.
    fn panel_drops_at(ctl: &Rc<Ctl>, ui: &PanelWindow, at: &Rc<Cell<Option<f32>>>) -> Rc<FileDrops> {
        let at = at.clone();
        FileDrops::new(DropTarget { pointer_y: Box::new(move || at.get()), ..panel_drops(ctl, ui) })
    }

    /// winit's events for `files` coming over the window, one per file; each is the hook's.
    fn hover(d: &FileDrops, files: &[&PathBuf]) {
        for f in files {
            assert_eq!(d.event(&WinitEvent::HoveredFile(f.to_path_buf())), EventResult::PreventDefault);
        }
    }

    /// winit's events for `files` dropping on the window, one per file, all in one turn; each is the hook's.
    fn drop_on(d: &FileDrops, files: &[&PathBuf]) {
        for f in files {
            assert_eq!(d.event(&WinitEvent::DroppedFile(f.to_path_buf())), EventResult::PreventDefault);
        }
    }

    /// The column's drop line, while it shows.
    fn drop_line(ui: &PanelWindow) -> Option<i_slint_backend_testing::ElementHandle> {
        i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "NoteColumn::drop-line").next()
    }

    /// Files hovering over a note being edited: the drop line follows the pointer, read at once and then every 16 ms.
    /// Dropped together (one event each), they are one batch once the turn is over: the pictures land, in order, at the
    /// boundary the drop line showed last, as one copy, and the rest are counted. The hover is over.
    #[test]
    fn files_dropped_on_a_note_being_edited_land_where_the_drop_line_showed() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let copies = attach::Held::new(&ctl.st);
        ctl.note.set_copier(copies.copier());
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        let stem = Path::new(&ctl.nav.note_path().unwrap()).file_stem().unwrap().to_string_lossy().into_owned();
        let src = tempfile::tempdir().unwrap();
        let [PictureSource::File(shot), PictureSource::File(pdf), PictureSource::File(heic)] =
            ["shot.png", "paper.pdf", "b.heic"].map(|n| source_picture(&src, n))
        else {
            unreachable!()
        };
        let block = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "PictureBlock").next().expect("the picture");
        let (top, bottom) = (block.absolute_position().y, block.absolute_position().y + block.size().height);
        let at = Rc::new(Cell::new(Some(top + 3.0)));
        let drops = panel_drops_at(&ctl, &ui, &at);
        hover(&drops, &[&shot, &pdf, &heic]);
        assert_eq!(ui.get_files_y(), top + 3.0, "read at once");
        settle(&ui);
        let line = drop_line(&ui).expect("the drop line");
        assert!((line.absolute_position().y + line.size().height / 2.0 - top).abs() < 1.5, "before the picture");
        at.set(Some(bottom - 3.0));
        i_slint_backend_testing::mock_elapsed_time(DROP_HOVER_TICK);
        assert_eq!(ui.get_files_y(), bottom - 3.0, "read again a frame later");
        settle(&ui);
        let line = drop_line(&ui).expect("the drop line");
        assert!((line.absolute_position().y + line.size().height / 2.0 - bottom).abs() < 1.5, "after the picture");
        drop_on(&drops, &[&shot, &pdf, &heic]);
        assert_eq!(copies.len(), 0, "the batch waits for the turn's end");
        settle(&ui);
        assert_eq!(copies.len(), 1, "one copy for the batch");
        assert_eq!(ui.get_toast(), "Didn't attach 1 file · it isn't a picture");
        assert_eq!(ui.get_files_y(), -1.0);
        assert!(!drops.hover.running(), "the hover is over");
        assert!(drop_line(&ui).is_none());
        copies.land(&ctl.note);
        settle(&ui);
        let landed = format!("![]({stem}.assets/shot.png)\n![]({stem}.assets/b.heic)");
        assert_eq!(ui.get_text(), body.replace("s.png)\n", &format!("s.png)\n{landed}\n")));
        assert!(ctl.compose.borrow().pictures.is_empty(), "never compose's");
        // Dropped with no drop line shown (the pointer can't be read): where a paste would land, after the caret's line.
        at.set(None);
        focus_run(&ui, 0, 0);
        hover(&drops, &[&shot]);
        assert_eq!(ui.get_files_y(), -1.0);
        drop_on(&drops, &[&shot]);
        settle(&ui);
        copies.land(&ctl.note);
        settle(&ui);
        // The same picture again links the file the note has (no `-2` copy).
        assert!(ui.get_text().starts_with(&format!("a\n![]({stem}.assets/shot.png)\n![s]")), "{}", ui.get_text());
    }

    /// Files coming over a note being read (its column under the formatted view) end reading at once: the column
    /// shows, where it was under the view, with its drop line, and the picture lands where that line showed, as it
    /// would on the note being edited under the same pointer.
    #[test]
    fn files_over_a_note_being_read_end_reading_and_land_at_the_drop_line() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let copies = attach::Held::new(&ctl.st);
        ctl.note.set_copier(copies.copier());
        let body = "a\n![s](n.assets/s.png)\nb";
        read_column_note(&ctl, &ui, body, (40, 20));
        settle(&ui);
        assert!(ui.get_note_reading(), "read formatted");
        let stem = Path::new(&ctl.nav.note_path().unwrap()).file_stem().unwrap().to_string_lossy().into_owned();
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        // The column's picture, top to bottom (the formatted view's own is elsewhere).
        let picture = || {
            let column = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "NoteColumn").next();
            let block = column.expect("the column").query_descendants().match_type_name("PictureBlock").find_first();
            let b = block.expect("its picture");
            (b.absolute_position().y, b.absolute_position().y + b.size().height)
        };
        let (top, bottom) = picture();
        let drops = panel_drops_at(&ctl, &ui, &Rc::new(Cell::new(Some(bottom - 3.0))));
        hover(&drops, &[&shot]);
        assert!(!ui.get_note_reading(), "reading ended as they came");
        settle(&ui);
        assert_eq!(picture(), (top, bottom), "the column where it was");
        let line = drop_line(&ui).expect("the drop line");
        assert!((line.absolute_position().y + line.size().height / 2.0 - bottom).abs() < 1.5, "after the picture");
        drop_on(&drops, &[&shot]);
        settle(&ui);
        copies.land(&ctl.note);
        settle(&ui);
        assert_eq!(ui.get_text(), body.replace("s.png)\n", &format!("s.png)\n![]({stem}.assets/shot.png)\n")));
    }

    /// Files coming over a note read in the single editor end reading too: the editor shows, as it does while editing.
    #[test]
    fn files_over_a_note_read_in_the_single_editor_end_reading() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let n = seed_note(&ctl, "Cabin weekend\n**Pack** it");
        open(&ctl, &n, false);
        assert!(ui.get_note_reading(), "read formatted");
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        let drops = panel_drops_at(&ctl, &ui, &Rc::new(Cell::new(Some(40.0))));
        hover(&drops, &[&shot]);
        assert!(!ui.get_note_reading(), "the editor shows");
    }

    /// Over compose, files dropped anywhere become chips, and the rest are counted. Files that leave without dropping
    /// drop nothing, and take the drop line with them; so does the panel hiding under them. The window's other events
    /// are its own.
    #[test]
    fn files_dropped_on_compose_become_chips_and_files_that_leave_drop_nothing() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        let [PictureSource::File(shot), PictureSource::File(pdf)] = ["shot.png", "paper.pdf"].map(|n| source_picture(&src, n)) else {
            unreachable!()
        };
        let at = Rc::new(Cell::new(Some(40.0)));
        let drops = panel_drops_at(&ctl, &ui, &at);
        hover(&drops, &[&shot]);
        assert_eq!(ui.get_files_y(), 40.0);
        assert_eq!(drops.event(&WinitEvent::HoveredFileCancelled), EventResult::PreventDefault);
        assert_eq!(ui.get_files_y(), -1.0, "they left");
        assert!(!drops.hover.running());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
        assert!(chip_labels(&ui).is_empty(), "nothing dropped");
        hover(&drops, &[&shot, &pdf]);
        drop_on(&drops, &[&shot, &pdf]);
        settle(&ui);
        assert_eq!(chip_labels(&ui), ["shot.png"]);
        assert_eq!(ui.get_toast(), "Didn't attach 1 file · it isn't a picture");
        assert!(ui.get_can_save(), "a picture alone saves");
        assert_eq!(drops.event(&WinitEvent::Focused(true)), EventResult::Propagate, "not a file's");
        // The panel hid under files hovering: the hover is over.
        hover(&drops, &[&shot]);
        assert!(drops.hover.running());
        ctl.visible.set(false); // what `AppHost::hide` does
        i_slint_backend_testing::mock_elapsed_time(DROP_HOVER_TICK);
        assert!(!drops.hover.running());
        assert_eq!(ui.get_files_y(), -1.0);
    }

    /// Files dropped while the panel hides (its collapse still on screen) join nothing: the hide kept the draft already,
    /// and the next show would lose them. Nor does a drop line show.
    #[test]
    fn files_dropped_while_the_panel_hides_change_nothing() {
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        let drops = panel_drops_at(&ctl, &ui, &Rc::new(Cell::new(Some(40.0))));
        hover(&drops, &[&shot]);
        assert_eq!(ui.get_files_y(), 40.0);
        ctl.visible.set(false); // what `AppHost::hide` does, before the collapse
        ctl.dismiss();
        drop_on(&drops, &[&shot]);
        settle(&ui);
        assert!(ctl.compose.borrow().pictures.is_empty() && chip_labels(&ui).is_empty(), "nothing joined the hidden panel");
        (drops.target.files_y)(40.0);
        assert_eq!(ui.get_files_y(), -1.0, "no drop line");
        ctl.fresh_show();
        assert!(ctl.compose.borrow().pictures.is_empty());
    }

    /// Over the history list or search, the panel takes no dropped files (ruling R17): no drop line, no chip, no copy, no
    /// notice.
    #[test]
    fn files_dropped_over_the_history_list_or_search_change_nothing() {
        use crate::panel::nav::NavKey;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        let copies = attach::Held::new(&ctl.st);
        ctl.note.set_copier(copies.copier());
        let src = tempfile::tempdir().unwrap();
        let [PictureSource::File(shot), PictureSource::File(pdf)] = ["shot.png", "paper.pdf"].map(|n| source_picture(&src, n)) else {
            unreachable!()
        };
        let drops = panel_drops_at(&ctl, &ui, &Rc::new(Cell::new(Some(40.0))));
        let toast = ui.get_toast();
        ctl.history.on_show();
        ctl.nav.on_key(NavKey::Up, true);
        assert_eq!(ctl.nav.top_view(), 1, "the history list shows");
        hover(&drops, &[&shot, &pdf]);
        assert_eq!(ui.get_files_y(), -1.0, "no drop line");
        drop_on(&drops, &[&shot, &pdf]);
        settle(&ui);
        assert!(ctl.compose.borrow().pictures.is_empty() && chip_labels(&ui).is_empty(), "no chips");
        assert_eq!((copies.len(), ui.get_toast()), (0, toast.clone()), "no copy, no notice");
        ctl.nav.on_key(NavKey::Esc, false);
        assert!(ctl.nav.on_key(NavKey::CmdF, false));
        assert_eq!(ctl.nav.top_view(), 2, "search shows");
        hover(&drops, &[&shot]);
        assert_eq!(ui.get_files_y(), -1.0, "no drop line");
        drop_on(&drops, &[&shot]);
        settle(&ui);
        assert!(ctl.compose.borrow().pictures.is_empty() && chip_labels(&ui).is_empty(), "no chips");
        assert_eq!((copies.len(), ui.get_toast()), (0, toast), "no copy, no notice");
    }

    /// A note that can't be edited takes no dropped files: no chip, no copy, no notice.
    #[test]
    fn a_note_that_cant_be_edited_takes_no_dropped_files() {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        let copies = attach::Held::new(&ctl.st);
        ctl.note.set_copier(copies.copier());
        std::fs::write(d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
        let t = service::NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
        assert!(ctl.nav.open_note(t, "bad".into(), None, false));
        assert!(ui.get_read_only());
        let (text, toast) = (ui.get_text(), ui.get_toast());
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(shot) = source_picture(&src, "shot.png") else { unreachable!() };
        let drops = panel_drops_at(&ctl, &ui, &Rc::new(Cell::new(Some(40.0))));
        hover(&drops, &[&shot]);
        drop_on(&drops, &[&shot]);
        settle(&ui);
        assert_eq!(copies.len(), 0);
        assert!(ctl.compose.borrow().pictures.is_empty());
        assert_eq!((ui.get_text(), ui.get_toast()), (text, toast));
    }

    /// A note save not landed by its limit (20 ms here) says so in the panel, still showing; then it lands: its notice
    /// is up and the red "isn't responding" line is gone for good (it would invite a second append).
    #[test]
    fn a_late_note_save_takes_its_stalled_line_down() {
        let (_d, ui, ctl) = wired_with_short_timeouts();
        ctl.fresh_show();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, true);
        typed(ui.window(), "added");
        let hold = ctl.st.io.hold();
        ctl.save_note(Resolve::None);
        std::thread::sleep(Duration::from_millis(30));
        service::poll_stalled();
        assert_eq!(ctl.compose.borrow().line(), Some("Notes folder isn't responding · text kept here"));
        drop(hold);
        land(&ctl);
        assert!(!ctl.compose.borrow().line_is_error(), "{:?}", ctl.compose.borrow().line());
        assert!(ui.get_toast().starts_with("Added to "), "{}", ui.get_toast());
    }

    /// A save while one is still out past its limit is refused at once: the folder isn't answering. Only the first ever
    /// lands.
    #[test]
    fn a_save_while_one_is_past_its_limit_is_refused() {
        let (d, ui, ctl) = wired_with_short_timeouts();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        let (_, late) = ctl.compose.borrow_mut().save(&ctl.st, now()).expect("sent");
        std::thread::sleep(Duration::from_millis(30));
        typed(ui.window(), "b");
        let Err(e) = ctl.compose.borrow_mut().save(&ctl.st, now()) else { panic!("not refused") };
        assert_eq!((e.op, e.cause), (Op::SaveNote, Cause::Stalled), "{e}");
        assert_eq!(ctl.compose.borrow().line(), Some("Notes folder isn't responding · text kept here"));
        assert_eq!(ctl.compose.borrow().text, "ab");
        drop(hold);
        late.wait().unwrap();
        assert_eq!(note_files(d.path()), 1);
    }

    /// Pre-flight R7: a save stalls, Esc keeps the text as a dismissed draft (draft writes never wait on the notes
    /// folder), then the save lands. The saved text never comes back as a draft: the hide's draft goes once the note has
    /// all it holds, "Draft kept" is never said beside "Saved", and the next show is blank, with no line.
    #[test]
    fn a_late_save_after_a_hide_does_not_bring_the_text_back() {
        let (d, ui, ctl) = wired_with_short_timeouts();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        let (seq, late) = ctl.compose.borrow_mut().save(&ctl.st, now()).expect("sent");
        assert!(ctl.release(), "draft writes don't wait for a stalled folder");
        ctl.visible.set(false); // what `AppHost::hide` does
        let r = ctl.dismiss();
        assert!(matches!(r.kept, Kept::Folder) && r.entry.is_some(), "{r:?}");
        assert_eq!(service::list_drafts_logic(&ctl.st).unwrap().len(), 1, "kept, in case the save fails");
        assert!(captured().is_empty(), "nothing said yet: the save may still write it");
        drop(hold);
        ctl.late_saved(seq, "a".into(), vec![], late.wait());
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty(), "the note has it all");
        ctl.fresh_show();
        assert_eq!(ui.get_text(), "");
        assert_eq!(ctl.compose.borrow().line(), None);
        assert_eq!(captured(), ["Saved"]);
        assert_eq!(note_files(d.path()), 1);
    }

    /// As above, with more typed before Esc (the panel stayed: here the hide comes by hand): the hide's draft holds
    /// newer text than the save writes, so it isn't the save's to take back. "Draft kept" says so as it is kept, and it
    /// stays once the save lands.
    #[test]
    fn a_hide_with_newer_text_while_a_save_is_out_keeps_its_draft_and_says_so() {
        let (d, ui, ctl) = wired_with_short_timeouts();
        ctl.fresh_show();
        typed(ui.window(), "a");
        let hold = ctl.st.io.hold();
        let (seq, late) = ctl.compose.borrow_mut().save(&ctl.st, now()).expect("sent");
        typed(ui.window(), "b");
        assert!(ctl.release());
        ctl.visible.set(false); // what `AppHost::hide` does
        assert!(matches!(ctl.dismiss().kept, Kept::Folder));
        assert_eq!(captured(), [crate::toast::DRAFT_KEPT]);
        drop(hold);
        ctl.late_saved(seq, "a".into(), vec![], late.wait());
        let kept: Vec<String> = service::list_drafts_logic(&ctl.st).unwrap().into_iter().map(|x| x.text.trim().to_string()).collect();
        assert_eq!(kept, ["ab"], "newer than the note: it stays");
        assert_eq!(captured(), [crate::toast::DRAFT_KEPT, "Saved"]);
        assert_eq!(note_files(d.path()), 1);
        ctl.fresh_show();
        assert_eq!(ui.get_text(), "");
    }

    /// Review B3: a save that took the screenshot stalls (the notes folder stops answering mid-save: blocked here right
    /// after it took the screenshot), the hide follows, then the save fails. The hide kept the text as a dismissed
    /// draft (draft writes never wait on the notes folder), with the screenshot the save took (final review I2: so a
    /// quit or a crash meanwhile loses neither); the copy the failed save hands back is dropped, nothing says the
    /// screenshot is lost, the icon says how to get it back, and a restore brings back the text with the screenshot
    /// pending again.
    #[test]
    fn a_late_save_that_fails_after_a_hide_gives_its_screenshot_back() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (d, ui, ctl) = wired_with(|st| {
            // The save waits in its job for `go`: on the I/O worker's own thread.
            st.io = crate::io_worker::IoWorker::new();
            st.timeouts.save = Duration::from_millis(20);
            st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted());
            *st.shot_taken_hook.lock().unwrap() = Some(Box::new(move || {
                let _ = wait.recv();
            }));
        });
        ctl.fresh_show();
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        typed(ui.window(), "a");
        let (seq, late) = ctl.compose.borrow_mut().save(&ctl.st, now()).expect("sent");
        // Once it runs, the save fails: its year folder can't be made.
        std::fs::write(d.path().join(now().format("%Y").to_string()), "in the way").unwrap();
        // What `AppHost::hide` does.
        assert!(ctl.release());
        ctl.visible.set(false);
        ctl.history.on_hide();
        ctl.nav.on_hide();
        let r = ctl.dismiss();
        ctl.st.shots.clear();
        assert!(matches!(r.kept, Kept::Folder) && r.entry.is_some(), "{r:?}");
        assert!(service::list_drafts_logic(&ctl.st).unwrap()[0].has_screenshot, "the hide kept the save's too");
        go.send(()).unwrap();
        ctl.late_saved(seq, "a".into(), vec![], late.wait());
        assert_eq!(note_files(d.path()), 0);
        let kept = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(kept.len() == 1 && kept[0].text.trim() == "a" && kept[0].has_screenshot, "its draft has it: {kept:?}");
        assert_eq!(captured(), ["Note couldn't be saved · text kept · ⌥⌘Z to restore"], "nothing says it is lost");
        ctl.fresh_show();
        assert_eq!(ui.get_text(), "");
        assert!(ctl.restore_draft(None));
        assert_eq!(ui.get_text().trim(), "a");
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on());
        assert!(ctl.st.shots.take(Duration::ZERO).is_some(), "pending again: a save attaches it");
    }

    /// Lets the held save run with the notes folder away (renamed), so it fails, and lands it; then the folder is back.
    #[cfg(unix)]
    fn land_with_the_folder_away(ctl: &Ctl, root: &Path, hold: crate::io_worker::Hold) {
        let away = root.with_extension("away");
        std::fs::rename(root, &away).unwrap();
        drop(hold);
        land(ctl);
        std::fs::rename(&away, root).unwrap();
    }

    /// Final review I2: a screenshot alone (no text), its save failing after the hide: the hide's draft kept the
    /// screenshot the save took, so the icon's way back is true, and ⌥⌘Z brings the screenshot back.
    // Unix only: it moves the notes folder with the rig's index open in it, which Windows refuses (a file is open).
    #[cfg(unix)]
    #[test]
    fn a_screenshot_alone_whose_save_fails_after_the_hide_comes_back_with_restore() {
        let (d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        ctl.render_shot();
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        land_with_the_folder_away(&ctl, d.path(), hold);
        assert_eq!(captured(), ["Notes folder isn't available · text kept · ⌥⌘Z to restore"]);
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].has_screenshot, "{kept:?}");
        ctl.fresh_show();
        assert!(ctl.restore_draft(None));
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on(), "the screenshot is back");
        assert!(ctl.st.shots.take(Duration::ZERO).is_some(), "pending again: a save attaches it");
    }

    /// As above for an append of a screenshot alone: its kept draft holds the screenshot, and ⌥⌘Z opens the note to
    /// append to with the screenshot attached again.
    // Unix only: it moves the notes folder with the rig's index open in it, which Windows refuses (a file is open).
    #[cfg(unix)]
    #[test]
    fn a_screenshot_alone_appended_whose_save_fails_after_the_hide_comes_back_with_restore() {
        let (d, ui, ctl) = wired_with_shots();
        ctl.fresh_show();
        let n = seed_note(&ctl, "note one");
        ctl.compose.borrow_mut().toggle_shot(&ctl.st, now());
        ctl.render_shot();
        open(&ctl, &n, true);
        let hold = ctl.st.io.hold();
        ctl.save();
        hide_after_save(&ctl);
        land_with_the_folder_away(&ctl, d.path(), hold);
        assert_eq!(captured(), ["Notes folder isn't available · text kept · ⌥⌘Z to restore"]);
        let kept = drafts(&ctl);
        assert!(kept.len() == 1 && kept[0].has_screenshot, "{kept:?}");
        ctl.fresh_show();
        assert!(ctl.restore_draft(None));
        assert_eq!(ctl.nav.top_view(), 3, "the note, to append to");
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on(), "the screenshot is back");
        assert!(ctl.st.shots.take(Duration::ZERO).is_some(), "pending again: the append attaches it");
    }

    #[test]
    fn compose_save_error_stays_in_the_footer() {
        let (_d, _ui, ctl) = wired();
        ctl.compose.borrow_mut().on_edit("   ", Instant::now());
        ctl.save();
        assert!(captured().is_empty());
        assert!(ctl.compose.borrow().line().is_none() || ctl.compose.borrow().line_is_error());
    }

    #[test]
    fn dismiss_with_text_toasts_draft_kept() {
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "keep this");
        ctl.dismiss();
        assert_eq!(captured(), [crate::toast::DRAFT_KEPT]);
        assert!(ctl.compose.borrow().line().is_none(), "not in the footer");
    }

    #[test]
    fn notices_go_to_the_panel_while_it_shows_and_to_the_icon_when_hidden() {
        use crate::error::Notice;
        let (_d, ui, ctl) = wired();
        ctl.fresh_show();
        ctl.notify(Notice::Success("in the panel".into()));
        assert_eq!(ctl.compose.borrow().line(), Some("in the panel"));
        assert_eq!(ui.get_toast(), "in the panel");
        assert!(captured().is_empty());
        ctl.visible.set(false); // what `AppHost::hide` does
        ctl.notify(Notice::Degraded("on the icon".into()));
        ctl.notify(Notice::Blocked("for the next show".into()));
        assert_eq!(captured(), ["on the icon"]);
        ctl.fresh_show();
        assert_eq!(ctl.compose.borrow().line(), Some("for the next show"));
        assert_eq!(ui.get_toast(), "for the next show");
        assert!(ui.get_toast_error());
        ctl.notify_hidden(Notice::Success("Saved".into()));
        assert_eq!(captured(), ["on the icon", "Saved"], "a save that hides the panel goes to the icon");
    }

    #[test]
    fn dismiss_with_no_text_does_not_toast() {
        let (_d, _ui, ctl) = wired();
        ctl.dismiss();
        assert!(captured().is_empty());
    }

    /// A dismissal the drafts folder refuses (its dismissed drafts' folder is a file: no dismissed draft can be made) is
    /// kept for the next show: no "Draft kept" on the icon, and its line waits in the footer. The next show brings the
    /// text back and writes it as the current draft, which the folder takes: the line goes.
    #[test]
    fn a_dismissal_the_folder_refuses_keeps_its_line_and_text_for_the_next_show() {
        let (_d, ui, ctl) = wired();
        let dir = ctl.st.drafts_dir();
        typed(ui.window(), "keep this");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("drafts"), "in the way").unwrap();
        let r = ctl.dismiss();
        assert!(matches!(r.kept, service::Kept::Nowhere(_)), "{r:?}");
        assert!(captured().is_empty(), "not on the icon");
        let c = ctl.compose.borrow();
        assert_eq!((c.line(), c.line_is_error()), (Some("Draft couldn't be saved anywhere · text kept here"), true));
        drop(c);
        ui.set_text("".into()); // the next show must put it back
        ctl.fresh_show();
        assert_eq!(ui.get_text(), "keep this");
        assert!(std::fs::read_to_string(dir.join("draft.md")).unwrap().contains("keep this"));
        assert_eq!(ui.get_toast().as_str(), "");
    }

    /// The drafts folder refuses drafts: a hide would leave the text nowhere, so `release` says no. The text stays in the
    /// editor, under its red line.
    #[test]
    fn release_reports_text_that_couldnt_be_kept_anywhere() {
        let (_d, ui, ctl) = wired();
        ctl.st.refuse_drafts();
        typed(ui.window(), "x");
        assert!(!ctl.release());
        assert_eq!(ui.get_text(), "x");
        let c = ctl.compose.borrow();
        assert!(c.line_is_error(), "{:?}", c.line());
        assert_eq!(c.line(), Some("Draft couldn't be saved anywhere · text kept here"));
        drop(c);
        assert_eq!(ui.get_toast(), "Draft couldn't be saved anywhere · text kept here");
    }

    /// The autosave landed, then the drafts folder went: `release` writes the text again rather than trust that write,
    /// and refuses the hide.
    #[test]
    fn release_writes_again_when_the_folder_went_after_the_last_autosave() {
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "x");
        ctl.compose.borrow_mut().flush_autosave(&ctl.st);
        assert!(ctl.compose.borrow().line().is_none(), "the autosave landed");
        ctl.st.refuse_drafts();
        assert!(!ctl.release());
        assert!(ctl.compose.borrow().line_is_error());
    }

    /// `release` only writes: the text is the current draft now (its autosave hadn't run yet), and the editor, the
    /// compose text and the drafts list are as they were. The dismissal is the hide's, after the panel is gone.
    #[test]
    fn release_writes_the_text_and_leaves_the_editor_as_it_is() {
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "keep me");
        assert!(ctl.release());
        let cur = std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap();
        assert!(cur.contains("keep me"), "{cur:?}");
        assert_eq!((ui.get_text().as_str(), ctl.compose.borrow().text.as_str()), ("keep me", "keep me"));
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty(), "nothing dismissed yet");
        assert!(ctl.compose.borrow().line().is_none());
    }

    /// With a note open, `release` writes the note's text as its draft and never leaves the note: refused, the note
    /// stays on top with its text in the editor and the parked compose text under it.
    #[test]
    fn release_from_a_note_that_cant_be_kept_leaves_it_open() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "parked");
        open(&ctl, &n, true);
        typed(ui.window(), "added");
        ctl.st.refuse_drafts();
        assert!(!ctl.release());
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (3, "added"));
        let c = ctl.compose.borrow();
        assert_eq!((c.line(), c.line_is_error()), (Some("Draft couldn't be saved anywhere · text kept here"), true));
        assert_eq!(c.text, "parked", "the compose text is still the parked one");
    }

    /// An unchanged note on top has nothing of its own to write: `release` writes the parked compose text as the current
    /// draft instead (as `leave` will), so a hide never leaves it only in memory. The note stays open.
    #[test]
    fn release_from_an_unchanged_note_writes_the_parked_text() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "parked");
        open(&ctl, &n, false);
        assert!(ctl.release());
        let cur = std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap();
        assert!(cur.contains("parked") && cur.contains("mode: new") && !cur.contains("note one"), "{cur:?}");
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (3, "note one"));
        assert!(ctl.compose.borrow().line().is_none());
    }

    /// The same with the drafts folder refusing drafts: the parked text would be only in memory after the hide, so
    /// `release` refuses it, with its line.
    #[test]
    fn release_from_an_unchanged_note_refuses_when_the_parked_text_cant_be_kept() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "parked");
        open(&ctl, &n, false);
        ctl.st.refuse_drafts();
        assert!(!ctl.release());
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (3, "note one"));
        let c = ctl.compose.borrow();
        assert_eq!((c.line(), c.line_is_error()), (Some("Draft couldn't be saved anywhere · text kept here"), true));
    }

    /// A note on top: `release` writes the note's text as its append draft, not the parked compose text, and the note
    /// stays open.
    #[test]
    fn release_from_a_note_writes_the_note_text_as_its_draft() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "parked");
        open(&ctl, &n, true);
        typed(ui.window(), "added");
        assert!(ctl.release());
        let cur = std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap();
        assert!(cur.contains("added") && cur.contains("mode: append") && !cur.contains("parked"), "{cur:?}");
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (3, "added"));
    }

    /// The warning for drafts waiting in memory, as the app wires it: `Ctl::sync_waiting` pins it on a `Toaster` over a
    /// switched-off `TraySwitch`. Returns the toaster and what the switch's sink heard.
    fn waiting_icon(ctl: &Ctl) -> (Rc<crate::toast::Toaster>, Rc<RefCell<Vec<bool>>>) {
        let (tray, log) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
        let l = log.clone();
        tray.set_sink(move |on| l.borrow_mut().push(on));
        tray.sync_unattached(&notrino_core::Settings { menu_bar_icon: false, ..Default::default() }, false);
        let t = tray.clone();
        let toaster = Rc::new(crate::toast::Toaster::new(None, Rc::new(move |on| t.hold(on)), None, crate::slint_loop::ui()));
        let pin = toaster.clone();
        ctl.set_waiting_sink(move |line| pin.pin(line));
        (toaster, log)
    }

    /// The dismissed drafts' folder in the drafts folder is a file: no dismissed draft can be made, while the current
    /// draft can still be written. Returns it, to remove later.
    fn block_dismissed_drafts(ctl: &Ctl) -> [PathBuf; 1] {
        let blocks = [ctl.st.drafts_dir().join("drafts")];
        for b in &blocks {
            std::fs::create_dir_all(b.parent().unwrap()).unwrap();
            std::fs::write(b, "in the way").unwrap();
        }
        blocks
    }

    /// The icon's own line: those drafts are only in memory, so a quit or relaunch loses them (the panel's red line for
    /// its own text is "Draft couldn't be saved anywhere · text kept here").
    const WAITING_LINE: &str = "Draft couldn't be saved anywhere · keep Nōtrino open until it's saved";

    /// Drafts waiting in memory (the drafts folder refused them) don't keep the panel up: the panel's own text is kept (here
    /// there is none), so `release` says yes, and the warning goes on the menu-bar icon instead, held on though it is
    /// switched off. The next show has no red line over its empty editor. Once the stores work again, the next draft
    /// write takes the waiting draft and the icon lets go.
    #[test]
    fn drafts_waiting_in_memory_warn_on_the_icon_not_in_the_panel() {
        let (_d, ui, ctl) = wired();
        let (icon, log) = waiting_icon(&ctl);
        let blocks = block_dismissed_drafts(&ctl);
        let u = service::Unsaved { text: "waiting".into(), target: None, mode: notrino_core::drafts::DraftMode::New, base_hash: None };
        ctl.st.unsaved.lock().unwrap().push(u);
        assert!(ctl.release(), "the panel's own text is kept");
        assert_eq!(*log.borrow(), [false, true], "held on");
        assert_eq!(icon.text().as_deref(), Some(WAITING_LINE));
        assert_eq!(ctl.compose.borrow().line(), None, "not in the panel");
        // What `AppHost::hide` does, then the next show.
        ctl.visible.set(false);
        ctl.history.on_hide();
        ctl.nav.on_hide();
        ctl.dismiss();
        ctl.fresh_show();
        assert_eq!((ctl.compose.borrow().line(), ui.get_toast().as_str(), ui.get_toast_error()), (None, "", false));
        assert_eq!((log.borrow().clone(), icon.text().as_deref()), (vec![false, true], Some(WAITING_LINE)), "still waiting");
        for b in &blocks {
            std::fs::remove_file(b).unwrap();
        }
        typed(ui.window(), "y");
        assert!(ctl.release());
        assert!(ctl.st.unsaved.lock().unwrap().is_empty());
        assert_eq!((log.borrow().clone(), icon.text()), (vec![false, true, false], None), "written: the hold ends");
        assert!(service::list_drafts_logic(&ctl.st).unwrap().iter().any(|x| x.text.trim() == "waiting"));
    }

    /// Ruling 23: a note save whose draft the drafts folder refuses (dismissed drafts can't be made). The save goes, but
    /// the note stays with its text and the panel's draft line until it lands; the keep waits in memory, and the icon
    /// warns of it, pinned at once. Once it lands the note has the text: the keep waiting for it is dropped, and the icon
    /// lets go. Once the panel hides, the next show has no line over its empty editor.
    #[test]
    fn a_note_save_whose_draft_is_kept_nowhere_stays_and_warns_on_the_icon_until_it_lands() {
        let (_d, ui, ctl) = wired();
        let (icon, log) = waiting_icon(&ctl);
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "parked text");
        open(&ctl, &n, false);
        typed(ui.window(), "✎");
        block_dismissed_drafts(&ctl);
        ctl.save_note(Resolve::None);
        assert!(queued().is_empty(), "the panel stays");
        assert_eq!(ctl.nav.top_view(), 3, "and the note");
        assert_eq!(ctl.st.unsaved.lock().unwrap().len(), 1);
        assert_eq!((log.borrow().clone(), icon.text().as_deref()), (vec![false, true], Some(WAITING_LINE)));
        assert_eq!(ctl.compose.borrow().line(), Some("Draft couldn't be saved anywhere · text kept here"));
        land(&ctl);
        assert!(std::fs::read_to_string(ctl.st.store.root().join(&n.rel_path)).unwrap().contains('✎'));
        assert!(ctl.st.unsaved.lock().unwrap().is_empty(), "the note has it: nothing waits for it");
        assert_eq!((log.borrow().clone(), icon.text().as_deref()), (vec![false, true, false], None), "the icon lets go");
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        // What `AppHost::hide` does after the save, then the next show.
        ctl.visible.set(false);
        ctl.history.on_hide();
        ctl.nav.on_hide();
        ctl.dismiss();
        ctl.fresh_show();
        assert_eq!((ctl.compose.borrow().line(), ui.get_toast().as_str(), ui.get_toast_error()), (None, "", false));
        // Esc kept the edit's text as its draft (the level still holds the body it opened with), which waits again.
        assert_eq!((log.borrow().clone(), icon.text().as_deref()), (vec![false, true, false, true], Some(WAITING_LINE)), "waiting again");
    }

    /// A pinned line holds the icon on and stays under toasts: each toast shows over it, and it comes back when the toast
    /// ends; only unpinning lets the icon go.
    #[test]
    fn a_pinned_line_outlasts_toasts_and_holds_the_icon() {
        use crate::error::Notice;
        use i_slint_backend_testing::mock_elapsed_time;
        i_slint_backend_testing::init_no_event_loop();
        let (tray, log) = (TraySwitch::new(), Rc::new(RefCell::new(vec![])));
        let l = log.clone();
        tray.set_sink(move |on| l.borrow_mut().push(on));
        tray.sync_unattached(&notrino_core::Settings { menu_bar_icon: false, ..Default::default() }, false);
        let t = tray.clone();
        let toaster = crate::toast::Toaster::new(None, Rc::new(move |on| t.hold(on)), None, crate::slint_loop::ui());
        toaster.pin(Some("waiting"));
        assert_eq!((log.borrow().clone(), toaster.text().as_deref()), (vec![false, true], Some("waiting")));
        toaster.show(&Notice::Degraded("Screenshot failed · the note saves without it".into()));
        assert_eq!(toaster.text().as_deref(), Some("Screenshot failed · the note saves without it"));
        mock_elapsed_time(Duration::from_millis(4100));
        assert_eq!((log.borrow().clone(), toaster.text().as_deref()), (vec![false, true], Some("waiting")), "back under it, still held");
        toaster.show(&Notice::Success("Saved".into()));
        toaster.pin(None);
        assert_eq!((log.borrow().clone(), toaster.text().as_deref()), (vec![false, true], Some("Saved")), "a toast that showed held keeps the icon until it ends");
        mock_elapsed_time(Duration::from_millis(1300));
        assert_eq!((log.borrow().clone(), toaster.text()), (vec![false, true, false], None));
    }

    /// Quit's flush tries the drafts waiting in memory once more: the drafts folder takes them, so they are written.
    #[test]
    fn the_quit_flush_writes_drafts_waiting_in_memory() {
        let (_d, _ui, ctl) = wired();
        let u = service::Unsaved { text: "waiting".into(), target: None, mode: notrino_core::drafts::DraftMode::New, base_hash: None };
        ctl.st.unsaved.lock().unwrap().push(u);
        flush_before_exit(&ctl);
        assert!(ctl.st.unsaved.lock().unwrap().is_empty());
        assert_eq!(service::list_drafts_logic(&ctl.st).unwrap().len(), 1);
    }

    /// The draft writer (started here) writes the 300 ms autosave off the window's thread; where it landed comes back
    /// through the panel's hop: a refusal raises the panel's draft line only once it lands.
    #[test]
    fn a_refused_autosave_reports_its_line_through_the_hop() {
        let (_d, ui, ctl) = wired();
        ctl.st.draft_writer.start(&ctl.st);
        ctl.st.refuse_drafts();
        typed(ui.window(), "hello");
        std::thread::sleep(crate::panel::compose::AUTOSAVE_DELAY);
        ctl.on_tick();
        assert!(ctl.st.draft_writer.flush(Duration::from_millis(1500)));
        assert_eq!(ui.get_toast().as_str(), "", "not until it lands");
        land(&ctl);
        assert_eq!(ui.get_toast().as_str(), "Draft couldn't be saved anywhere · text kept here");
        assert!(ui.get_toast_error());
    }

    /// Quit waits for the draft writer (`flush_before_exit`): an autosave handed just before, its write held a while, is
    /// on disk once it returns.
    #[test]
    fn quit_flushes_the_draft_writer() {
        let (_d, ui, ctl) = wired();
        ctl.st.draft_writer.start(&ctl.st);
        typed(ui.window(), "hello");
        std::thread::sleep(crate::panel::compose::AUTOSAVE_DELAY);
        // The hold goes a little after Quit begins (or after 1 s, should the tick itself wait on it).
        let hold = ctl.st.drafts.hold_writes();
        let (quit, quitting) = std::sync::mpsc::channel::<()>();
        let let_go = std::thread::spawn(move || {
            let _ = quitting.recv_timeout(Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(100));
            drop(hold);
        });
        ctl.on_tick();
        let current = || std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).ok();
        assert_eq!(current(), None, "held");
        quit.send(()).unwrap();
        flush_before_exit(&ctl);
        assert!(current().is_some_and(|c| c.contains("hello")), "{:?}", current());
        let_go.join().unwrap();
    }

    /// Final review (T8 M4): a draft waits in memory as Quit begins, and the draft writer's retry writes it while Quit
    /// waits for the writer (the drafts folder answers again a little after Quit begins, as a newer autosave is handed
    /// and the writer's held write goes on). Quit counts what still waits only once the writer is done: nothing is
    /// logged as lost, and the draft is in the list.
    #[test]
    fn quit_counts_drafts_waiting_in_memory_only_after_the_draft_writer() {
        let (_d, _ui, ctl) = wired_with(|st| st.timeouts.draft = Duration::from_secs(10));
        ctl.st.draft_writer.start(&ctl.st);
        ctl.st.refuse_drafts();
        assert!(!service::keep_draft_logic(&ctl.st, "waiting", None, None, None, now()).safe(), "it waits in memory");
        let hold = ctl.st.drafts.hold_writes();
        assert!(service::hand_draft_logic(&ctl.st, "typing", None, None, None).is_none(), "the writer has it");
        let (st, (quit, quitting)) = (ctl.st.clone(), std::sync::mpsc::channel::<()>());
        let answer = std::thread::spawn(move || {
            let _ = quitting.recv_timeout(Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(300));
            st.allow_drafts();
            service::hand_draft_logic(&st, "typing more", None, None, None);
            drop(hold);
        });
        quit.send(()).unwrap();
        let ((), warned) = crate::logfile::warnings_from(|| flush_before_exit(&ctl));
        answer.join().unwrap();
        assert!(warned.iter().all(|w| !w.contains("lost")), "{warned:?}");
        assert!(ctl.st.unsaved.lock().unwrap().is_empty());
        assert!(drafts(&ctl).iter().any(|x| x.text.trim() == "waiting"), "written");
    }

    /// A wake or a volume mount: the drafts waiting in memory are written, the folder is scanned again, and OCR sweeps
    /// what is still pending (here a screenshot written outside the app, which the scan indexes).
    #[test]
    fn a_wake_writes_drafts_waiting_in_memory_and_sweeps_ocr_again() {
        use notrino_core::image::{encode_png, Frame};
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        st.ocr = Arc::new(crate::capture::fakes::FakeOcr("marigold".into()));
        let st = Arc::new(st);
        assert!(st.ocr_jobs.set(crate::ocrjob::OcrQueue::start(st.clone())).is_ok());
        let u = service::Unsaved { text: "waiting".into(), target: None, mode: notrino_core::drafts::DraftMode::New, base_hash: None };
        st.unsaved.lock().unwrap().push(u);
        let now = chrono::Local::now().fixed_offset();
        let png = encode_png(&Frame { width: 2, height: 2, rgba: vec![9; 16].into() }).unwrap();
        st.store.create("cell stuff", &[notrino_core::store::NewAttachment::Screenshot { png: Arc::new(png), captured: now }], None, now).unwrap();
        after_wake(&st, || {});
        st.ocr_jobs.get().unwrap().settle();
        assert!(st.unsaved.lock().unwrap().is_empty());
        assert!(service::list_drafts_logic(&st).unwrap().iter().any(|x| x.text.trim() == "waiting"));
        assert_eq!(service::search_logic(&st, "marigold", 5).unwrap().len(), 1);
    }

    #[test]
    fn ctl_uses_the_motion_config_it_is_given() {
        i_slint_backend_testing::init_no_event_loop();
        let d = tempfile::tempdir().unwrap();
        let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        let ui = panel();
        let cfg = MotionConfig { scrub_multiplier: 3.0, ..MotionConfig::default() };
        let ctl = Ctl::new(st, &ui, Box::new(FakeSpell), &cfg);
        assert_eq!(ctl.history.config(), cfg, "not the developer's motion.toml");
    }

    #[test]
    fn ctl_applies_the_settings_appearance() {
        i_slint_backend_testing::init_no_event_loop();
        let d = tempfile::tempdir().unwrap();
        let appearance = notrino_core::Appearance { palette: "slate".into(), mode: notrino_core::ThemeMode::Dark, ..Default::default() };
        let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), appearance, ..Default::default() }).unwrap());
        let ui = panel();
        let _ctl = Ctl::new(st, &ui, Box::new(FakeSpell), &MotionConfig::default());
        assert_eq!(ui.global::<crate::Theme>().get_fg(), slint::Color::from_rgb_u8(0xda, 0xdf, 0xe1), "Slate dark text");
    }

    #[test]
    fn apply_settings_sets_the_list_height_everywhere() {
        let (_d, ui, ctl) = wired();
        let mut s = ctl.st.settings.get();
        s.max_list_h = 300;
        s.appearance.palette = "slate".into();
        ctl.theme.set_system_dark(|| true);
        ctl.apply_settings(&s);
        assert_eq!(ui.get_search_want_max(), 334.0); // the 34 px bar + 300
        assert_eq!((ctl.history.config().edge.view_px, ctl.history.config().edge.push_cap_px), (300.0, 300.0));
        assert_eq!(ui.global::<crate::Theme>().get_fg(), crate::theme::color::Rgba::hex("#dadfe1").unwrap().to_slint());
    }

    /// The Recent rows' and a reading note's tag and link colors are the theme's: a system flip or a settings change
    /// hands them the new ones.
    #[test]
    fn a_theme_change_hands_the_rows_its_ink() {
        let (_d, ui, ctl) = wired();
        let launch = ctl.history.ink();
        assert_eq!(launch, ctl.theme.ink(), "the launch theme's");
        assert_eq!(ctl.note.ink(), launch);
        assert!(launch.tags.iter().all(|c| c.starts_with('#')) && launch.link.starts_with('#'), "{launch:?}");
        let dark = ctl.theme.dark();
        ctl.theme.set_system_dark(move || !dark);
        assert!(ctl.refresh_theme(&ui), "the system flipped");
        assert_ne!(ctl.history.ink(), launch);
        assert_eq!(ctl.history.ink(), ctl.theme.ink());
        assert_eq!(ctl.note.ink(), ctl.theme.ink());
        let flipped = ctl.history.ink();
        let mut s = ctl.st.settings.get();
        s.appearance.palette = "slate".into();
        ctl.apply_settings(&s);
        assert_ne!(ctl.history.ink(), flipped, "Slate's");
        assert_eq!(ctl.history.ink(), ctl.theme.ink());
        assert_eq!(ctl.note.ink(), ctl.theme.ink());
    }

    #[test]
    fn ctl_applies_the_launch_settings_over_the_motion_file() {
        i_slint_backend_testing::init_no_event_loop();
        let d = tempfile::tempdir().unwrap();
        let s = notrino_core::Settings { root: d.path().to_path_buf(), max_list_h: 500, scrub_speed: Some(4), appearance: notrino_core::Appearance { reduce_motion: notrino_core::ReduceMotion::On, ..Default::default() }, ..Default::default() };
        let st = Arc::new(AppState::open(s).unwrap());
        let ui = panel();
        let ctl = Ctl::new(st, &ui, Box::new(FakeSpell), &MotionConfig::default());
        let c = ctl.history.config();
        assert_eq!((c.edge.view_px, c.scrub_multiplier, c.views.results_ceiling.as_str()), (500.0, 4.0, "flip-live"));
        assert_eq!(ui.get_search_want_max(), 534.0);
        ctl.history.on_show();
        assert!(ctl.history.reduce_motion(), "Reduce motion: On");
    }

    #[test]
    fn cmd_z_after_cmd_b_restores_the_original_text() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let w = ui.window();
        typed(w, "say hi now");
        ui.invoke_set_selection(4, 6);
        chord(w, &[Key::Control], "b");
        assert_eq!(ui.get_text(), "say **hi** now");
        assert_eq!((ui.get_sel_start(), ui.get_sel_end()), (6, 8), "selection stays on the wrapped word");
        assert_eq!(ctl.compose.borrow().text, "say **hi** now", "the view-model followed the edit");
        chord(w, &[Key::Control], "z");
        assert_eq!(ui.get_text(), "say hi now", "one cmd-z undoes the whole wrap");
        chord(w, &[Key::Control, Key::Shift], "z");
        assert_eq!(ui.get_text(), "say **hi** now", "and one redo brings it back");
        // Typing still works afterwards: cmd was released and pressed again around the insert.
        typed(w, "!");
        assert!(ui.get_text().contains('!'));
    }

    #[test]
    fn bold_button_without_a_selection_inserts_an_empty_pair_and_undoes() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "ab");
        ui.invoke_set_selection(1, 1);
        ctl.wrap("*", false);
        assert_eq!(ui.get_text(), "a**b");
        assert_eq!((ui.get_sel_start(), ui.get_sel_end()), (2, 2), "caret between the markers");
        chord(ui.window(), &[Key::Control], "z");
        assert_eq!(ui.get_text(), "ab");
    }

    /// Text replaced from code (another note, back to compose, a save) takes its squiggles away at once: none waits out
    /// the recheck's delay under text it wasn't measured for. The same text keeps them (no blink).
    #[test]
    fn squiggles_go_at_once_when_the_text_is_replaced() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "Ths is ok");
        ctl.spelling.recompute();
        let bridge = ui.global::<EditorBridge>();
        assert_eq!(bridge.get_segs().row_count(), 1);
        ctl.render_all();
        assert_eq!(bridge.get_segs().row_count(), 1, "the same text keeps its squiggles");
        ctl.compose.borrow_mut().text = "all fine here".into();
        ctl.render_all();
        assert_eq!(bridge.get_segs().row_count(), 0, "the old squiggles went with the old text");
    }

    #[test]
    fn words_in_code_are_never_flagged() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "`Ths` and Ths");
        ctl.spelling.recompute();
        let bridge = ui.global::<EditorBridge>();
        assert_eq!(bridge.get_segs().row_count(), 1);
        assert!(bridge.get_segs().row_data(0).unwrap().x > 30.0, "the bare word, not the one in backticks");
        ui.set_text("```\nThs\n```\nThs".into());
        ctl.spelling.recompute();
        assert_eq!(bridge.get_segs().row_count(), 1);
        assert!(bridge.get_segs().row_data(0).unwrap().y > 30.0, "the fourth line's word");
    }

    #[test]
    fn spelling_off_clears_at_once_and_asks_nothing() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "Ths is ok");
        ctl.spelling.recompute();
        let bridge = ui.global::<EditorBridge>();
        assert_eq!(bridge.get_segs().row_count(), 1);
        let mut s = ctl.st.settings.get();
        s.spell_check = false;
        ctl.apply_settings(&s);
        assert!(!ctl.spelling.enabled());
        assert_eq!(bridge.get_segs().row_count(), 0, "off clears at once");
        let asked = ASKED.with(Cell::get);
        ctl.spelling.recompute();
        typed(ui.window(), "x");
        i_slint_backend_testing::mock_elapsed_time(editor::SPELL_DELAY);
        assert_eq!(bridge.get_segs().row_count(), 0, "off never draws");
        assert_eq!(ASKED.with(Cell::get), asked, "off never asks the checker");
        s.spell_check = true;
        ctl.apply_settings(&s);
        assert_eq!(bridge.get_segs().row_count(), 1, "on checks at once");
    }

    #[test]
    fn a_launch_with_spelling_off_never_checks() {
        use slint::Model;
        let (_d, ui, ctl) = wired_with(|st| st.settings.set(notrino_core::Settings { spell_check: false, ..st.settings.get() }));
        let asked = ASKED.with(Cell::get);
        typed(ui.window(), "Ths is ok");
        ctl.spelling.recompute();
        let bridge = ui.global::<EditorBridge>();
        assert!(!ctl.spelling.enabled());
        assert!(!bridge.get_spell_check());
        assert_eq!(bridge.get_segs().row_count(), 0);
        assert_eq!(ASKED.with(Cell::get), asked, "never asks the checker");
    }

    #[test]
    fn the_menu_item_flips_spelling_through_the_settings_hook() {
        let (_d, ui, ctl) = wired();
        let calls = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
        let c = calls.clone();
        ctl.set_setting_hook(move |id, raw| c.borrow_mut().push((id.into(), raw.into())));
        let bridge = ui.global::<EditorBridge>();
        assert!(bridge.get_spell_check());
        bridge.invoke_toggle_spell_check();
        assert_eq!(*calls.borrow(), [("spell_check".to_string(), "false".to_string())]);
        assert!(bridge.get_spell_check(), "the click alone changes nothing");
        let mut s = ctl.st.settings.get();
        s.spell_check = false;
        ctl.apply_settings(&s);
        assert!(!bridge.get_spell_check());
        bridge.invoke_toggle_spell_check();
        assert_eq!(calls.borrow()[1], ("spell_check".to_string(), "true".to_string()));
    }

    #[test]
    fn right_click_while_off_shows_no_guesses() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "Ths is ok");
        ctl.spelling.recompute();
        let bridge = ui.global::<EditorBridge>();
        let seg = bridge.get_segs().row_data(0).unwrap();
        let mut s = ctl.st.settings.get();
        s.spell_check = false;
        ctl.apply_settings(&s);
        assert!(bridge.invoke_right_click(seg.x + 2.0, 3.0));
        assert_eq!(bridge.get_menu_word(), "");
        assert_eq!(bridge.get_guesses().row_count(), 0);
    }

    #[test]
    fn spelling_off_clears_every_run() {
        let (_d, ui, ctl) = wired();
        open_column_note(&ctl, &ui, "Ths ok\n![s](n.assets/s.png)\nfine Ths\n![s](n.assets/s.png)\nend");
        ctl.spelling.recompute();
        assert!(run_segs(&ui).iter().any(|r| !r.is_empty()));
        let mut s = ctl.st.settings.get();
        s.spell_check = false;
        ctl.apply_settings(&s);
        assert!(run_segs(&ui).iter().all(Vec::is_empty));
    }

    #[test]
    fn squiggles_follow_misspellings_and_a_pick_is_one_undo() {
        use slint::platform::Key;
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let w = ui.window();
        typed(w, "Ths is ok");
        ctl.spelling.recompute();
        let bridge = ui.global::<EditorBridge>();
        assert_eq!(bridge.get_segs().row_count(), 1);
        let seg = bridge.get_segs().row_data(0).unwrap();
        assert!(seg.w > 10.0 && seg.x < 12.0, "the squiggle sits under the first word: {seg:?}");

        // Right click on the word: the flagged menu with guesses; elsewhere: no word.
        assert!(bridge.invoke_right_click(seg.x + 2.0, 3.0));
        assert_eq!(bridge.get_menu_word(), "Ths");
        assert_eq!(bridge.get_guesses().row_count(), 2);
        assert!(bridge.invoke_right_click(200.0, 3.0));
        assert_eq!(bridge.get_menu_word(), "");
        bridge.invoke_right_click(seg.x + 2.0, 3.0);

        bridge.invoke_guess_picked(0);
        assert_eq!(ui.get_text(), "This is ok");
        chord(w, &[Key::Control], "z");
        assert_eq!(ui.get_text(), "Ths is ok", "one cmd-z restores the misspelling");
    }

    #[test]
    fn wrapping_a_tab_is_a_no_op_that_leaves_undo_alone() {
        wrap_refused_for("a\tb");
    }

    #[test]
    fn wrapping_a_cr_is_a_no_op_that_leaves_undo_alone() {
        wrap_refused_for("a\rb");
    }

    /// The editor drops inserted text holding control characters, so wrapping must not even try.
    fn wrap_refused_for(bad: &str) {
        use slint::platform::Key;
        {
            let (_d, ui, ctl) = wired();
            let w = ui.window();
            typed(w, "x ");
            // A paste-like edit the user made: set directly, then one real typed edit after it.
            let sel_text = format!("{bad} end");
            ui.set_text(sel_text.clone().into());
            ui.invoke_set_selection(0, 0);
            typed(w, "Z");
            let before = ui.get_text().to_string();
            assert_eq!(before, format!("Z{sel_text}"));
            ui.invoke_set_selection(1, 4);
            chord(w, &[Key::Control], "b");
            assert_eq!(ui.get_text(), before, "cmd-B on {bad:?} does nothing");
            ctl.wrap("*", false);
            assert_eq!(ui.get_text(), before, "the Aa bar neither");
            chord(w, &[Key::Control], "z");
            assert_eq!(ui.get_text(), sel_text, "cmd-Z undoes only the user's last real edit ({bad:?})");
        }
    }

    #[test]
    fn esc_with_the_menu_open_closes_only_the_menu() {
        use slint::platform::{Key, PointerEventButton};
        use slint::LogicalPosition;
        let (_d, ui, ctl) = wired();
        let esc = Rc::new(Cell::new(0));
        let e = esc.clone();
        ui.on_escape(move || e.set(e.get() + 1));
        let w = ui.window();
        typed(w, "Ths is ok");
        ctl.spelling.recompute();
        // Right-click inside the editor (the card is bottom-anchored in the 640px window).
        let pos = LogicalPosition::new(30.0, 640.0 - ui.get_card_h() + 32.0);
        w.dispatch_event(WindowEvent::PointerMoved { position: pos });
        w.dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Right });
        w.dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Right });
        assert!(ui.get_menu_open(), "the right click opened the menu");
        chord(w, &[], Key::Escape);
        assert!(!ui.get_menu_open(), "Esc closed the menu");
        assert_eq!(esc.get(), 0, "and did not hide the panel");
        chord(w, &[], Key::Escape);
        assert_eq!(esc.get(), 1, "the next Esc hides");
        typed(w, "!");
        assert!(ui.get_text().ends_with('!'), "the editor kept keyboard focus");
    }

    #[test]
    fn closing_the_menu_on_hide_resets_state() {
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "Ths is ok");
        ctl.spelling.recompute();
        ui.global::<EditorBridge>().invoke_right_click(5.0, 3.0);
        ui.invoke_show_spell_menu();
        assert!(ui.get_menu_open());
        ctl.close_menu();
        assert!(!ui.get_menu_open());
        assert_eq!(ui.get_text(), "Ths is ok", "the editor is untouched");
    }

    #[test]
    fn history_rows_render_at_their_y() {
        let (_d, ui, _ctl) = wired();
        let base = ui.get_card_h();
        let row = |i: usize| HRow { kind: 1, y: 24.0 + 26.0 * i as f32, h: 26.0, time: "9:41".into(), text: format!("note {i}").into(), ..Default::default() };
        let head = HRow { kind: 0, y: 0.0, h: 24.0, label: "Today".into(), count: 3, ..Default::default() };
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![head, row(0), row(1), row(2)])));
        ui.set_drawer_h(126.0);
        assert_eq!(ui.get_card_h(), base + 126.0);
        use i_slint_backend_testing::ElementHandle;
        let ys: Vec<f32> = (0..3)
            .map(|i| ElementHandle::find_by_accessible_label(&ui, &format!("note {i}")).next().expect("row rendered").absolute_position().y)
            .collect();
        assert_eq!(ys[1] - ys[0], 26.0);
        assert_eq!(ys[2] - ys[1], 26.0);
        // First note sits 24px (one day header) below the list top, which is the card top.
        let card_top = 640.0 - ui.get_card_h();
        assert_eq!(ys[0], card_top + 24.0);
    }

    /// History tags are 16 px pills centered in their 26 px row, 4 px apart, never squeezed by a long note.
    #[test]
    fn history_tag_pills_sit_centered_in_their_row() {
        use crate::TagRef;
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        let tag = |s: &str, hue: i32| TagRef { text: s.into(), hue, hit: false };
        let tags = vec![tag("#work", 0), tag("#food", 1), tag("#idea", 2)];
        let row = HRow { kind: 1, y: 24.0, h: 26.0, time: "9:41".into(), text: "a long note ".repeat(20).into(),
            tags: slint::ModelRc::new(slint::VecModel::from(tags)), ..Default::default() };
        let head = HRow { kind: 0, y: 0.0, h: 24.0, label: "Today".into(), count: 1, ..Default::default() };
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![head, row])));
        ui.set_drawer_h(126.0);
        let card_top = 640.0 - ui.get_card_h();
        let row_mid = card_top + 24.0 + 13.0;
        let pills: Vec<_> = ElementHandle::find_by_element_type_name(&ui, "TagPill").collect();
        assert_eq!(pills.len(), 3);
        for p in &pills {
            assert_eq!(p.size().height, 16.0);
            assert_eq!(p.absolute_position().y + 8.0, row_mid);
            assert!(p.size().width > 12.0 + 20.0, "pill keeps its label's width: {}", p.size().width);
        }
        for w in pills.windows(2) {
            assert_eq!(w[1].absolute_position().x - (w[0].absolute_position().x + w[0].size().width), 4.0);
        }
        let note = ElementHandle::find_by_accessible_label(&ui, &"a long note ".repeat(20)).next().expect("the row");
        let last = pills.last().unwrap();
        let (pill_end, row_end) = (last.absolute_position().x + last.size().width, note.absolute_position().x + note.size().width);
        assert!(pill_end <= row_end - 8.0, "the last pill ends {pill_end}, inside the row's padding at {row_end}");
    }

    /// A row of `kind` whose plain text is `text` and first line's Markdown `md`, tagged `tags`, as the history hands it
    /// to the window, below one day header; and the drawer open on them.
    fn show_styled(ui: &PanelWindow, kind: crate::panel::history::RowKind, text: &str, md: &str, tags: &[&str]) {
        use crate::panel::history::Row;
        let ink = crate::lines::Ink { tags: std::array::from_fn(|i| format!("#{:02x}4080", 0x20 * i)), link: "#2060c0".into() };
        let row = Row {
            kind,
            key: "n:1".into(),
            y: 24.0,
            h: 26.0,
            time: "9:41".into(),
            text: text.into(),
            md: md.into(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            shot: false,
            picture: false,
            draft_mark: false,
            label: String::new(),
            count: 0,
            selected: false,
        };
        let row = crate::panel::history_ctl::to_hrow(&row, &ink);
        assert!(row.rich, "{md} draws styled");
        let head = HRow { kind: 0, y: 0.0, h: 24.0, label: "Today".into(), count: 1, ..Default::default() };
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![head, row])));
        ui.set_drawer_h(126.0);
    }

    /// `show_styled` for a note row whose plain text is its Markdown.
    fn show_styled_row(ui: &PanelWindow, md: &str, tags: &[&str]) {
        show_styled(ui, crate::panel::history::RowKind::Note, md, md, tags);
    }

    /// The row's `StyledText`.
    fn row_styled_text(ui: &PanelWindow) -> i_slint_backend_testing::ElementHandle {
        use i_slint_backend_testing::ElementHandle;
        let mut all = ElementHandle::find_by_element_type_name(ui, "StyledText");
        let st = all.next().expect("the row's styled text");
        assert!(all.next().is_none(), "one styled text");
        st
    }

    /// A styled row too long for the panel stays one line, as tall as a short one, inside its row.
    #[test]
    fn a_long_styled_row_stays_one_line() {
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        show_styled_row(&ui, "**a short** row", &[]);
        let one_line = row_styled_text(&ui).size().height;
        assert!(one_line > 0.0);
        let long = "**a long** styled `row` with ~~struck~~ and *slanted* words ".repeat(12);
        show_styled_row(&ui, &long, &[]);
        let (st, row) = (row_styled_text(&ui), ElementHandle::find_by_accessible_label(&ui, &long).next().expect("the row"));
        assert_eq!(st.size().height, one_line, "one line");
        assert!(st.size().height <= crate::panel::history::ROW_H as f32);
        let (st_end, row_end) = (st.absolute_position().x + st.size().width, row.absolute_position().x + row.size().width);
        assert!(st_end <= row_end - 8.0, "cut inside the row's padding: {st_end} vs {row_end}");
    }

    /// A row whose whole line fits beside every pill drops the pill of the tag it shows; one too long keeps them all.
    #[test]
    fn a_row_that_fits_shows_only_the_pills_it_needs() {
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        // The pills the row shows (not those it only measures).
        let pills = |ui: &PanelWindow| {
            let end = ElementHandle::find_by_element_id(ui, "NoteRow::end").next().expect("the row's pills");
            let pills = end.query_descendants().match_inherits("TagPill").find_all();
            pills.iter().map(|p| p.accessible_label().unwrap_or_default().to_string()).collect::<Vec<_>>()
        };
        show_styled_row(&ui, "Frame the #art prints", &["art", "work"]);
        assert_eq!(pills(&ui), ["work"]);
        show_styled_row(&ui, &format!("{}the #art prints", "Call the framer about it ".repeat(8)), &["art", "work"]);
        assert_eq!(pills(&ui), ["art", "work"]);
    }

    /// A styled draft row says "unsaved draft:" before its line, as a plain one does; VoiceOver reads its plain text.
    #[test]
    fn a_styled_draft_row_keeps_its_prefix() {
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        show_styled(&ui, crate::panel::history::RowKind::Draft, "unsaved draft: *half* a thought", "*half* a thought", &[]);
        let prefix = ElementHandle::find_by_accessible_label(&ui, "unsaved draft:").next().expect("the prefix");
        let st = row_styled_text(&ui);
        assert_eq!(st.accessible_label().as_deref(), Some("*half* a thought"));
        assert!(prefix.absolute_position().x + prefix.size().width <= st.absolute_position().x, "the prefix comes first");
    }

    /// A press on a row's link (colored text) opens the row's note, as a press anywhere on the row does.
    #[test]
    fn a_click_on_a_rows_link_opens_its_note() {
        let (_d, ui, _ctl) = wired();
        show_styled_row(&ui, "[Slint docs](https://slint.dev) first", &[]);
        let clicked = Rc::new(RefCell::new(Vec::<i32>::new()));
        let c = clicked.clone();
        ui.on_row_clicked(move |i| c.borrow_mut().push(i));
        let st = row_styled_text(&ui);
        let (p, s) = (st.absolute_position(), st.size());
        press(ui.window(), p.x + 12.0, p.y + s.height / 2.0, slint::platform::PointerEventButton::Left);
        assert_eq!(*clicked.borrow(), [1], "the row's click");
    }

    /// A search tag is a 16 px pill that still searches its tag when clicked.
    #[test]
    fn search_tag_pills_are_pills_and_still_click() {
        use crate::{SRow, TagRef};
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        ui.set_view(2);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
        let tags = vec![TagRef { text: "#work".into(), hue: 0, hit: false }];
        let row = SRow { tags: slint::ModelRc::new(slint::VecModel::from(tags)), ..Default::default() };
        ui.set_search_rows(slint::ModelRc::new(slint::VecModel::from(vec![row])));
        ui.set_search_h(60.0);
        ui.set_search_region_h(60.0);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
        let calls = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
        let c = calls.clone();
        ui.on_search_tag_clicked(move |t, add| c.borrow_mut().push((t.to_string(), add)));
        let pill = ElementHandle::find_by_accessible_label(&ui, "Tag #work").next().expect("the tag pill");
        assert_eq!(pill.type_name().as_deref(), Some("TagPill"));
        assert_eq!(pill.size().height, 16.0);
        pill.invoke_accessible_default_action();
        assert_eq!(*calls.borrow(), [("#work".to_string(), false)]);
        calls.borrow_mut().clear();
        let (p, s) = (pill.absolute_position(), pill.size());
        press(ui.window(), p.x + s.width / 2.0, p.y + s.height / 2.0, slint::platform::PointerEventButton::Left);
        assert_eq!(*calls.borrow(), [("#work".to_string(), false)], "a real click on the pill");
    }

    #[test]
    fn search_bar_tracks_the_drawer_rigidly() { bar_tracks_drawer(2, "Search notes"); }

    #[test]
    fn mode_bar_tracks_the_drawer_rigidly() { bar_tracks_drawer(3, "← Back"); }

    fn bar_tracks_drawer(view: i32, label: &str) {
        use i_slint_backend_testing::ElementHandle;
        // Bar y relative to the card top (the window is bottom-anchored, so the card top moves with card-h).
        let y = |ui: &PanelWindow, l: &str| ElementHandle::find_by_accessible_label(ui, l).next().unwrap_or_else(|| panic!("{l} rendered")).absolute_position().y - (640.0 - ui.get_card_h());
        {
            let (_d, ui, _ctl) = wired();
            ui.set_view(view);
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
            let before = y(&ui, label);
            // No time passes: the bar moves with the drawer at once, not as a lagging follower.
            ui.set_drawer_h(100.0);
            assert_eq!(y(&ui, label) - before, 100.0, "{label} follows drawer-h exactly");
            ui.set_drawer_h(37.0);
            assert_eq!(y(&ui, label) - before, 37.0, "{label} follows drawer-h exactly");
        }
    }

    /// The default places the mark in the corner, like a title-bar icon, and it stays there with the drawer open (and in
    /// every other view); "footer" takes it out of the corner.
    #[test]
    fn mark_corner_is_the_default_and_stays_with_the_drawer() {
        use i_slint_backend_testing::ElementHandle;
        for view in [0, 1, 2, 3] {
            let (_d, ui, ctl) = wired();
            assert_eq!(ctl.st.settings.get().mark_place, notrino_core::MarkPlace::Corner);
            assert!(!ui.get_mark_footer());
            ui.set_view(view);
            if view == 1 { ui.set_drawer_h(126.0); }
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
            let m = mark(&ui);
            let (mp, ms) = (m.absolute_position(), m.size());
            let c = ElementHandle::find_by_element_type_name(&ui, "ComposeCard").next().expect("the card");
            let (cp, cs) = (c.absolute_position(), c.size());
            assert!(m.computed_opacity() > 0.0, "view {view}");
            assert!((ms.height - 16.0).abs() < 0.01 && (ms.width - 16.0 * 62.0 / 72.0).abs() < 0.01, "size");
            let right = mp.x - cp.x + ms.width;
            let want = cs.width - 14.0 + ms.width * 3.8 / 62.0;
            assert!((right - want).abs() < 0.01, "view {view}: right edge {right} vs {want}");
            let cy = mp.y - cp.y + ms.height / 2.0;
            assert!((cy - (13.0 + 16.0 / 144.0)).abs() < 0.01, "view {view}: center y {cy}");
            assert!(ElementHandle::find_by_element_id(&ui, "ComposeCard::footer-mark").next().is_none(), "view {view}: not at the footer");
        }
    }

    /// The faint N sits at the center of the footer row and stays with the drawer open; it never covers a footer button.
    #[test]
    fn mark_sits_at_the_footer_center_and_stays_with_the_drawer() {
        use i_slint_backend_testing::ElementHandle;
        for view in [0, 1, 2, 3] {
            let (_d, ui, ctl) = wired();
            let mut st = ctl.st.settings.get();
            st.mark_place = notrino_core::MarkPlace::Footer;
            ctl.apply_settings(&st);
            ui.set_view(view);
            if view == 1 { ui.set_drawer_h(126.0); }
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
            assert!(ElementHandle::find_by_element_id(&ui, "ComposeCard::mark").next().is_none(), "view {view}: not also in the corner");
            let mark = ElementHandle::find_by_element_id(&ui, "ComposeCard::footer-mark").next().expect("the mark is rendered");
            let footer = ElementHandle::find_by_element_id(&ui, "ComposeCard::footer").next().expect("the footer");
            assert!(mark.computed_opacity() > 0.0, "view {view}: the mark shows");
            let (mp, ms) = (mark.absolute_position(), mark.size());
            let (fp, fs) = (footer.absolute_position(), footer.size());
            // The card spans the window's width; the footer is the card less its padding on both sides.
            assert!((mp.x + ms.width / 2.0 - (fp.x + fs.width / 2.0)).abs() < 0.5, "view {view}: centered in x");
            // The buttons start `padding-top` (6px) below the footer's top.
            assert!((mp.y + ms.height / 2.0 - (fp.y + 6.0 + (fs.height - 6.0) / 2.0)).abs() < 1.0, "view {view}: on the buttons' center y");
            assert_eq!(ms.height, 16.0);
            let btns: Vec<_> = ElementHandle::find_by_element_type_name(&ui, "Btn").collect();
            assert!(btns.len() >= 4, "the footer buttons are found");
            for b in btns {
                let (bp, bs) = (b.absolute_position(), b.size());
                let apart = bp.x + bs.width <= mp.x || mp.x + ms.width <= bp.x || bp.y + bs.height <= mp.y || mp.y + ms.height <= bp.y;
                assert!(apart, "view {view}: the mark overlaps a button at {bp:?} {bs:?}");
            }
        }
    }

    #[test]
    fn sticky_header_stays_at_the_viewport_top_while_the_drawer_opens() {
        let (_d, ui, _ctl) = wired();
        ui.set_list_view_h(300.0);
        ui.set_sticky_label("Nov 4".into());
        use i_slint_backend_testing::ElementHandle;
        let sticky_y = |ui: &PanelWindow| ElementHandle::find_by_accessible_label(ui, "Nov 4").next().map(|e| e.absolute_position().y);
        // Half open: the drawer reveals the viewport's lower half; the header stays at the viewport top, clipped away.
        ui.set_drawer_h(150.0);
        assert_eq!(sticky_y(&ui), None, "not carried on the drawer's moving edge");
        // Fully open: at the drawer's top.
        ui.set_drawer_h(300.0);
        let drawer_top = 640.0 - ui.get_card_h();
        assert_eq!(sticky_y(&ui), Some(drawer_top));
    }

    /// A see-through sync that finds the app busy (an input being handled) queues one retry for the next turn of the
    /// event loop, never more than one waiting, so the blur's frame isn't left stale until an unrelated render.
    #[test]
    fn a_see_through_sync_while_the_app_is_busy_is_retried_once() {
        use i_slint_backend_testing::mock_elapsed_time;
        i_slint_backend_testing::init_no_event_loop();
        let queued = || SEE_THROUGH_RETRY.with(Cell::get);
        sync_see_through_now();
        assert!(!queued(), "no app yet: nothing to sync, nothing to retry");
        APP.with(|a| {
            let _busy = a.borrow_mut();
            sync_see_through_now();
            assert!(queued(), "queued while busy");
            sync_see_through_now();
        });
        mock_elapsed_time(Duration::from_millis(1));
        assert!(!queued(), "the retry ran on the next turn, with the app free");
    }

    /// The host's backdrop from the theme as it applied: a blur below 100 that takes the palette's polarity (not the
    /// mode's), none at 100 or under Reduce transparency. `PanelHost` has no test fake, so this tests the decision
    /// `AppHost::sync_backdrop` hands the host; the call sites are reviewed.
    #[test]
    fn backdrop_is_blur_below_100_only() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = panel();
        let at = |a: notrino_core::Appearance, system_dark: bool, reduce: bool| {
            let t = ThemeCtl::new(a);
            t.set_system_dark(move || system_dark);
            t.set_reduce_transparency(move || reduce);
            t.refresh(&ui);
            backdrop_for(t.opacity(), t.dark())
        };
        let with = |opacity: u8| notrino_core::Appearance { opacity, ..Default::default() };
        assert_eq!(at(with(100), true, false), Backdrop::None);
        assert_eq!(at(with(100), false, false), Backdrop::None);
        assert_eq!(at(with(70), true, false), Backdrop::Blur { dark: true });
        assert_eq!(at(with(70), false, false), Backdrop::Blur { dark: false });
        assert_eq!(at(with(50), true, false), Backdrop::Blur { dark: true }, "the slider's floor");
        assert_eq!(at(with(70), true, true), Backdrop::None, "Reduce transparency");
        assert_eq!(at(with(70), false, true), Backdrop::None, "Reduce transparency");
        // A dark Background in the Light set draws dark: the blur follows the palette, not the mode.
        let mut a = notrino_core::Appearance { opacity: 70, mode: notrino_core::ThemeMode::Light, ..Default::default() };
        a.active_mut().light.bg = Some("#1a1b1b".into());
        assert_eq!(at(a, false, false), Backdrop::Blur { dark: true });
    }

    #[test]
    fn rows_are_not_drawn_under_the_pinned_header() {
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        ui.set_list_view_h(300.0);
        ui.set_drawer_h(300.0);
        let top = |ui: &PanelWindow, find: &str| ElementHandle::find_by_element_id(ui, "HistoryList::rows-view").next().map(|e| e.absolute_position().y).unwrap_or_else(|| panic!("{find}"));
        let list_top = top(&ui, "no sticky");
        assert_eq!(list_top, 640.0 - ui.get_card_h(), "without a sticky label the viewport starts at the list's top");
        ui.set_sticky_label("Nov 4".into());
        let header = ElementHandle::find_by_accessible_label(&ui, "Nov 4").next().expect("header");
        let header_bottom = header.absolute_position().y + header.size().height;
        assert_eq!(top(&ui, "sticky"), header_bottom);
    }

    #[test]
    fn the_day_label_prints_on_as_the_drawer_seats() {
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        ui.set_list_view_h(300.0);
        ui.set_sticky_label("Nov 4".into());
        ui.set_label_print(6.0);
        ui.set_drawer_h(300.0);
        // Found once, seated: a partly open drawer clips the header away, and a query would skip it.
        let band = ElementHandle::find_by_accessible_label(&ui, "Nov 4").next().expect("the pinned header");
        let text = ElementHandle::find_by_element_id(&ui, "HistoryList::sticky-text").next().expect("its label");
        let at = |h: f32| {
            ui.set_drawer_h(h);
            (band.computed_opacity(), text.computed_opacity())
        };
        assert_eq!(at(300.0), (1.0, 1.0), "seated: as today");
        assert_eq!(at(297.0), (0.875, 0.4375), "3 px to go: the band 1 - 3/24, the label half of that");
        let (b, t) = at(290.0);
        assert!((b - 0.5833).abs() < 0.001 && t == 0.0, "10 px to go: the band {b}, the label {t}");
        assert_eq!(at(270.0).0, 0.0, "30 px to go: no band");
        ui.set_label_print(0.0);
        assert_eq!(at(290.0), (1.0, 1.0), "0: always shown, as before");
    }

    #[test]
    fn no_notes_yet_is_uncovered_not_carried() {
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, _ctl) = wired();
        ui.set_empty_history(true);
        ui.set_list_view_h(50.0);
        for drawer_h in [20.0, 50.0] {
            ui.set_drawer_h(drawer_h);
            let e = ElementHandle::find_by_accessible_label(&ui, "No notes yet").next().expect("the empty label");
            let card_top = 640.0 - ui.get_card_h();
            assert_eq!(e.size().height, 50.0, "the full viewport at drawer_h {drawer_h}");
            assert_eq!(e.absolute_position().y + 50.0, card_top + drawer_h, "bottom-anchored on compose at drawer_h {drawer_h}");
        }
    }

    #[test]
    fn history_button_enabled_and_fires() {
        use slint::platform::PointerEventButton;
        let (_d, ui, _ctl) = wired();
        let n = Rc::new(Cell::new(0));
        let c = n.clone();
        ui.on_history_clicked(move || c.set(c.get() + 1));
        // Second footer button: card padding 10 + search button 36 + spacing 6.
        let pos = slint::LogicalPosition::new(70.0, 640.0 - 10.0 - 14.0);
        let w = ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position: pos });
        w.dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Left });
        w.dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Left });
        assert_eq!(n.get(), 1);
    }

    fn seed_draft(ctl: &Ctl, text: &str) {
        assert!(service::dismiss_logic(&ctl.st, Some(text), None, None, None, None, &[], chrono::Local::now().fixed_offset()).entry.is_some());
    }

    #[test]
    fn enter_on_draft_row_restores_into_empty_editor() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_draft(&ctl, "my draft");
        ctl.history.on_show();
        let w = ui.window();
        chord(w, &[Key::Alt], Key::UpArrow);
        assert!(ctl.history.is_open());
        assert_eq!(ctl.history.snapshot().selected_text.as_deref(), Some("unsaved draft: my draft"), "the newest row is the draft");
        chord(w, &[], Key::Return);
        assert_eq!(ui.get_text(), "my draft", "the draft went into the editor");
        assert!(!ctl.history.is_open(), "and the drawer closed");
        assert!(!ui.get_text().contains('\n'), "Enter did not also type a newline");
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty(), "the draft was taken");
    }

    #[test]
    fn enter_on_a_draft_row_keeps_a_busy_editor_and_the_drawer() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_draft(&ctl, "my draft");
        ctl.history.on_show();
        let w = ui.window();
        typed(w, "mine");
        chord(w, &[Key::Alt], Key::UpArrow);
        assert!(ctl.history.is_open());
        chord(w, &[], Key::Return);
        assert_eq!(ui.get_text(), "mine", "nothing was overwritten");
        assert!(ctl.history.is_open());
        assert_eq!(service::list_drafts_logic(&ctl.st).unwrap().len(), 1, "the draft is still there");
        assert_eq!(ctl.compose.borrow().line(), Some("Editor isn't empty · clear it to restore"));
    }

    /// Saves `text` as a new note made five seconds ago, indexed; its row in Recent.
    pub(crate) fn seed_note(ctl: &Ctl, text: &str) -> service::NoteSummaryDto {
        let r = service::save_logic(&ctl.st, text, None, false, &[], chrono::Local::now().fixed_offset() - chrono::Duration::seconds(5)).unwrap();
        service::index_saved(&ctl.st, &r.rel);
        service::recent_logic(&ctl.st, None, 5).unwrap().remove(0)
    }

    /// Opens the note `n` in the panel: appended to when `append`, else edited. An edit's read lands at once on a test
    /// rig's inline worker; on a worker of its own, it lands here (`land`).
    pub(crate) fn open(ctl: &Ctl, n: &service::NoteSummaryDto, append: bool) {
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        assert!(ctl.nav.open_note(t, n.first_line.clone(), Some(n.created.clone()), append));
        if ctl.nav.top_view() != 3 {
            land(ctl);
        }
    }

    /// Opens a note whose body has a picture beside it: the note view shows it as a column, editing (it opened read
    /// formatted: a click below its last line starts editing, the keyboard at its end). Returns the body.
    pub(crate) fn open_column_note(ctl: &Ctl, ui: &PanelWindow, body: &str) -> String {
        open_column_note_of(ctl, ui, body, (40, 20))
    }

    /// As `open_column_note`, the picture `size` px.
    fn open_column_note_of(ctl: &Ctl, ui: &PanelWindow, body: &str, size: (u32, u32)) -> String {
        read_column_note(ctl, ui, body, size);
        ui.invoke_reading_line_clicked(-1); // a click in the formatted note: editing starts
        let _ = ui.get_column_content_h(); // lays the column out
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        ui.get_text().to_string()
    }

    /// Opens a note whose body has a picture (`size` px, at `n.assets/s.png`) beside it, as from the list: the note
    /// view shows it as a column, under the formatted note when it has text to read.
    fn read_column_note(ctl: &Ctl, ui: &PanelWindow, body: &str, size: (u32, u32)) {
        let n = seed_note(ctl, body);
        let dir = ctl.st.store.root().join(&n.rel_path).parent().unwrap().join("n.assets");
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbaImage::from_pixel(size.0, size.1, image::Rgba([90, 120, 150, 255])).save(dir.join("s.png")).unwrap();
        open(ctl, &n, false);
        assert!(ui.get_column_mode());
    }

    /// The note view's wanted height once `body` is open (an editor note, or a column when it has a picture).
    fn want_of(ctl: &Ctl, ui: &PanelWindow, body: &str, column: bool) -> f32 {
        if column {
            open_column_note_of(ctl, ui, body, (40, 20));
        } else {
            let n = seed_note(ctl, body);
            open(ctl, &n, false);
        }
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        ui.get_base_want()
    }

    fn tall_column() -> String {
        format!("top\n![s](n.assets/s.png)\n{}end", "line\n".repeat(60))
    }

    #[test]
    fn a_note_with_pictures_grows_to_the_max_list_height() {
        let (_d, ui, ctl) = wired();
        let mut s = ctl.st.settings.get();
        s.max_list_h = 420;
        ctl.apply_settings(&s);
        assert_eq!(ui.global::<crate::Theme>().get_column_max(), 420.0);
        let plain = want_of(&ctl, &ui, &"line\n".repeat(60), false);
        let column = want_of(&ctl, &ui, &tall_column(), true);
        assert_eq!(column - plain, 420.0 - 320.0, "the column reaches 420 where text stops at 320");
    }

    #[test]
    fn a_note_without_pictures_still_stops_at_editor_max() {
        let (_d, ui, ctl) = wired();
        let mut s = ctl.st.settings.get();
        s.max_list_h = 800;
        ctl.apply_settings(&s);
        let short = want_of(&ctl, &ui, "short", false);
        let tall = want_of(&ctl, &ui, &"line\n".repeat(60), false);
        assert_eq!(tall - short, 320.0 - 167.0, "320, whatever the setting");
    }

    #[test]
    fn the_picture_cap_follows_the_setting() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let mut s = ctl.st.settings.get();
        s.max_list_h = 600;
        ctl.apply_settings(&s);
        open_column_note_of(&ctl, &ui, "a\n![s](n.assets/s.png)\nb", (100, 1000));
        let h = ui.get_pieces().iter().find(|p| p.w > 0.0).map(|p| p.h).expect("a picture row");
        assert_eq!(h, 450.0, "0.75 of 600");
    }

    #[test]
    fn a_small_max_list_height_never_makes_a_picture_note_shorter_than_a_text_note() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let mut s = ctl.st.settings.get();
        s.max_list_h = 200;
        ctl.apply_settings(&s);
        let plain = want_of(&ctl, &ui, &"line\n".repeat(60), false);
        let column = want_of(&ctl, &ui, &tall_column(), true);
        assert_eq!(column, plain, "a tall column still reaches 320");
        open_column_note_of(&ctl, &ui, "a\n![s](n.assets/s.png)\nb", (100, 1000));
        let h = ui.get_pieces().iter().find(|p| p.w > 0.0).map(|p| p.h).expect("a picture row");
        assert_eq!(h, 240.0, "0.75 of 320");
    }

    /// Lets the column lay out and runs the `changed` handlers (a run taking the keyboard, a run's menu showing).
    fn settle(ui: &PanelWindow) {
        let _ = ui.get_column_content_h();
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
    }

    /// The keyboard to run `i` of the column on show, its caret at byte `at`.
    pub(crate) fn focus_run(ui: &PanelWindow, i: i32, at: i32) {
        ui.invoke_focus_run(i, at);
        settle(ui);
    }

    /// Where the text of the run right under the column's first picture starts, in the window: a run's view starts
    /// where the picture's block ends, and its text sits 6 px in and 4 px down.
    fn under_the_picture(ui: &PanelWindow) -> (f32, f32) {
        let block = i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "PictureBlock").next().expect("the picture");
        (block.absolute_position().x + 6.0, block.absolute_position().y + block.size().height + 4.0)
    }

    fn right_click_at(ui: &PanelWindow, (x, y): (f32, f32)) {
        use slint::platform::PointerEventButton;
        let (w, at) = (ui.window(), slint::LogicalPosition::new(x, y));
        w.dispatch_event(WindowEvent::PointerMoved { position: at });
        w.dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Right });
        w.dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Right });
        settle(ui);
    }

    /// Clicks `label` in the spelling menu a right click at `at` opened. The menu opens at the click, kept inside the
    /// 640 x 640 window (`EditorView::show-menu`); its rows sit in it.
    fn click_spelling_item(ui: &PanelWindow, at: (f32, f32), label: &str) {
        let menu = (at.0.clamp(4.0, 640.0 - 190.0 - 4.0), at.1.clamp(4.0, 640.0 - ui.get_spell_menu_h() - 4.0));
        let item = element(ui, label);
        let (p, size) = (item.absolute_position(), item.size());
        click(ui, menu.0 + p.x + size.width / 2.0, menu.1 + p.y + size.height / 2.0);
        settle(ui);
    }

    /// Each row's squiggles (a picture's are always none).
    fn run_segs(ui: &PanelWindow) -> Vec<Vec<crate::Seg>> {
        use slint::Model;
        ui.get_pieces().iter().map(|p| p.segs.iter().collect()).collect()
    }

    #[test]
    fn misspellings_are_marked_in_each_run() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let w = ui.window();
        // The single editor's squiggle under the same line, to compare with.
        typed(w, "fine Ths");
        ctl.spelling.recompute();
        let single = ui.global::<EditorBridge>().get_segs().row_data(0).expect("the single editor marks it");
        let body = open_column_note(&ctl, &ui, "Ths ok\n![s](n.assets/s.png)\nfine Ths\n![s](n.assets/s.png)\nend");
        ctl.spelling.recompute();
        let counts = || run_segs(&ui).iter().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(counts(), [1, 0, 1, 0, 0], "the runs with a misspelling, and only those");
        assert_eq!(run_segs(&ui)[2], [single], "measured in the run as the single editor measures it");
        assert_eq!(ui.global::<EditorBridge>().get_segs().row_count(), 0, "the hidden editor draws none");
        // Typing just after a flagged word drops its squiggle until the recheck; the other run keeps its own.
        focus_run(&ui, 2, 8);
        typed(w, "x");
        assert_eq!(counts(), [1, 0, 0, 0, 0]);
        i_slint_backend_testing::mock_elapsed_time(editor::SPELL_DELAY);
        assert_eq!(counts(), [1, 0, 1, 0, 0], "the recheck marks it again");
        // The squiggles landing in the run's row leave its caret where it was.
        typed(w, "y");
        assert_eq!(ui.get_text(), body.replacen("fine Ths", "fine Thsxy", 1));
    }

    /// The `#` popup sits under the caret's line (18 px) with a 4 px gap, or over it with the same gap; its left edge is
    /// at the caret, after `#wo` and a few characters before it (`left` is where the line's text starts).
    fn assert_popup_at(ui: &PanelWindow, (left, top): (f32, f32)) {
        let popup = element(ui, "Tag suggestions");
        let (x, y, h) = (popup.absolute_position().x, popup.absolute_position().y, popup.size().height);
        assert!((y - (top + 22.0)).abs() < 0.5 || (y + h - (top - 4.0)).abs() < 0.5, "popup {y}..{} for a caret line at {top}", y + h);
        assert!(x > left + 20.0 && x < left + 80.0, "at the caret: {x}; the line's text starts at {left}");
    }

    // macOS only: the popup's place assumes the 18 px caret line of macOS's system font.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_tag_popup_opens_at_the_focused_runs_caret() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        focus_run(&ui, 2, 1);
        typed(ui.window(), " #wo");
        assert!(ui.get_tag_popup_open(), "a #word in a run opens it");
        assert_eq!(tag_labels(&ui), ["#work"]);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000)); // the fade-in
        assert_popup_at(&ui, under_the_picture(&ui));
        // A column taller than its view, scrolled to keep the caret on its last line in view.
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        let body = tall_column();
        open_column_note(&ctl, &ui, &body);
        focus_run(&ui, 2, (body.len() - "top\n![s](n.assets/s.png)\n".len()) as i32);
        typed(ui.window(), " #wo");
        settle(&ui);
        assert!(ui.get_tag_popup_open());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
        let run = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "EditorView").last().expect("the run under the picture");
        // The top of the run's last line (of 61: sixty `line`s and `end #wo`), its text 4 px into its view.
        let line_h = (run.size().height - 8.0) / 61.0;
        let last_line = run.absolute_position().y + 4.0 + 60.0 * line_h;
        assert!(last_line < 640.0, "scrolled into view: {last_line}");
        assert_popup_at(&ui, (run.absolute_position().x + 6.0, last_line));
    }

    #[test]
    fn accepting_a_tag_edits_the_focused_run_and_undoes_in_one_step() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        ctl.note.column().set_now(Instant::now()); // typing coalesces whatever the machine's speed
        let w = ui.window();
        focus_run(&ui, 2, 1);
        typed(w, " #wo");
        chord(w, &[], Key::Return);
        settle(&ui);
        assert_eq!(ui.get_text(), format!("{body} #work"), "no trailing space, no newline");
        assert!(!ui.get_tag_popup_open(), "closes after accepting");
        assert_eq!((ui.get_focused_run(), ui.get_run_caret()), (2, 7), "the caret after the tag");
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), format!("{body} #wo"), "one ⌘Z takes back the whole tag");
        assert!(!ui.get_tag_popup_open(), "undo does not reopen it");
        chord(w, &[Key::Control, Key::Shift], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), format!("{body} #work"));
        typed(w, "!");
        assert_eq!(ui.get_text(), format!("{body} #work!"), "the keys still go to the run, after the tag");
    }

    #[test]
    fn bold_wraps_the_selection_in_the_focused_run() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nsay hi now");
        ctl.note.column().set_now(Instant::now());
        let w = ui.window();
        focus_run(&ui, 2, 4);
        chord(w, &[Key::Shift], Key::RightArrow);
        chord(w, &[Key::Shift], Key::RightArrow);
        chord(w, &[Key::Control], "b");
        settle(&ui);
        let bold = body.replace("say hi now", "say **hi** now");
        assert_eq!(ui.get_text(), bold);
        typed(w, "X");
        assert_eq!(ui.get_text(), body.replace("say hi now", "say **X** now"), "the selection stays on the wrapped word");
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), bold);
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), body, "one ⌘Z takes back the whole wrap");
        // The Aa bar's italic with no selection: an empty pair, the caret between its markers.
        focus_run(&ui, 0, 1);
        ctl.wrap("*", false);
        settle(&ui);
        typed(w, "x");
        assert_eq!(ui.get_text(), body.replacen("a\n", "a*x*\n", 1));
        assert!(ui.get_can_save(), "the note view's edit path ran");
    }

    #[test]
    fn the_link_picker_inserts_a_link_in_the_focused_run_as_one_undo_step() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        ctl.note.column().set_now(Instant::now());
        let w = ui.window();
        focus_run(&ui, 2, 1);
        typed(w, " [[gc");
        assert!(ui.get_tag_popup_open() && ui.get_tag_popup_wide(), "a [[ in a run opens the link picker");
        assert_eq!(tag_labels(&ui), ["GC windows"]);
        chord(w, &[], Key::Return);
        settle(&ui);
        let text = ui.get_text().to_string();
        let link = text.strip_prefix(&format!("{body} ")).expect("the link follows the run's text");
        assert!(link.starts_with("[GC windows](") && link.ends_with("0942-gc-windows.md)"), "{link}");
        assert!(!ui.get_tag_popup_open());
        assert_eq!(ui.get_run_caret() as usize, "b ".len() + link.len(), "the caret after it");
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), format!("{body} [[gc"), "one ⌘Z takes back the whole link");
    }

    #[test]
    fn a_runs_spelling_menu_picks_a_guess_in_that_run_as_one_undo_step() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nfine Ths");
        let w = ui.window();
        focus_run(&ui, 0, 1); // the keyboard in another run
        ctl.spelling.recompute();
        let seg = run_segs(&ui)[2].first().cloned().expect("run 2's squiggle");
        let (left, top) = under_the_picture(&ui);
        let at = (left + seg.x + 2.0, top + 5.0);
        right_click_at(&ui, at);
        assert!(ui.get_menu_open(), "the right click opened the run's menu");
        assert_eq!(ui.get_focused_run(), 2, "and gave the run the keyboard");
        assert_eq!(ui.global::<EditorBridge>().get_menu_word(), "Ths");
        click_spelling_item(&ui, at, "This");
        assert_eq!(ui.get_text(), body.replace("fine Ths", "fine This"));
        assert!(!ui.get_menu_open(), "the click closed the menu");
        typed(w, "!");
        assert_eq!(ui.get_text(), body.replace("fine Ths", "fine This!"), "the keyboard went to the run, after the guess");
        chord(w, &[Key::Control], "z");
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), body, "the typing, then the pick: one step each");
    }

    #[test]
    fn esc_closes_a_runs_spelling_menu_and_the_note_stays() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        focus_run(&ui, 2, 1);
        let (left, top) = under_the_picture(&ui);
        right_click_at(&ui, (left + 2.0, top + 5.0));
        assert!(ui.get_menu_open(), "the right click opened the run's menu");
        assert!(has(&ui, "Select All"), "with the edit commands");
        chord(ui.window(), &[], Key::Escape);
        settle(&ui);
        assert!(!ui.get_menu_open(), "Esc closed the menu");
        assert!(ui.get_column_mode() && ctl.nav.top_view() == 3, "and only the menu: the note is still open");
        typed(ui.window(), "!");
        assert_eq!(ui.get_text(), format!("{body}!"), "the keys still go to the run");
        // A hide closes it too.
        right_click_at(&ui, (left + 2.0, top + 5.0));
        assert!(ui.get_menu_open());
        ctl.close_menu();
        settle(&ui);
        assert!(!ui.get_menu_open());
    }

    #[test]
    fn cmd_z_brings_back_a_notes_only_picture_once_its_text_is_empty() {
        use slint::platform::Key;
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "![s](n.assets/s.png)");
        let w = ui.window();
        focus_run(&ui, 1, 0); // the view's run after the picture
        chord(w, &[], Key::Backspace);
        settle(&ui);
        chord(w, &[], Key::Backspace);
        settle(&ui);
        assert_eq!(ui.get_text(), "", "the picture's line went: the note's text is empty");
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), body, "⌘Z brought it back");
        assert_eq!(ui.get_pieces().row_data(0).map(|p| p.kind), Some(1), "a picture again");
    }

    #[test]
    fn cmd_z_in_an_emptied_note_takes_back_the_edit() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "hello");
        open(&ctl, &n, false);
        assert!(!ui.get_column_mode(), "the single editor");
        let w = ui.window();
        ui.invoke_reading_line_clicked(-1); // a click in the formatted note: editing starts
        ui.invoke_set_selection(0, 5);
        chord(w, &[], Key::Backspace);
        assert_eq!(ui.get_text(), "");
        chord(w, &[Key::Control], "z");
        assert_eq!(ui.get_text(), "hello", "⌘Z took back the edit, rather than asking for a draft");
    }

    #[test]
    fn a_spelling_pick_after_a_crlf_paste_replaces_the_word_it_names() {
        use slint::platform::Key;
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let w = ui.window();
        // The clipboard takes CRLF text: copied from the compose editor, which holds it as set.
        let pasted = "x\r\ny Ths ok";
        ui.set_text(pasted.into());
        ui.invoke_set_selection(0, pasted.len() as i32);
        chord(w, &[Key::Control], "c");
        let body = open_column_note(&ctl, &ui, "a\r\n![s](n.assets/s.png)\r\nb");
        assert_eq!(body, "a\r\n![s](n.assets/s.png)\r\nb", "a CRLF note");
        focus_run(&ui, 0, 1);
        chord(w, &[Key::Control], "v");
        settle(&ui);
        let run0 = "ax\ny Ths ok";
        assert_eq!(ui.get_pieces().row_data(0).unwrap().text, run0, "the run shows the column's text, its breaks \\n");
        assert_eq!((ui.get_focused_run(), ui.get_run_caret() as usize), (0, run0.len()), "the caret after the paste");
        ctl.spelling.recompute();
        let seg = run_segs(&ui)[0].first().cloned().expect("the squiggle under Ths");
        let bridge = ui.global::<EditorBridge>();
        assert!(bridge.invoke_run_right_click(0, seg.x + 2.0, seg.y - 5.0));
        assert_eq!(bridge.get_menu_word(), "Ths");
        bridge.invoke_guess_picked(0);
        settle(&ui);
        assert_eq!(ui.get_pieces().row_data(0).unwrap().text, "ax\ny This ok");
        assert_eq!(ui.get_text(), "ax\r\ny This ok\r\n![s](n.assets/s.png)\r\nb");
    }

    #[test]
    fn a_right_click_in_a_later_run_while_a_link_is_edited_acts_on_that_run() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb\n![s](n.assets/s.png)\nfine Ths");
        // Edit Link on the first picture: its line is text in run 0, the caret on it.
        assert!(ctl.note.column().edit_link(&ui, 1));
        settle(&ui);
        assert_eq!(ui.get_pieces().row_count(), 3);
        ctl.spelling.recompute();
        let seg = run_segs(&ui)[2].first().cloned().expect("run 2's squiggle");
        let (left, top) = under_the_picture(&ui);
        let at = (left + seg.x + 2.0, top + 5.0);
        right_click_at(&ui, at);
        assert!(ui.get_menu_open(), "the right click opened the run's menu");
        assert_eq!(ui.global::<EditorBridge>().get_menu_word(), "Ths", "for the word clicked");
        click_spelling_item(&ui, at, "This");
        assert_eq!(ui.get_text(), body.replace("fine Ths", "fine This"), "the pick lands in the run clicked");
        assert_eq!(ui.get_pieces().row_count(), 5, "and the line left behind is a picture again");
    }

    #[test]
    fn an_undo_in_a_column_refreshes_or_closes_an_open_tag_popup() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        let (column, t) = (ctl.note.column(), Instant::now());
        column.set_now(t);
        let w = ui.window();
        focus_run(&ui, 2, 1);
        typed(w, " #w");
        column.set_now(t + Duration::from_secs(2)); // a pause: what follows is a step of its own
        typed(w, "o");
        assert_eq!(tag_labels(&ui), ["#work"]);
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), format!("{body} #w"));
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["#work", "#wine"], "the open popup follows the text");
        chord(w, &[Key::Control], "z");
        settle(&ui);
        assert_eq!(ui.get_text(), body);
        assert!(!ui.get_tag_popup_open(), "and closes once no #word is left");
    }

    #[test]
    fn the_tag_popup_follows_its_run_when_rows_above_it_change_height() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        let n = seed_note(&ctl, "a\n![s](n.assets/s.png)\nb\n![t](n.assets/t.png)\nc");
        let dir = ctl.st.store.root().join(&n.rel_path).parent().unwrap().join("n.assets");
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["s.png", "t.png"] {
            image::RgbaImage::from_pixel(40, 20, image::Rgba([90, 120, 150, 255])).save(dir.join(f)).unwrap();
        }
        open(&ctl, &n, false);
        settle(&ui);
        assert_eq!(ui.get_pieces().row_count(), 5);
        focus_run(&ui, 4, 1);
        typed(ui.window(), " #wo");
        assert!(ui.get_tag_popup_open());
        // The first picture's file goes: it is its line of text again, in one run with the lines around it, taller than
        // the rows it replaces.
        std::fs::remove_file(dir.join("s.png")).unwrap();
        ctl.panel_returned();
        settle(&ui);
        assert_eq!(ui.get_pieces().row_count(), 3);
        assert!(ui.get_tag_popup_open());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
        assert_popup_at(&ui, under_the_picture(&ui));
    }

    #[test]
    fn the_hidden_editor_and_its_undo_groups_stay_untouched_by_the_tools_in_a_column() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nfine Ths");
        ctl.note.column().set_now(Instant::now());
        let w = ui.window();
        let hidden = || (ui.get_sel_start(), ui.get_sel_end());
        let before = hidden();
        assert!(ctl.groups.borrow().is_clear());
        // A tag accepted.
        focus_run(&ui, 2, 8);
        typed(w, " #wo");
        chord(w, &[], Key::Return);
        settle(&ui);
        // A guess picked.
        ctl.spelling.recompute();
        let seg = run_segs(&ui)[2].first().cloned().expect("the squiggle under Ths");
        let bridge = ui.global::<EditorBridge>();
        assert!(bridge.invoke_run_right_click(2, seg.x + 2.0, seg.y - 5.0));
        bridge.invoke_guess_picked(0);
        settle(&ui);
        // ⌘B on `a`.
        focus_run(&ui, 0, 0);
        chord(w, &[Key::Shift], Key::RightArrow);
        chord(w, &[Key::Control], "b");
        settle(&ui);
        assert_eq!(ui.get_text(), "**a**\n![s](n.assets/s.png)\nfine This #work");
        assert_eq!(hidden(), before, "the hidden editor's selection");
        assert!(ctl.groups.borrow().is_clear(), "no undo group: each went to the column's own undo");
    }

    #[test]
    fn cmd_z_in_a_column_is_the_columns_undo() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        ctl.note.column().set_now(Instant::now()); // typing coalesces whatever the machine's speed
        let w = ui.window();
        let settle = || {
            let _ = ui.get_column_content_h();
            i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        };
        ui.invoke_focus_run(2, 1);
        settle();
        typed(w, "xy");
        assert_eq!(ui.get_text(), format!("{body}xy"));
        chord(w, &[Key::Control], "z");
        settle();
        // The card's key scope takes ⌘Z before the run's TextInput: its own undo would take back a step of its own,
        // which the redo below would then not find.
        assert_eq!(ui.get_text(), body, "one step: the typing");
        assert_eq!((ui.get_focused_run(), ui.get_run_caret()), (2, 1), "the caret where the typing began");
        chord(w, &[Key::Control, Key::Shift], "z");
        settle();
        assert_eq!(ui.get_text(), format!("{body}xy"));
        assert_eq!((ui.get_focused_run(), ui.get_run_caret()), (2, 3));
        typed(w, "!");
        assert_eq!(ui.get_text(), format!("{body}xy!"), "the keys still go to the run");
    }

    /// `Platform.os` reads as `os` on this thread until this is dropped.
    struct ForceOs;

    impl ForceOs {
        fn new(os: i_slint_core::items::OperatingSystemType) -> Self {
            i_slint_core::OPERATING_SYSTEM_OVERRIDE.with(|o| o.set(Some(os)));
            ForceOs
        }
    }

    impl Drop for ForceOs {
        fn drop(&mut self) {
            i_slint_core::OPERATING_SYSTEM_OVERRIDE.with(|o| o.set(None));
        }
    }

    #[test]
    fn ctrl_y_redoes_off_macos_in_the_editor_and_in_a_column() {
        use i_slint_core::items::OperatingSystemType as Os;
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let w = ui.window();
        // The single editor: a wrap is one step of several TextInput steps (`UndoGroups`).
        typed(w, "say hi now");
        ui.invoke_set_selection(4, 6);
        chord(w, &[Key::Control], "b");
        chord(w, &[Key::Control], "z");
        assert_eq!(ui.get_text(), "say hi now");
        #[cfg(target_os = "macos")]
        {
            let _os = ForceOs::new(Os::Macos);
            chord(w, &[Key::Control], "y");
            assert_eq!(ui.get_text(), "say hi now", "⌘Y is no redo on macOS");
        }
        let _os = ForceOs::new(Os::Windows);
        chord(w, &[Key::Control], "y");
        assert_eq!(ui.get_text(), "say **hi** now", "one Ctrl+Y redoes the whole wrap, as ⌘⇧Z does");
        // A column: the column's redo.
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        ctl.note.column().set_now(Instant::now());
        ui.invoke_focus_run(2, 1);
        let _ = ui.get_column_content_h();
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        typed(w, "xy");
        chord(w, &[Key::Control], "z");
        assert_eq!(ui.get_text(), body);
        chord(w, &[Key::Control], "y");
        assert_eq!(ui.get_text(), format!("{body}xy"));
    }

    #[test]
    fn pictures_are_rechecked_when_the_user_comes_back() {
        use slint::Model;
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        ui.invoke_focus_run(2, 1);
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        let png = ctl.st.store.root().join(ctl.nav.note_path().unwrap()).parent().unwrap().join("n.assets/s.png");
        std::fs::remove_file(png).unwrap();
        // What `AppHost::raise` and a return of key focus (`Host::returned`) run.
        ctl.panel_returned();
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        let rows: Vec<String> = ui.get_pieces().iter().map(|p| p.text.to_string()).collect();
        assert_eq!(rows, [body.clone()], "the picture is its line of text again");
        assert_eq!(ui.get_text(), body);
        assert_eq!((ui.get_focused_run(), ui.get_run_caret() as usize), (0, body.len()), "the keyboard stays at its place in the text");
    }

    #[test]
    fn esc_closes_a_pictures_menu_and_the_note_stays() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::{Key, PointerEventButton};
        let (_d, ui, ctl) = wired();
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        let settle = || {
            let _ = ui.get_column_content_h();
            i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        };
        ui.invoke_focus_run(2, 1);
        settle();
        let block = ElementHandle::find_by_element_type_name(&ui, "PictureBlock").next().expect("the picture");
        let at = slint::LogicalPosition::new(block.absolute_position().x + 16.0, block.absolute_position().y + block.size().height / 2.0);
        let w = ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position: at });
        w.dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Right });
        w.dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Right });
        settle();
        assert!(ui.get_menu_open(), "the right click opened the picture's menu");
        assert!(ElementHandle::find_by_accessible_label(&ui, "Open Full Size").next().is_some());
        chord(w, &[], Key::Escape);
        assert!(!ui.get_menu_open(), "Esc closed the menu");
        assert!(ui.get_column_mode(), "and only the menu: the note is still open");
        typed(w, "!");
        assert_eq!(ui.get_text(), format!("{body}!"), "the keys still go to the run");
    }

    #[test]
    fn the_tag_popup_keeps_its_keys_when_a_picture_is_next_to_the_caret() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        let body = open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        let w = ui.window();
        let c = ctl.note.column();
        // The caret on the run's last line, at its end, the picture right under it.
        focus_run(&ui, 0, 1);
        typed(w, " #w");
        settle(&ui);
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["#work", "#wine"]);
        chord(w, &[], Key::DownArrow);
        settle(&ui);
        assert_eq!(ui.get_tag_sel(), 1, "↓ moves the popup's selection");
        assert_eq!(c.selected(), None, "and selects no picture");
        chord(w, &[], Key::Delete);
        settle(&ui);
        assert_eq!(c.selected(), None, "nor does Delete at the run's end");
        assert!(ui.get_tag_popup_open());
        chord(w, &[], Key::Return);
        settle(&ui);
        assert_eq!(ui.get_text(), body.replacen('a', "a #wine", 1), "↩ accepts the tag");
        assert_eq!(c.selected(), None);
        assert_eq!((ui.get_focused_run(), ui.get_run_caret()), (0, 7), "the keys go on in the run");
    }

    #[test]
    fn cmd_return_without_edits_saves_the_body_as_opened() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        open_column_note(&ctl, &ui, "a\n![s](n.assets/s.png)\nb");
        let path = ctl.st.store.root().join(ctl.nav.note_path().unwrap());
        let before = std::fs::read_to_string(&path).unwrap();
        chord(ui.window(), &[Key::Control], Key::Return);
        assert_eq!(ctl.nav.top_view(), 0, "saved: the note closed");
        let after = std::fs::read_to_string(&path).unwrap();
        // The save path is the single editor's: it stamps `updated`, and nothing else changes.
        let unstamped = |f: &str| f.lines().filter(|l| !l.starts_with("updated:")).collect::<Vec<_>>().join("\n");
        assert_eq!(unstamped(&after), unstamped(&before));
        assert!(after.ends_with("a\n![s](n.assets/s.png)\nb") || after.ends_with("a\n![s](n.assets/s.png)\nb\n"), "{after:?}");
    }

    #[test]
    fn hide_from_a_note_keeps_the_edit_draft_and_the_compose_text() {
        use notrino_core::drafts::DraftMode;
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "x");
        open(&ctl, &n, false);
        typed(ui.window(), "✎");
        // What `AppHost::hide` does after the panel is gone.
        ctl.history.on_hide();
        ctl.nav.on_hide();
        ctl.dismiss();
        let d = service::list_drafts_logic(&ctl.st).unwrap();
        assert_eq!(d.len(), 2, "{d:?}");
        assert!(d.iter().any(|d| d.mode == DraftMode::Edit && d.text.contains('✎')));
        assert!(d.iter().any(|d| d.mode == DraftMode::New && d.text == "x"));
        assert_eq!(ctl.nav.top_view(), 0);
    }

    /// A save that hides, whose parked compose text the drafts folder can't keep as a dismissed draft (writes fail and
    /// removes would succeed: its `drafts` folder is a file), then the hide: the current draft `leave` wrote for that
    /// text is its only copy on disk, and nothing clears or blanks it while the text waits in memory, with or without a
    /// screenshot attached.
    #[test]
    fn a_parked_text_kept_nowhere_keeps_its_current_draft_through_the_hide() {
        for shot in [false, true] {
            let (_d, ui, ctl) = wired();
            let dir = ctl.st.drafts_dir();
            let n = seed_note(&ctl, "note one");
            typed(ui.window(), "parked text");
            open(&ctl, &n, false);
            typed(ui.window(), "✎");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("drafts"), "in the way").unwrap();
            ctl.save_note(Resolve::None);
            assert_eq!(ctl.st.unsaved.lock().unwrap().len(), 1, "shot {shot}");
            if shot {
                let frame = notrino_core::image::Frame { width: 3, height: 3, rgba: vec![9; 36].into() };
                let png = notrino_core::image::encode_png(&frame).unwrap();
                let pending = crate::capture::PendingShot::from_png(png, chrono::Local::now().fixed_offset()).unwrap();
                ctl.compose.borrow_mut().shot = Some(service::ShotDto::from(&pending));
                ctl.st.shots.set(pending);
            }
            // What `AppHost::hide` does next.
            ctl.visible.set(false);
            ctl.history.on_hide();
            ctl.nav.on_hide();
            ctl.dismiss();
            let cur = std::fs::read_to_string(dir.join("draft.md")).unwrap_or_default();
            assert!(cur.contains("parked text"), "shot {shot}: {cur:?}");
        }
    }

    #[test]
    fn compose_autosave_never_sees_note_text() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "abc");
        open(&ctl, &n, true);
        typed(ui.window(), "NOTE-TEXT");
        assert_eq!(ui.get_text(), "NOTE-TEXT");
        ctl.compose.borrow_mut().flush_autosave(&ctl.st);
        let cur = std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap();
        assert!(cur.trim_end().ends_with("abc") && !cur.contains("NOTE-TEXT") && cur.contains("mode: new"), "{cur:?}");
        assert_eq!(ctl.compose.borrow().text, "abc");
    }

    #[test]
    fn enter_on_an_edit_draft_row_opens_the_note_with_the_draft_text() {
        use notrino_core::drafts::DraftMode;
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        let hash = service::open_note_by_id_logic(&ctl.st, &t.rel_path, Some(&t.id)).unwrap().base_hash;
        assert!(matches!(service::keep_draft_logic(&ctl.st, "my edit", Some(&t), Some(DraftMode::Edit), Some(&hash), chrono::Local::now().fixed_offset()), Kept::Folder));
        ctl.history.on_show();
        let w = ui.window();
        chord(w, &[Key::Alt], Key::UpArrow);
        chord(w, &[], Key::Return);
        assert_eq!(ctl.nav.top_view(), 3, "the note opened, not compose");
        assert_eq!(ui.get_text(), "my edit");
        assert!(!ui.get_note_conflict());
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty(), "taken");
    }

    /// An append draft for a seeded note, kept in the drafts folder; returns its id.
    fn seed_append_draft(ctl: &Ctl, text: &str) -> String {
        use notrino_core::drafts::DraftMode;
        let n = seed_note(ctl, "note one");
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        assert!(matches!(service::keep_draft_logic(&ctl.st, text, Some(&t), Some(DraftMode::Append), None, now()), Kept::Folder));
        service::list_drafts_logic(&ctl.st).unwrap()[0].id.clone()
    }

    /// The compose text is the current draft (flushed); restoring an append draft sets it aside as an
    /// entry and writes the draft as the current one before its entry goes, and the note opens with it, the compose text
    /// parked. Leaving writes the compose text as the current draft again and its set-aside entry goes: it is there once.
    #[test]
    fn leaving_a_restored_note_draft_brings_the_compose_text_back_once() {
        let (_d, ui, ctl) = wired();
        let current = || std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap();
        let id = seed_append_draft(&ctl, "later thought");
        ctl.history.on_show();
        typed(ui.window(), "typing");
        ctl.compose.borrow_mut().flush_autosave(&ctl.st);
        assert!(ctl.restore_draft(Some(&id)));
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (3, "later thought"));
        assert!(current().contains("later thought") && current().contains("mode: append"), "{:?}", current());
        let texts = || service::list_drafts_logic(&ctl.st).unwrap().into_iter().map(|d| d.text).collect::<Vec<_>>();
        assert_eq!(texts(), ["typing"], "set aside while the note is open");
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (0, "typing"));
        assert!(current().contains("typing") && current().contains("mode: new"), "{:?}", current());
        assert_eq!(texts(), ["later thought"], "the note's draft is kept on leaving; no second \"typing\"");
    }

    /// The compose text can't be written to the drafts folder (its `draft.md` is a folder): restoring would set aside a
    /// current draft that isn't it, so nothing is restored. The draft stays in the list, the text in the editor, and
    /// the line says why.
    #[test]
    fn restore_waits_for_the_compose_text_to_reach_the_folder() {
        let (_d, ui, ctl) = wired();
        let id = seed_append_draft(&ctl, "later thought");
        std::fs::create_dir_all(ctl.st.drafts_dir().join("draft.md")).unwrap();
        typed(ui.window(), "x");
        assert!(!ctl.restore_draft(Some(&id)));
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (0, "x"));
        assert!(service::list_drafts_logic(&ctl.st).unwrap().iter().any(|d| d.id == id), "the entry is still listed");
        let c = ctl.compose.borrow();
        assert!(c.line_is_error(), "{:?}", c.line());
        assert_eq!(c.line(), Some("Draft couldn't be restored · it stays in the list"));
    }

    /// The notes folder stops answering (held here) as a draft is restored: the restore never waits on it (the drafts
    /// are in this computer's data folder), so the draft is in the editor and out of the list.
    #[test]
    fn a_restore_while_the_notes_folder_stalls_goes_on() {
        let (_d, ui, ctl) = wired_with(|st| st.timeouts.draft = Duration::from_millis(20));
        let id = ctl.st.drafts.push("my draft", None, notrino_core::drafts::DraftMode::New, None, None, &[], now()).unwrap().unwrap().id.to_string();
        let hold = ctl.st.io.hold();
        assert!(ctl.restore_draft(Some(&id)));
        assert_eq!(ui.get_text().trim(), "my draft");
        assert_eq!(ctl.compose.borrow().line(), None);
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty());
        drop(hold);
    }

    #[test]
    fn the_save_button_saves_a_note_edit() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "keep me");
        open(&ctl, &n, false);
        typed(ui.window(), "!");
        assert!(ui.get_can_save());
        ui.invoke_save(); // ✓ and ⌘↩ both land here
        land(&ctl);
        let f = std::fs::read_to_string(_d.path().join(&n.rel_path)).unwrap();
        assert!(f.contains('!'), "{f}");
        assert_eq!(ctl.nav.top_view(), 0, "the note level is gone");
        assert_eq!(ui.get_text(), "", "cleared for the hide; the compose text is kept as a draft");
        let d = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(d.len() == 1 && d[0].text == "keep me", "{d:?}");
        assert_eq!(captured(), ["Saved"]);
        assert!(ctl.compose.borrow().line().is_none(), "not in the footer");
    }

    #[test]
    fn a_blocked_note_save_does_nothing() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, true);
        assert!(!ui.get_can_save(), "an empty append");
        ui.invoke_save();
        assert_eq!(ctl.nav.top_view(), 3);
        assert!(ctl.compose.borrow().line().is_none());
    }

    #[test]
    fn the_conflict_bar_buttons_resolve_the_conflict() {
        use i_slint_backend_testing::ElementHandle;
        let (d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        let path = d.path().join(&n.rel_path);
        let was = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, was.replace("note one", "external")).unwrap();
        typed(ui.window(), "mine ");
        ctl.notes_changed(); // the notes folder's change shows the bar
        assert!(ui.get_note_conflict());
        ui.invoke_save();
        assert!(ui.get_note_conflict() && ctl.nav.top_view() == 3, "✓ is disabled while the bar is up");
        assert!(!ui.get_can_save());
        let b = ElementHandle::find_by_accessible_label(&ui, "Overwrite").next().expect("the bar's button");
        b.invoke_accessible_default_action();
        let f = std::fs::read_to_string(&path).unwrap();
        assert!(f.contains("mine") && !f.contains("external"), "{f}");
        assert_eq!(ctl.nav.top_view(), 0);
    }

    /// The bar's Resolve… is there once the bar shows, found by its label: it holds the editor's text, the bar goes,
    /// and the Conflicts page opens at the note (`Ctl::open_conflicts`).
    #[test]
    fn the_conflict_bar_has_resolve() {
        use i_slint_backend_testing::ElementHandle;
        let (d, ui, ctl) = wired();
        ctl.fresh_show(); // Resolve… is pressed on a panel that shows
        let asked = Rc::new(RefCell::new(Vec::new()));
        let a = asked.clone();
        ctl.set_conflicts_hook(move |note: Option<&Path>| a.borrow_mut().push(note.map(Path::to_path_buf)));
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        let resolve = |ui: &PanelWindow| ElementHandle::find_by_accessible_label(ui, "Resolve…").next();
        assert!(resolve(&ui).is_none(), "no bar, no Resolve…");
        let path = d.path().join(&n.rel_path);
        let was = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, was.replace("note one", "external")).unwrap();
        let mine = ui.get_text().replace("note one", "mine");
        ui.set_text(mine.as_str().into());
        ctl.nav.note_edited(&mine);
        ctl.notes_changed(); // the notes folder's change shows the bar
        assert!(ui.get_note_conflict());
        resolve(&ui).expect("the bar's Resolve…").invoke_accessible_default_action();
        assert!(!ui.get_note_conflict());
        assert!(ui.get_text().contains("external"), "{:?}", ui.get_text());
        assert_eq!(*asked.borrow(), [Some(PathBuf::from(&n.rel_path))]);
    }

    /// §4: Resolve… on the panel's conflict bar sends the hold, and nothing waits for it: with the I/O worker held
    /// nothing changes yet. Let go, it lands through the panel's hop: the editor shows the file, the bar is gone, and
    /// the Conflicts page is asked for at the note.
    #[test]
    fn the_panels_resolve_lands_through_the_hop_and_opens_conflicts() {
        use i_slint_backend_testing::ElementHandle;
        let (d, ui, ctl) = wired();
        ctl.fresh_show(); // Resolve… is pressed on a panel that shows
        let asked = Rc::new(RefCell::new(Vec::new()));
        let a = asked.clone();
        ctl.set_conflicts_hook(move |note: Option<&Path>| a.borrow_mut().push(note.map(Path::to_path_buf)));
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        let path = d.path().join(&n.rel_path);
        let was = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, was.replace("note one", "external")).unwrap();
        let mine = ui.get_text().replace("note one", "mine");
        ui.set_text(mine.as_str().into());
        ctl.nav.note_edited(&mine);
        ctl.notes_changed(); // the notes folder's change shows the bar
        assert!(ui.get_note_conflict());
        let hold = ctl.st.io.hold();
        ElementHandle::find_by_accessible_label(&ui, "Resolve…").next().expect("the bar's Resolve…").invoke_accessible_default_action();
        assert_eq!(ctl.st.io.queued(), 1, "sent");
        assert!(ui.get_note_conflict(), "nothing yet");
        assert!(ui.get_text().contains("mine"), "{:?}", ui.get_text());
        assert!(asked.borrow().is_empty());
        drop(hold);
        land(&ctl);
        assert!(!ui.get_note_conflict());
        assert!(ui.get_text().contains("external") && !ui.get_text().contains("mine"), "{:?}", ui.get_text());
        assert_eq!(*asked.borrow(), [Some(PathBuf::from(&n.rel_path))]);
    }

    /// The notes the Conflicts page was asked for at (`Ctl::set_conflicts_hook`), in order.
    type Asked = Rc<RefCell<Vec<Option<PathBuf>>>>;

    /// A panel on a note changed elsewhere as it was edited: the conflict bar is up, the editor holding "mine" where the
    /// note had "note one". The Conflicts pages asked for are recorded.
    fn conflict_bar_up() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>, Asked) {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        let asked = Rc::new(RefCell::new(Vec::new()));
        let a = asked.clone();
        ctl.set_conflicts_hook(move |note: Option<&Path>| a.borrow_mut().push(note.map(Path::to_path_buf)));
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        let path = d.path().join(&n.rel_path);
        let was = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, was.replace("note one", "external")).unwrap();
        let mine = ui.get_text().replace("note one", "mine");
        ui.set_text(mine.as_str().into());
        ctl.nav.note_edited(&mine);
        ctl.notes_changed(); // the notes folder's change shows the bar
        assert!(ui.get_note_conflict());
        (d, ui, ctl, asked)
    }

    /// The bar's Resolve…, as VoiceOver presses it.
    fn press_resolve(ui: &PanelWindow) {
        use i_slint_backend_testing::ElementHandle;
        ElementHandle::find_by_accessible_label(ui, "Resolve…").next().expect("the bar's Resolve…").invoke_accessible_default_action();
    }

    /// The held copies Resolve… wrote, anywhere under `root`.
    fn held_copies(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(root).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(held_copies(&p));
            } else if p.to_string_lossy().contains("(notrino conflict ") {
                out.push(p);
            }
        }
        out
    }

    /// Text typed while a Resolve… hold is out is in no copy: as the hold lands the editor keeps it and the bar stays
    /// (its autosave keeps it); the Conflicts page still opens at the note.
    #[test]
    fn text_typed_while_a_resolve_is_out_stays_in_the_editor() {
        let (d, ui, ctl, asked) = conflict_bar_up();
        let hold = ctl.st.io.hold();
        press_resolve(&ui);
        let more = format!("{} more", ui.get_text());
        ui.set_text(more.as_str().into());
        ctl.nav.note_edited(&more);
        drop(hold);
        land(&ctl);
        assert_eq!(ui.get_text(), more, "what was typed stays");
        assert!(ui.get_note_conflict(), "the bar stays");
        let held = held_copies(d.path());
        assert_eq!(held.len(), 1, "{held:?}");
        let copy = std::fs::read_to_string(&held[0]).unwrap();
        assert!(copy.contains("mine") && !copy.contains("more"), "the text at the click: {copy}");
        assert_eq!(asked.borrow().len(), 1, "Conflicts opens");
    }

    /// A second Resolve… while the first's hold is out sends nothing; once it lands there is one copy.
    #[test]
    fn a_second_resolve_while_one_is_out_sends_nothing() {
        let (d, ui, ctl, asked) = conflict_bar_up();
        let hold = ctl.st.io.hold();
        press_resolve(&ui);
        assert_eq!(ctl.st.io.queued(), 1, "sent");
        press_resolve(&ui);
        assert_eq!(ctl.st.io.queued(), 1, "nothing more");
        drop(hold);
        land(&ctl);
        assert_eq!(held_copies(d.path()).len(), 1);
        assert!(!ui.get_note_conflict(), "it landed: the bar goes");
        assert_eq!(asked.borrow().len(), 1);
    }

    /// A Resolve… hold that lands once the panel hid doesn't pop Browse open: its copy waits on the Conflicts page.
    #[test]
    fn a_resolve_landing_while_hidden_does_not_open_browse() {
        let (d, ui, ctl, asked) = conflict_bar_up();
        let hold = ctl.st.io.hold();
        press_resolve(&ui);
        ctl.hidden(|| {});
        drop(hold);
        land(&ctl);
        assert_eq!(held_copies(d.path()).len(), 1, "held all the same");
        assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
    }

    /// The two-devices bar's Resolve… opens the Conflicts page at the open note, and the note stays as it is.
    #[test]
    fn the_two_devices_bar_has_resolve() {
        use i_slint_backend_testing::ElementHandle;
        let (_d, ui, ctl) = wired();
        let asked = Rc::new(RefCell::new(Vec::new()));
        let a = asked.clone();
        ctl.set_conflicts_hook(move |note: Option<&Path>| a.borrow_mut().push(note.map(Path::to_path_buf)));
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        let resolve = |ui: &PanelWindow| ElementHandle::find_by_accessible_label(ui, "Resolve…").next();
        assert!(resolve(&ui).is_none(), "no copy waits, no bar");
        crate::sync::leave_a_choice(&ctl.st, Path::new(&n.rel_path), "note one");
        ctl.nav.notes_changed();
        assert!(ui.get_note_two_devices());
        resolve(&ui).expect("the bar's Resolve…").invoke_accessible_default_action();
        assert_eq!(*asked.borrow(), [Some(PathBuf::from(&n.rel_path))]);
    }

    #[test]
    fn save_errors_show_in_the_footer() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        ui.set_text("".into());
        ctl.nav.note_edited("");
        ui.invoke_save();
        assert_eq!(ctl.nav.top_view(), 3);
        {
            let c = ctl.compose.borrow();
            assert_eq!(c.line(), Some("Can't save an empty note"));
            assert!(c.line_is_error());
        }
        assert_eq!(ui.get_toast(), "Can't save an empty note");
        assert!(ui.get_toast_error());
        typed(ui.window(), "x");
        assert_eq!(ctl.compose.borrow().line(), None, "a keystroke in the note clears it");
    }

    #[test]
    fn views_feel_comes_from_the_motion_config() {
        let (_d, ui, _ctl) = wired();
        assert_eq!(ui.get_views_fade_ms(), MotionConfig::default().views.fade_ms as i32);
        assert_eq!(ui.get_views_slide(), MotionConfig::default().views.slide_px as f32);
    }

    #[test]
    fn editor_at_top_reflects_scroll() {
        let (_d, ui, _ctl) = wired();
        typed(ui.window(), "short");
        assert!(ui.get_editor_at_top());
        assert!(ui.get_caret_first_line() && ui.get_caret_last_line());
        // Overflow the editor (max 320px): caret ends on the last line, not the first; editor scrolled.
        typed(ui.window(), &"\nline".repeat(30));
        assert!(!ui.get_editor_at_top(), "scrolled down after overflow");
        assert!(ui.get_caret_last_line() && !ui.get_caret_first_line());
        // Move the caret to the start: first line, not last, and the editor scrolls back to top.
        ui.invoke_set_selection(0, 0);
        assert!(ui.get_caret_first_line() && !ui.get_caret_last_line());
        assert!(ui.get_editor_at_top(), "scrolled back to the top");
    }

    // ---- the # tag popup ----

    fn seed_tags(ctl: &Ctl) {
        for (i, t) in ["a #work", "b #work", "c #home", "d #wine"].iter().enumerate() {
            let r = service::save_logic(&ctl.st, t, None, false, &[], chrono::Local::now().fixed_offset() - chrono::Duration::seconds(60 - i as i64)).unwrap();
            service::index_saved(&ctl.st, &r.rel);
        }
    }

    fn tag_labels(ui: &PanelWindow) -> Vec<String> {
        use slint::Model;
        ui.get_tag_items().iter().map(|t| t.label.to_string()).collect()
    }

    #[test]
    fn typing_hash_word_opens_popup() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["#work"]);
        assert_eq!(ui.get_tag_sel(), 0);
        assert_eq!(ctl.nav.top_view(), 0);
    }

    #[test]
    fn bare_hash_no_popup() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        typed(ui.window(), "#");
        assert!(!ui.get_tag_popup_open());
        typed(ui.window(), "zzz");
        assert!(!ui.get_tag_popup_open(), "no tag matches: closed");
    }

    #[test]
    fn enter_accepts_and_undo_reverts() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        let w = ui.window();
        typed(w, "#wo");
        chord(w, &[], Key::Return);
        assert_eq!(ui.get_text(), "#work", "no trailing space, no newline");
        assert!(!ui.get_tag_popup_open(), "closes after accepting");
        chord(w, &[Key::Control], "z");
        assert_eq!(ui.get_text(), "#wo");
        assert!(!ui.get_tag_popup_open(), "undo does not reopen it");
    }

    #[test]
    fn tab_accepts() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        typed(ui.window(), "see #ho");
        chord(ui.window(), &[], Key::Tab);
        assert_eq!(ui.get_text(), "see #home");
    }

    #[test]
    fn esc_closes_tag_popup_only() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        ctl.history.on_show();
        let esc = Rc::new(Cell::new(0));
        let e = esc.clone();
        ui.on_escape(move || e.set(e.get() + 1));
        let w = ui.window();
        typed(w, "#wo");
        chord(w, &[], Key::Escape);
        assert!(!ui.get_tag_popup_open());
        assert_eq!(esc.get(), 0, "the panel is not hidden");
        assert_eq!(ui.get_text(), "#wo");
        chord(w, &[], Key::Escape);
        assert_eq!(esc.get(), 1, "the next Esc hides");
    }

    #[test]
    fn arrows_move_selection_not_history() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        ctl.history.on_show();
        let w = ui.window();
        typed(w, "#w");
        assert_eq!(tag_labels(&ui), ["#work", "#wine"]);
        chord(w, &[], Key::DownArrow);
        assert_eq!(ui.get_tag_sel(), 1);
        chord(w, &[Key::Alt], Key::UpArrow);
        assert_eq!(ui.get_tag_sel(), 0);
        chord(w, &[], Key::UpArrow);
        assert_eq!(ui.get_tag_sel(), 1, "wraps");
        chord(w, &[], Key::UpArrow);
        assert!(!ctl.history.is_open(), "the first-line ↑ did not open the history");
        chord(w, &[], Key::DownArrow);
        chord(w, &[], Key::Return);
        assert_eq!(ui.get_text(), "#wine");
    }

    #[test]
    fn zero_tags_shows_the_hint_row_and_enter_is_a_no_op() {
        use slint::platform::Key;
        let (_d, ui, _ctl) = wired();
        typed(ui.window(), "#a");
        assert!(ui.get_tag_popup_open());
        assert!(ui.get_tag_hint());
        chord(ui.window(), &[], Key::Return);
        assert_eq!(ui.get_text(), "#a", "Enter in a hint-only popup does nothing");
    }

    #[test]
    fn popup_works_in_a_note_edit_and_in_search() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        let end = ui.get_text().len() as i32;
        ui.invoke_set_selection(end, end);
        typed(ui.window(), " #ho");
        assert!(ui.get_tag_popup_open());
        chord(ui.window(), &[], Key::Return);
        assert!(ui.get_text().ends_with(" #home"), "{:?}", ui.get_text());
        // Back in compose, ⌘F opens search: the popup goes with the level, and the search box opens its own.
        ctl.history.on_show();
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        assert_eq!(ctl.nav.top_view(), 0);
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        assert!(ctl.nav.on_key(crate::panel::nav::NavKey::CmdF, false));
        assert_eq!(ctl.nav.top_view(), 2);
        assert!(!ui.get_tag_popup_open());
        typed(ui.window(), "#hom");
        assert!(ui.get_tag_popup_open(), "typing in the search box");
        assert_eq!(tag_labels(&ui), ["#home"]);
    }

    /// ⌘F with the search clock fixed at 0: `ctl.search.tick_at(0.0)` runs the pending query.
    fn open_search(ctl: &Ctl) {
        ctl.history.on_show(); // the router takes keys only while the panel shows
        assert!(ctl.nav.on_key(crate::panel::nav::NavKey::CmdF, false));
        ctl.search.set_clock(Some(0.0));
    }

    #[test]
    fn search_popup_accepts_into_the_query() {
        use slint::platform::Key;
        use slint::Model;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_search(&ctl);
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["#work"]);
        ctl.search.tick_at(0.0);
        assert!(ctl.search.has_selection(), "a hit is selected: a leaked Enter would open it");
        chord(ui.window(), &[], Key::Return);
        assert_eq!(ui.get_search_query(), "#work ");
        assert_eq!(ui.get_search_caret(), 6);
        assert!(!ui.get_tag_popup_open());
        assert_eq!(ctl.nav.top_view(), 2, "Enter took the tag, not the hit");
        ctl.search.tick_at(0.0);
        assert_eq!(ui.get_search_rows().row_count(), 2, "a and b: exactly #work");
    }

    #[test]
    fn search_popup_completes_an_app_and_a_project() {
        use notrino_core::projects::{ProjectRule, ProjectSet};
        use slint::platform::Key;
        use slint::Model;
        let rule = ProjectRule { slug: "home-office".into(), name: "Home office".into(), matches: "home office".into(), bundles: vec![], tag: None };
        let (d, ui, ctl) = wired_with(|st| *st.projects.write().unwrap() = Some(Arc::new(ProjectSet { rules: vec![rule], ..Default::default() })));
        std::fs::write(d.path().join("c.md"), "---\napp_context: {app: Google Chrome, bundle: com.google.Chrome, window: Inbox}\n---\nmail\n").unwrap();
        service::index_saved(&ctl.st, Path::new("c.md"));
        open_search(&ctl);
        typed(ui.window(), "app:chr");
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["Google Chrome"]);
        chord(ui.window(), &[], Key::Return);
        assert_eq!(ui.get_search_query(), "app:\"Google Chrome\" ");
        assert!(!ui.get_tag_popup_open());
        ctl.search.tick_at(0.0);
        assert_eq!(ui.get_search_rows().row_count(), 1);
        typed(ui.window(), "project:");
        assert_eq!(tag_labels(&ui), ["Home office"]);
        chord(ui.window(), &[], Key::Tab);
        assert_eq!(ui.get_search_query(), "app:\"Google Chrome\" project:\"Home office\" ");
        typed(ui.window(), "app:zzz");
        assert!(!ui.get_tag_popup_open(), "no app holds it: no popup, no hint row");
    }

    /// Final review: the popup's accessible name says what it lists, apps or projects in name mode as tags in tag mode.
    #[test]
    fn the_search_popup_is_named_for_what_it_lists() {
        use notrino_core::projects::{ProjectRule, ProjectSet};
        use slint::platform::Key;
        let rule = ProjectRule { slug: "home-office".into(), name: "Home office".into(), matches: "home office".into(), bundles: vec![], tag: None };
        let (d, ui, ctl) = wired_with(|st| *st.projects.write().unwrap() = Some(Arc::new(ProjectSet { rules: vec![rule], ..Default::default() })));
        std::fs::write(d.path().join("c.md"), "---\napp_context: {app: Google Chrome, bundle: com.google.Chrome, window: Inbox}\n---\nmail\n").unwrap();
        service::index_saved(&ctl.st, Path::new("c.md"));
        seed_tags(&ctl);
        open_search(&ctl);
        let named = |ui: &PanelWindow| {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000)); // the fade-in
            ["Tag suggestions", "App suggestions", "Project suggestions"].into_iter().filter(|l| has(ui, l)).collect::<Vec<_>>()
        };
        typed(ui.window(), "app:chr");
        assert_eq!(named(&ui), ["App suggestions"]);
        chord(ui.window(), &[], Key::Return);
        typed(ui.window(), "project:");
        assert_eq!(named(&ui), ["Project suggestions"]);
        chord(ui.window(), &[], Key::Tab);
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        assert_eq!(named(&ui), ["Tag suggestions"]);
    }

    #[test]
    fn search_popup_tab_accepts_mid_query() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_search(&ctl);
        typed(ui.window(), "x  lunch");
        ui.invoke_set_search_caret(2);
        typed(ui.window(), "#ho");
        assert!(ui.get_tag_popup_open());
        chord(ui.window(), &[], Key::Tab);
        assert_eq!(ui.get_search_query(), "x #home lunch");
        assert_eq!(ui.get_search_caret(), 8, "before lunch");
    }

    #[test]
    fn esc_in_search_closes_the_popup_only() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_search(&ctl);
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        chord(ui.window(), &[], Key::Escape);
        assert!(!ui.get_tag_popup_open());
        assert_eq!(ctl.nav.top_view(), 2);
        assert_eq!(ui.get_search_query(), "#wo");
    }

    #[test]
    fn stale_search_popup_enter_never_opens_a_hit() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_search(&ctl);
        typed(ui.window(), "#wo");
        ctl.search.tick_at(0.0);
        assert!(ctl.search.has_selection(), "a hit is selected: a leaked Enter would open it");
        // The caret leaves the term. A real key event runs the caret's `changed` refresh first (which closes the
        // popup), so app.slint's Return route is replayed here while the popup is still stale: the popup first,
        // then the hit list only if the popup declines.
        ui.invoke_set_search_caret(0);
        assert!(ui.get_tag_popup_open(), "stale: still showing #work");
        let consumed = ui.invoke_tag_key(2) || ui.invoke_nav_key(2, false);
        assert!(consumed);
        assert_eq!(ctl.nav.top_view(), 2, "the stale popup took the key, not the hit");
        assert!(!ui.get_tag_popup_open());
        assert_eq!(ui.get_search_query(), "#wo");
    }

    #[test]
    fn search_popup_follows_the_caret() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_search(&ctl);
        typed(ui.window(), "x #wo");
        assert!(ui.get_tag_popup_open());
        // A real ← runs the caret's refresh: the popup now follows `#w`.
        chord(ui.window(), &[], Key::LeftArrow);
        assert_eq!(tag_labels(&ui), ["#work", "#wine"]);
        let caret_to = |i: i32| {
            ui.invoke_set_search_caret(i);
            i_slint_backend_testing::mock_elapsed_time(Duration::ZERO); // runs the `changed` handlers
        };
        caret_to(1);
        assert!(!ui.get_tag_popup_open(), "the caret left the term");
        caret_to(5);
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["#work"]);
        assert_eq!(ui.get_search_query(), "x #wo", "caret moves never touch the query");
    }

    #[test]
    fn search_popup_needs_a_term_start_and_known_tags() {
        let (_d, ui, ctl) = wired();
        open_search(&ctl);
        typed(ui.window(), "#a");
        assert!(!ui.get_tag_popup_open(), "no tags: no hint row in search");
        assert!(!ui.get_tag_hint());
        seed_tags(&ctl);
        typed(ui.window(), " x#w");
        assert!(!ui.get_tag_popup_open(), "the # does not start a term");
        typed(ui.window(), " #w");
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["#work", "#wine"]);
    }

    #[test]
    fn search_popup_opens_on_the_rest_card_side() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        open_search(&ctl);
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        // The side the frame picked, then the other one.
        for _ in 0..2 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
            let (popup, input) = (element(&ui, "Tag suggestions"), element(&ui, "Search notes"));
            let (p_top, p_bottom) = (popup.absolute_position().y, popup.absolute_position().y + popup.size().height);
            let (i_top, i_bottom) = (input.absolute_position().y, input.absolute_position().y + input.size().height);
            if ui.get_search_below() {
                assert!(p_bottom <= i_top, "above the bar, over compose: popup {p_top}..{p_bottom}, input {i_top}..{i_bottom}");
            } else {
                assert!(p_top >= i_bottom, "below the bar, over compose: popup {p_top}..{p_bottom}, input {i_top}..{i_bottom}");
            }
            ui.set_search_below(!ui.get_search_below());
        }
    }

    #[test]
    fn opening_the_popup_does_not_touch_the_compose_draft() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        typed(ui.window(), "#wo");
        assert_eq!(ctl.compose.borrow().text, "#wo");
    }

    #[test]
    fn caret_position_is_exported_in_window_coordinates() {
        let (_d, ui, _ctl) = wired();
        typed(ui.window(), "ab");
        let b = ui.global::<EditorBridge>();
        let (x1, y1) = (b.get_caret_x(), b.get_caret_y());
        typed(ui.window(), "cd");
        assert!(b.get_caret_x() > x1, "moves right with the caret");
        assert!(y1 > 640.0 - ui.get_card_h(), "inside the bottom-anchored card: {y1}");
        typed(ui.window(), "\nx");
        assert!(b.get_caret_y() > y1, "and down a line");
    }

    // ---- the [[ / @@ link picker ----

    fn at(s: &str) -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339(s).unwrap()
    }

    /// `wired()`, with the panel's clock at noon on 2026-11-16.
    fn wired_on_the_16th() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        let (d, ui, ctl) = wired();
        ctl.set_now(at("2026-11-16T12:00:00-08:00"));
        (d, ui, ctl)
    }

    /// Saves and indexes `text` as a note written at `when` (RFC 3339).
    fn note_at(ctl: &Ctl, text: &str, when: &str) -> service::NoteSummaryDto {
        let r = service::save_logic(&ctl.st, text, None, false, &[], at(when)).unwrap();
        service::index_saved(&ctl.st, &r.rel);
        r.result.note
    }

    fn tag_counts(ui: &PanelWindow) -> Vec<String> {
        use slint::Model;
        ui.get_tag_items().iter().map(|t| t.count.to_string()).collect()
    }

    const GC: &str = "2026-11-05T09:42:00-08:00";

    #[test]
    fn two_brackets_open_the_link_popup_with_days_and_recent_notes() {
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "older note", "2026-11-10T09:00:00-08:00");
        note_at(&ctl, "newer note", "2026-11-12T09:00:00-08:00");
        typed(ui.window(), "[[");
        assert!(ui.get_tag_popup_open());
        assert!(ui.get_tag_popup_wide());
        assert!(!ui.get_tag_hint());
        assert_eq!(tag_labels(&ui), ["Today", "Yesterday", "newer note", "older note"]);
        assert_eq!(tag_counts(&ui), ["day", "day", "Nov 12", "Nov 10"]);
        assert_eq!(ui.get_tag_sel(), 0);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000)); // the fade-in
        assert_eq!(element(&ui, "Link suggestions").size().width, 320.0);
        assert_eq!(element(&ui, "Nov 12").size().width, 96.0, "the detail column");
        assert!(!has(&ui, "Tag suggestions"));
    }

    /// What the picker searches loads once per query, the popup open or closed. A save, a hide or a change in the
    /// notes folder ends the query: a `[[` pasted at the same place loads again.
    #[test]
    fn the_link_picker_loads_its_sources_once_per_query() {
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        let loads = || ctl.tags.borrow().loads;
        let paste = |s: &str| {
            ui.set_text(s.into());
            ui.invoke_set_selection(s.len() as i32, s.len() as i32);
            ui.invoke_edited();
        };
        let w = ui.window();
        typed(w, "[[zzzz");
        assert!(!ui.get_tag_popup_open(), "nothing matches");
        typed(w, "abc");
        ctl.nav.toggle_menu();
        typed(w, "d");
        ctl.nav.toggle_menu();
        assert_eq!(loads(), 1, "one query, one load");
        ui.invoke_save();
        hide_after_save(&ctl);
        ctl.fresh_show();
        assert_eq!(ui.get_text(), "", "saved");
        paste("[[");
        assert!(ui.get_tag_popup_open());
        assert_eq!(loads(), 2, "after a save");
        ctl.dismiss();
        ui.invoke_edited();
        assert_eq!(loads(), 3, "after a hide");
        ctl.notes_changed();
        ui.invoke_edited();
        assert_eq!(loads(), 4, "after a change in the notes folder");
        typed(w, "x");
        paste("a [[");
        assert_eq!(loads(), 5, "another opener");
    }

    /// The picker loads the newest `NOTE_POOL` notes once per query; past them it asks the index for the words typed.
    /// The oldest of 1005 notes is found by its first line, and the query still loads once.
    #[test]
    fn the_link_picker_finds_a_note_older_than_its_pool() {
        use notrino_core::note::{parse_note, ParsedNote};
        let (_d, ui, ctl) = wired_on_the_16th();
        let n = linkpick::NOTE_POOL as usize + 5;
        let notes: Vec<(ParsedNote, String, usize)> = (0..n)
            .map(|i| {
                let first = if i == 0 { "Zygomorphic orchid survey".to_string() } else { format!("filler note {i}") };
                let created = (at("2026-01-01T09:00:00-08:00") + chrono::Duration::minutes(i as i64)).to_rfc3339();
                let text = format!("---\ncreated: {created}\n---\n{first}\n");
                (parse_note(Path::new(&format!("2026/01/2026-01-01/n{i:04}.md")), &text, at(GC)).unwrap(), String::new(), 0)
            })
            .collect();
        ctl.st.with_index(|ix| ix.apply(&notes, &[])).unwrap();
        let pool = ctl.st.with_index(|ix| ix.recent(None, linkpick::NOTE_POOL as usize)).unwrap();
        assert!(pool.iter().all(|p| p.first_line != "Zygomorphic orchid survey"), "the oldest note is past the pool");
        let w = ui.window();
        typed(w, "[[zygo");
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["Zygomorphic orchid survey"]);
        typed(w, " orchid");
        assert!(ui.get_tag_popup_open());
        assert_eq!(tag_labels(&ui), ["Zygomorphic orchid survey"]);
        assert_eq!(ctl.tags.borrow().loads, 1, "one load for the query");
        chord(w, &[], slint::platform::Key::Return);
        assert_eq!(ui.get_text(), "[Zygomorphic orchid survey](../../../2026/01/2026-01-01/n0000.md)");
    }

    #[test]
    fn typing_narrows_and_enter_inserts_a_relative_link_as_one_undo_step() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        note_at(&ctl, "lunch", "2026-11-06T12:00:00-08:00");
        let w = ui.window();
        typed(w, "see [[gc");
        assert_eq!(tag_labels(&ui), ["GC windows"]);
        chord(w, &[], Key::Return);
        // From compose the link climbs to the root: the draft may be saved in another day's folder.
        let link = "see [GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)";
        assert_eq!(ui.get_text(), link, "no trailing space, no newline");
        assert_eq!(ui.get_sel_end() as usize, link.len(), "the caret is after it");
        assert!(!ui.get_tag_popup_open());
        chord(w, &[Key::Control], "z");
        assert_eq!(ui.get_text(), "see [[gc");
        assert!(!ui.get_tag_popup_open(), "undo does not reopen it");
    }

    #[test]
    fn at_at_opens_it_too_and_a_tag_row_inserts_a_page_link() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "plans #Work", GC);
        typed(ui.window(), "@@wo");
        assert!(ui.get_tag_popup_open());
        assert_eq!((tag_labels(&ui)[0].as_str(), tag_counts(&ui)[0].as_str()), ("#Work", "tag"));
        chord(ui.window(), &[], Key::Return);
        assert_eq!(ui.get_text(), "[#Work](notrino://tag/work)");
    }

    #[test]
    fn esc_closes_the_link_popup_only() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        ctl.history.on_show();
        let esc = Rc::new(Cell::new(0));
        let e = esc.clone();
        ui.on_escape(move || e.set(e.get() + 1));
        let w = ui.window();
        typed(w, "[[gc");
        assert!(ui.get_tag_popup_open());
        chord(w, &[], Key::Escape);
        assert!(!ui.get_tag_popup_open());
        assert_eq!(esc.get(), 0, "the panel is not hidden");
        assert_eq!(ui.get_text(), "[[gc");
        chord(w, &[], Key::Escape);
        assert_eq!(esc.get(), 1, "the next Esc hides");
    }

    #[test]
    fn no_candidates_closes_the_popup_and_enter_is_the_editors() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        let w = ui.window();
        typed(w, "[[");
        assert!(ui.get_tag_popup_open());
        typed(w, "zzzz");
        assert!(!ui.get_tag_popup_open(), "nothing matches: closed, with no hint row");
        chord(w, &[], Key::Return);
        assert_eq!(ui.get_text(), "[[zzzz\n");
    }

    #[test]
    fn a_read_only_note_and_the_search_bar_never_open_it() {
        let (d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        ctl.history.on_show();
        std::fs::write(d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
        let t = service::NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
        assert!(ctl.nav.open_note(t, "bad".into(), None, false));
        assert!(ui.get_read_only());
        // A read-only editor takes no typing: the text arrives as an edit would report it.
        let text = format!("{}\n[[gc", ui.get_text());
        ui.set_text(text.as_str().into());
        ui.invoke_set_selection(text.len() as i32, text.len() as i32);
        ui.invoke_edited();
        assert!(!ui.get_tag_popup_open(), "a read-only note");
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        assert_eq!(ctl.nav.top_view(), 0);
        open_search(&ctl);
        typed(ui.window(), "[[gc @@gc");
        assert_eq!(ui.get_search_query(), "[[gc @@gc");
        assert!(!ui.get_tag_popup_open(), "the search bar");
        // The same text in compose opens it: the checks above are not vacuous.
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        assert_eq!(ctl.nav.top_view(), 0);
        typed(ui.window(), "[[gc");
        assert!(ui.get_tag_popup_open());
    }

    #[test]
    fn appending_to_an_older_note_links_relative_to_that_note() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        let old = note_at(&ctl, "october", "2026-10-30T08:00:00-08:00");
        assert!(old.rel_path.contains("2026-10-30"), "{}", old.rel_path);
        open(&ctl, &old, true);
        assert_eq!((ctl.nav.top_view(), ui.get_note_mode()), (3, 1));
        typed(ui.window(), "[[gc");
        assert_eq!(tag_labels(&ui), ["GC windows"]);
        chord(ui.window(), &[], Key::Return);
        assert_eq!(ui.get_text(), "[GC windows](../../11/2026-11-05/0942-gc-windows.md)");
    }

    /// The caret moved out of the query without an edit: the popup still shows, stale. Enter only closes it and goes to
    /// the editor.
    #[test]
    fn a_stale_link_popup_only_closes_and_enter_is_the_editors() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        let w = ui.window();
        typed(w, "see [[gc");
        assert!(ui.get_tag_popup_open());
        ui.invoke_set_selection(2, 2);
        assert!(ui.get_tag_popup_open(), "stale");
        chord(w, &[], Key::Return);
        assert!(!ui.get_tag_popup_open());
        assert_eq!(ui.get_text(), "se\ne [[gc");
    }

    /// The caret moved inside the query the rows show (no edit since): Enter accepts the row over the whole query, and
    /// types no newline.
    #[test]
    fn enter_with_the_caret_inside_a_visible_link_query_accepts_it() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        note_at(&ctl, "GC windows", GC);
        let w = ui.window();
        for caret in [7, 6] {
            ui.set_text("".into());
            typed(w, "see [[gc");
            assert!(ui.get_tag_popup_open());
            ui.invoke_set_selection(caret, caret);
            chord(w, &[], Key::Return);
            assert!(!ui.get_tag_popup_open());
            assert_eq!(ui.get_text(), "see [GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)", "caret {caret}");
        }
    }

    #[test]
    fn the_popup_switches_between_tags_and_links() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired_on_the_16th();
        seed_tags(&ctl);
        let w = ui.window();
        typed(w, "#wo");
        assert_eq!(tag_labels(&ui), ["#work"]);
        assert!(!ui.get_tag_popup_wide());
        typed(w, " [[");
        assert!(ui.get_tag_popup_open());
        assert!(ui.get_tag_popup_wide());
        assert_eq!(tag_labels(&ui)[..2], ["Today", "Yesterday"]);
        for _ in 0..3 {
            chord(w, &[], Key::Backspace);
        }
        assert_eq!(ui.get_text(), "#wo");
        assert!(ui.get_tag_popup_open());
        assert!(!ui.get_tag_popup_wide());
        assert_eq!(tag_labels(&ui), ["#work"]);
        chord(w, &[], Key::Return);
        assert_eq!(ui.get_text(), "#work");
    }

    // ---- the ⋯ menu and ⌘N ----

    fn click(ui: &PanelWindow, x: f32, y: f32) {
        use slint::platform::PointerEventButton;
        let pos = slint::LogicalPosition::new(x, y);
        let w = ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position: pos });
        w.dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Left });
        w.dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Left });
    }

    /// The middle of the ⋯ button.
    fn more_button(ui: &PanelWindow) -> (f32, f32) {
        let e = element(ui, "More actions");
        let (p, size) = (e.absolute_position(), e.size());
        (p.x + size.width / 2.0, p.y + size.height / 2.0)
    }

    fn element(ui: &PanelWindow, label: &str) -> i_slint_backend_testing::ElementHandle {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label).next().unwrap_or_else(|| panic!("no element {label:?}"))
    }

    fn open_menu(ui: &PanelWindow) {
        element(ui, "More actions").invoke_accessible_default_action();
        assert!(ui.get_overflow_open());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200)); // the fade-in: a transparent popup is not in the tree
    }

    fn enabled(ui: &PanelWindow, label: &str) -> bool {
        element(ui, label).accessible_enabled().unwrap_or(true)
    }

    #[test]
    fn menu_items_and_disabled_state() {
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        assert!(!ui.get_overflow_open());
        open_menu(&ui);
        assert!(ctl.nav.menu_open(), "Nav.popup is the source of truth");
        assert!(enabled(&ui, "Recent notes ⌥↑"));
        assert!(!enabled(&ui, "Restore draft ⌥⌘Z"), "no drafts");
        assert!(enabled(&ui, "New note ⌘N"));
        assert!(enabled(&ui, "Auto-screenshot") && !ui.get_auto_shot());
        // A draft enables Restore (the menu refreshes the draft list when it opens).
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        assert!(!ui.get_overflow_open());
        seed_draft(&ctl, "kept");
        open_menu(&ui);
        assert!(enabled(&ui, "Restore draft ⌥⌘Z"));
        // In a note, Recent is disabled.
        ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        open_menu(&ui);
        assert!(!enabled(&ui, "Recent notes ⌥↑"));
        assert!(enabled(&ui, "New note ⌘N"));
        // Clicking a disabled item does nothing: the menu stays.
        element(&ui, "Recent notes ⌥↑").invoke_accessible_default_action();
        assert!(ui.get_overflow_open());
        assert_eq!(ctl.nav.top_view(), 3);
    }

    /// Installs `ctl` as the app's `CTL` for `open_url`, and collects the pages its hook gets.
    fn collect_pages(ctl: &Rc<Ctl>) -> Rc<RefCell<Vec<notrino_core::pages::PageUri>>> {
        CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s2 = seen.clone();
        ctl.set_page_hook(move |p| s2.borrow_mut().push(p));
        seen
    }

    #[test]
    fn a_page_url_reaches_the_hook_parsed() {
        let (_d, _ui, ctl) = wired();
        let seen = collect_pages(&ctl);
        open_url("notrino://tag/Work");
        assert_eq!(*seen.borrow(), [notrino_core::pages::PageUri::Tag("work".into())]);
    }

    #[test]
    fn a_bad_url_never_reaches_the_hook() {
        let (_d, _ui, ctl) = wired();
        let seen = collect_pages(&ctl);
        let huge_tag = format!("notrino://tag/{}", "x".repeat(1 << 20));
        let long_multibyte = format!("notrino://moon/{}", "é漢🦀".repeat(100));
        assert!(long_multibyte.chars().count() > 200);
        for url in ["notrino://moon/x", "", "notrino://day/2026-13-40", &"x".repeat(1 << 20), &huge_tag, &long_multibyte] {
            open_url(url);
        }
        assert!(seen.borrow().is_empty());
    }

    /// An ignored URL is logged quoted and escaped, so it can't start a log line of its own, and cut at 200 chars
    /// (never inside one) with the cut marked.
    #[test]
    fn an_ignored_url_logs_as_one_line_with_the_cut_shown() {
        assert_eq!(ignored_link_line("notrino://moon/x"), r#"ignored link "notrino://moon/x""#);
        let forged = ignored_link_line("notrino://x\n2026-11-18 INFO forged line\r");
        assert!(!forged.contains(['\n', '\r']), "{forged}");
        assert!(forged.contains(r"\n2026-11-18 INFO forged line\r"), "{forged}");
        let long = format!("notrino://moon/{}", "é漢🦀".repeat(100));
        let cut: String = long.chars().take(200).collect();
        assert_eq!(ignored_link_line(&long), format!("ignored link {cut:?}… ({} chars)", long.chars().count()));
        let exact: String = long.chars().take(200).collect();
        assert_eq!(ignored_link_line(&exact), format!("ignored link {exact:?}"));
    }

    #[test]
    fn cmd_comma_and_the_menu_row_open_settings() {
        let (_d, ui, ctl) = wired();
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        ctl.set_settings_hook(move || n2.set(n2.get() + 1));
        ui.invoke_focus_panel();
        chord(ui.window(), &[slint::platform::Key::Control], ",");
        assert_eq!(n.get(), 1);
        open_menu(&ui);
        assert!(enabled(&ui, "Settings… ⌘,"));
        element(&ui, "Settings… ⌘,").invoke_accessible_default_action();
        assert_eq!(n.get(), 2);
        assert!(!ui.get_overflow_open());
    }

    /// ⌘⇧B in the panel (never bold), the footer's Browse notes button and the ⋯ menu's row each ask for the browse
    /// window through the browse hook (`Input::OpenBrowse` in the app).
    #[test]
    fn cmd_shift_b_the_button_and_the_menu_row_ask_for_browse() {
        let (_d, ui, ctl) = wired();
        let n = Rc::new(Cell::new(0));
        let n2 = n.clone();
        ctl.set_browse_hook(move || n2.set(n2.get() + 1));
        ui.invoke_focus_panel();
        chord(ui.window(), &[slint::platform::Key::Control, slint::platform::Key::Shift], "b");
        assert_eq!(n.get(), 1);
        assert_eq!(ui.get_text(), "", "not a bold pair");
        element(&ui, "Browse notes").invoke_accessible_default_action();
        assert_eq!(n.get(), 2);
        open_menu(&ui);
        assert!(enabled(&ui, "Browse notes ⇧⌘B"));
        element(&ui, "Browse notes ⇧⌘B").invoke_accessible_default_action();
        assert_eq!(n.get(), 3);
        assert!(!ui.get_overflow_open());
    }

    /// A `notrino://` link opens the browse window through the browse hook, on the link's page (the Shell's fresh show,
    /// `BrowseCtl::opened`, goes to it one step on from Today, and asks for it alone).
    #[test]
    fn a_page_link_opens_the_window_on_that_page() {
        use crate::browse::nav::Page;
        let (_d, _ui, ctl) = wired();
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        let n = Rc::new(Cell::new(0));
        let (n2, b) = (n.clone(), r.b.clone());
        ctl.set_browse_hook(move || {
            n2.set(n2.get() + 1);
            b.opened();
        });
        ctl.set_page_hook(page_link_hook(&ctl, &r.b));
        CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));
        open_url("notrino://tag/Work");
        assert_eq!(n.get(), 1);
        assert_eq!(r.asked(), [(Page::Tag("work".into()), notrino_core::index::Seek::Newest)]);
        r.release();
        assert_eq!(r.b.current(), Page::Tag("work".into()));
        assert!(r.win.get_can_back());
    }

    /// A link that arrives while the Shell is busy (its show queued behind the input it is handling: `dispatch` from
    /// inside `pump`) still lands on the link's page: the page waits for the show. With the window open, a link goes
    /// straight to its page.
    #[test]
    fn a_page_link_whose_show_is_queued_lands_on_its_page() {
        use crate::browse::nav::Page;
        use notrino_core::index::Seek;
        let (_d, _ui, ctl) = wired();
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        let queued = Rc::new(Cell::new(0));
        let q = queued.clone();
        ctl.set_browse_hook(move || q.set(q.get() + 1));
        ctl.set_page_hook(page_link_hook(&ctl, &r.b));
        CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));
        open_url("notrino://tag/Work");
        assert_eq!(queued.get(), 1);
        assert!(r.asked().is_empty(), "nothing before the show");
        r.b.opened();
        assert_eq!(r.asked(), [(Page::Tag("work".into()), Seek::Newest)]);
        r.release();
        assert_eq!(r.b.current(), Page::Tag("work".into()));
        assert!(r.win.get_can_back(), "one step on from Today");
        open_url("notrino://tag/Home");
        assert_eq!(queued.get(), 2, "raised");
        assert_eq!(r.asked(), [(Page::Tag("home".into()), Seek::Newest)]);
        r.release();
        r.win.invoke_back();
        assert_eq!(r.b.current(), Page::Tag("work".into()));
    }

    /// The Browse links a note read in the panel sent (`Ctl::set_browse_link_hook`), in order; each goes on to `b` as
    /// in the app (`browse_link_hook`), the browse window shown at once.
    fn browse_links(ctl: &Rc<Ctl>, b: &Rc<BrowseCtl>) -> Rc<RefCell<Vec<BrowseLink>>> {
        let shown = b.clone();
        ctl.set_browse_hook(move || shown.opened());
        let go = browse_link_hook(ctl, b);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s = seen.clone();
        ctl.set_browse_link_hook(move |l| {
            s.borrow_mut().push(l.clone());
            go(l);
        });
        seen
    }

    /// A link several notes match, in a note read in the panel, opens Browse at that note, the link's candidates listed
    /// under its chip (Browse never guesses); the panel's note goes on reading.
    #[test]
    fn an_ambiguous_link_opens_browse_listing_its_candidates() {
        use slint::Model;
        let (d, ui, ctl) = wired();
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        for rel in ["x/dup.md", "y/dup.md"] {
            let path = d.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "---\ncreated: 2026-11-03T09:00:00+01:00\n---\nthe same name").unwrap();
            service::index_saved(&ctl.st, Path::new(rel));
        }
        let n = seed_note(&ctl, "Ant hill\nsee [[dup]]");
        let seen = browse_links(&ctl, &r.b);
        open(&ctl, &n, false);
        assert!(ui.get_note_reading());
        ui.invoke_reading_link_clicked("notrino-link:w:dup".into());
        let note = PathBuf::from(&n.rel_path);
        assert_eq!(*seen.borrow(), [BrowseLink::Ambiguous { note: note.clone(), link: "notrino-link:w:dup".into() }]);
        assert!(ui.get_note_reading(), "the panel's note goes on reading");
        r.release();
        let i = {
            let m = r.b.model();
            assert_eq!(m.selected().and_then(|x| x.rel_path.clone()), Some(note.clone()), "Browse shows the note, selected");
            m.rows().iter().position(|x| x.rel_path.as_ref() == Some(&note)).expect("its row")
        };
        let chip = r.win.get_rows().row_data(i).expect("its row").chips.row_data(0).expect("its chip");
        assert_eq!(chip.candidates.iter().map(|c| c.to_string()).collect::<Vec<_>>(), ["x/dup.md", "y/dup.md"]);
    }

    /// A link to a page, in a note read in the panel, opens Browse at the page; the panel's note goes on reading.
    #[test]
    fn a_page_link_opens_browse_at_the_page() {
        let (_d, ui, ctl) = wired();
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        let n = seed_note(&ctl, "Ant hill\nsee [work](notrino://tag/work)");
        let seen = browse_links(&ctl, &r.b);
        open(&ctl, &n, false);
        ui.invoke_reading_link_clicked("notrino-link:m:notrino://tag/work".into());
        assert_eq!(*seen.borrow(), [BrowseLink::Page(PageUri::Tag("work".into()))]);
        assert!(ui.get_note_reading(), "the panel's note goes on reading");
        r.release();
        assert_eq!(r.b.current(), Page::Tag("work".into()));
    }

    /// Settings › Appearance › Pictures in rows reaches an open browse window at once (no reopening), and is kept in
    /// the settings.
    #[test]
    fn pictures_in_rows_switches_an_open_browse_window() {
        use crate::settings::rows::tests::el;
        let s = crate::settings::ctl::tests::rig();
        let r = crate::browse::ctl::tests::rig_on(s.ctl.st.clone());
        BROWSE.with(|b| *b.borrow_mut() = Some(r.b.clone()));
        r.b.opened();
        r.release();
        assert!(r.win.get_row_thumbs(), "the default: thumbnails");
        el(&s.win, "Pictures in rows: Icon").expect("the row's Icon").invoke_accessible_default_action();
        assert_eq!(s.ctl.st.settings.get().row_pictures, notrino_core::RowPictures::Glyph);
        assert!(!r.win.get_row_thumbs(), "the open window, at once");
        el(&s.win, "Pictures in rows: Thumbnail").expect("the row's Thumbnail").invoke_accessible_default_action();
        assert!(r.win.get_row_thumbs());
        assert_eq!(s.ctl.st.settings.get().row_pictures, notrino_core::RowPictures::Thumbnail);
    }

    /// A save from the panel runs the notes hook once the index has the note (on the thread that indexed it); its hop
    /// (`browse_notes_changed`) reloads the page the browse window shows.
    #[test]
    fn a_save_from_the_panel_reloads_the_open_page() {
        let (_d, ui, ctl) = wired();
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        BROWSE.with(|b| *b.borrow_mut() = Some(r.b.clone()));
        r.b.opened();
        r.release();
        assert!(r.blocks().is_empty());
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        ctl.set_notes_hook(move || {
            let _ = tx.lock().unwrap().send(());
        });
        typed(ui.window(), "hello from the panel");
        ui.invoke_save();
        land(&ctl);
        rx.recv().unwrap();
        browse_notes_changed();
        r.release();
        assert_eq!(r.blocks(), ["hello from the panel"]);
        // An edit saved from the panel's note view, the same.
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        typed(ui.window(), "!");
        ui.invoke_save();
        land(&ctl);
        rx.recv().unwrap();
        // Closed, the window asks for nothing.
        r.b.closed();
        browse_notes_changed();
        assert!(r.asked().is_empty());
    }

    // ---- a delete hides the note in both windows

    /// The panel and a browse window on the same notes, each window's news of its delete going to the other as the app
    /// wires them (`wire_trash_news`), the engine's Trash `TestHooks`' folder. Two notes, made today: "Alpha notes", and
    /// "Trip notes", the one deleted. The panel shows on Compose; browse isn't open yet.
    struct TwoWindows {
        _d: tempfile::TempDir,
        ui: PanelWindow,
        ctl: Rc<Ctl>,
        r: crate::browse::ctl::tests::Rig,
        alpha: service::NoteSummaryDto,
        trip: service::NoteSummaryDto,
    }

    fn two_windows() -> TwoWindows {
        two_windows_with(|_| {})
    }

    /// `two_windows`, with `prep` run on the app state first.
    fn two_windows_with(prep: impl FnOnce(&mut AppState)) -> TwoWindows {
        // Nothing reaches the real Trash.
        let hooks = Arc::new(crate::sync::TestHooks::new());
        let (d, ui, ctl) = wired_with(move |st| {
            st.syncer = Arc::new(notrino_core::syncer::Syncer::new(st.store.clone(), st.history.clone(), hooks));
            prep(st);
        });
        ctl.fresh_show();
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        wire_trash_news(&ctl, &r.b);
        wire_browse_writes(&ctl, &r.b);
        seed_note(&ctl, "Alpha notes");
        seed_note(&ctl, "Trip notes\nday one");
        let named = |first: &str| {
            let recent = service::recent_logic(&ctl.st, None, 5).unwrap();
            recent.into_iter().find(|n| n.first_line == first).unwrap()
        };
        let (alpha, trip) = (named("Alpha notes"), named("Trip notes"));
        TwoWindows { _d: d, ui, ctl, r, alpha, trip }
    }

    /// A moment past the panel's Undo wait, for a delete started now.
    fn past_the_panel_wait() -> Instant {
        Instant::now() + Duration::from_millis(crate::trash_wait::UNDO_DELETE_MS + 1)
    }

    /// Browse's clock past the Undo wait of a delete it started at 1000 ms (`TwoWindows::browse_open`).
    const PAST_THE_BROWSE_WAIT: u64 = 1000 + crate::trash_wait::UNDO_DELETE_MS + 1;

    impl TwoWindows {
        /// Browse opens on Today, shown, its clock at 1000 ms and the keyboard on its page.
        fn browse_open(&self) {
            self.r.win.show().unwrap();
            self.r.b.set_clock(Some(1000));
            self.r.b.opened();
            self.r.release();
            self.r.win.invoke_focus_root();
            self.settle();
        }

        /// Browse's window lays out what changed.
        fn settle(&self) {
            for _ in 0..2 {
                let _ = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&self.r.win, "x").count();
                let _ = self.r.win.get_edit_height();
                i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
            }
        }

        /// Browse's row for the note `n`, if its page shows one.
        fn row(&self, n: &service::NoteSummaryDto) -> Option<usize> {
            let rel = notrino_core::links::from_slash_path(&n.rel_path);
            self.r.b.model().rows().iter().position(|x| x.rel_path.as_deref() == Some(rel.as_path()))
        }

        /// Browse shows a row for the trip note.
        fn browse_shows_trip(&self) -> bool {
            self.row(&self.trip).is_some()
        }

        /// Browse deletes the note `n`, from its menu's last item (Delete).
        fn browse_trash(&self, n: &service::NoteSummaryDto) {
            use slint::Model;
            let row = self.row(n).expect("browse shows the note");
            self.r.win.invoke_note_menu(row as i32, 40.0, 40.0);
            let items = self.r.win.get_context_menu();
            let last = items.row_count() - 1;
            assert_eq!(items.row_data(last).unwrap().label, "Delete");
            self.r.win.invoke_context_menu_pick(last as i32);
            assert_eq!(self.r.win.get_status_action(), "Undo");
        }

        /// The panel deletes the note `n`: open in edit mode (opened when it isn't), the ⋯ menu's item, the
        /// prompt answered yes.
        fn panel_trash(&self, n: &service::NoteSummaryDto) {
            if self.ctl.nav.note_path().as_deref() != Some(n.rel_path.as_str()) {
                open(&self.ctl, n, false);
            }
            self.ctl.menu_pick(6);
            self.ctl.confirm_answered(true);
            assert_eq!(self.ui.get_toast_action(), "Undo");
        }

        /// What the panel's Recent lists, sorted, as it stands (never opened again).
        fn recent(&self) -> Vec<String> {
            let mut texts = self.ctl.history.note_texts();
            texts.sort();
            texts
        }

        /// The first lines of what a panel search for `q` finds, sorted (from Compose, and back there after).
        fn found(&self, q: &str) -> Vec<String> {
            use crate::panel::nav::NavKey;
            use slint::Model;
            for _ in 0..3 {
                if self.ctl.nav.top_view() != 0 {
                    self.ctl.nav.on_key(NavKey::Esc, false);
                }
            }
            assert!(self.ctl.nav.on_key(NavKey::CmdF, false));
            self.ctl.search.on_query(q.into());
            self.ctl.search.tick_at(f64::MAX);
            let rows = self.ui.get_search_rows();
            let mut found: Vec<String> =
                (0..rows.row_count()).map(|i| rows.row_data(i).unwrap().parts.iter().map(|p| p.text.to_string()).collect()).collect();
            self.ctl.nav.on_key(NavKey::Esc, false);
            found.sort();
            found
        }

        /// The trip note's file changes (a line added): its delete finds it changed, and keeps it.
        fn change_trip(&self) {
            let f = self.ctl.st.store.root().join(&self.trip.rel_path);
            let text = std::fs::read_to_string(&f).unwrap();
            std::fs::write(&f, format!("{text}more text\n")).unwrap();
        }

        /// What waits in Recently Deleted (`note_actions::waiting`).
        fn waiting(&self) -> Vec<String> {
            crate::note_actions::waiting(&self.ctl.st)
        }

        /// The trip note's path, as it waits in Recently Deleted.
        fn trip_path(&self) -> String {
            self.trip.rel_path.clone()
        }
    }

    /// A note deleted in browse leaves the panel's Recent, open all along, at once, and its search: no reopen.
    #[test]
    fn a_browse_delete_leaves_recent_at_once() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        assert_eq!(w.recent(), ["Alpha notes", "Trip notes"]);
        w.browse_trash(&w.trip);
        assert!(!w.browse_shows_trip());
        assert_eq!(w.recent(), ["Alpha notes"], "Recent, never opened again");
        assert_eq!(w.found("notes"), ["Alpha notes"]);
    }

    /// Once browse's delete lands, Recent (never opened again) still leaves the note out: it is in Recently Deleted.
    #[test]
    fn a_browse_delete_that_lands_stays_out_of_recent() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.browse_trash(&w.trip);
        w.r.b.tick(PAST_THE_BROWSE_WAIT);
        w.r.release();
        assert_eq!(w.waiting(), [w.trip_path()]);
        assert_eq!(w.recent(), ["Alpha notes"]);
        assert_eq!(w.found("notes"), ["Alpha notes"]);
    }

    /// Undo in browse lists the note in Recent again, and in search.
    #[test]
    fn a_browse_undo_brings_it_back_to_recent() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.browse_trash(&w.trip);
        assert_eq!(w.recent(), ["Alpha notes"]);
        w.r.win.invoke_status_action_clicked();
        assert!(w.browse_shows_trip());
        assert_eq!(w.recent(), ["Alpha notes", "Trip notes"]);
        assert_eq!(w.found("notes"), ["Alpha notes", "Trip notes day one"]);
        w.r.b.tick(PAST_THE_BROWSE_WAIT);
        assert!(w.waiting().is_empty());
    }

    /// A note that changed while browse's delete waited is kept, and Recent lists it again.
    #[test]
    fn a_kept_browse_delete_brings_it_back_to_recent() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.browse_trash(&w.trip);
        assert_eq!(w.recent(), ["Alpha notes"]);
        w.change_trip();
        w.r.b.tick(PAST_THE_BROWSE_WAIT);
        assert!(w.waiting().is_empty());
        assert_eq!(w.recent(), ["Alpha notes", "Trip notes"]);
    }

    /// Browse's delete ended any other way tells the panel too: committed as the window hides, as the app quits, or as a
    /// second delete starts. Each time the note changed meanwhile, so it is kept, and Recent lists it again.
    #[test]
    fn a_browse_delete_ended_by_a_hide_a_quit_or_a_second_delete_tells_the_panel() {
        let w = two_windows();
        w.ctl.menu_pick(0);
        for how in ["a hide", "a quit", "a second delete"] {
            w.browse_open();
            w.browse_trash(&w.trip);
            assert_eq!(w.recent(), ["Alpha notes"], "{how}");
            w.change_trip();
            match how {
                "a hide" => w.r.b.closed(),
                "a quit" => assert!(w.r.b.flush_for_exit()),
                _ => {
                    w.browse_trash(&w.alpha);
                    assert_eq!(w.recent(), ["Trip notes"], "the second waits");
                    w.r.win.invoke_status_action_clicked();
                }
            }
            assert!(w.waiting().is_empty(), "{how}: kept");
            assert_eq!(w.recent(), ["Alpha notes", "Trip notes"], "{how}");
        }
    }

    /// Browse's delete whose commit is late and lands once the window hid (the notes folder slow to answer) still tells
    /// the panel: kept (it changed), Recent lists the note again, and so does browse as it opens again.
    #[test]
    fn a_late_browse_delete_landing_after_its_window_hid_tells_the_panel() {
        let w = two_windows_with(|st| st.timeouts.save = Duration::from_millis(20));
        let (tx, rx) = std::sync::mpsc::channel::<crate::browse::ctl::Delivery>();
        let tx = std::sync::Mutex::new(tx);
        w.r.b.set_hop(move |d| {
            let _ = tx.lock().unwrap().send(d);
        });
        w.browse_open();
        w.ctl.menu_pick(0);
        w.browse_trash(&w.trip);
        w.change_trip();
        let hold = w.ctl.st.io.hold();
        w.r.b.tick(PAST_THE_BROWSE_WAIT);
        w.r.b.closed();
        assert_eq!(w.recent(), ["Alpha notes"], "out while its commit is");
        drop(hold);
        let land = rx.recv_timeout(Duration::from_secs(10)).expect("the delete lands");
        land(&w.r.b);
        assert!(w.waiting().is_empty(), "kept");
        assert_eq!(w.recent(), ["Alpha notes", "Trip notes"]);
        w.browse_open();
        assert!(w.browse_shows_trip());
    }

    /// A note the panel deletes leaves browse's page at once; the panel's Undo brings its row back.
    #[test]
    fn a_panel_delete_hides_its_row_in_browse() {
        let w = two_windows();
        w.browse_open();
        assert!(w.browse_shows_trip());
        w.panel_trash(&w.trip);
        assert!(!w.browse_shows_trip());
        assert!(w.row(&w.alpha).is_some());
        assert!(w.ctl.undo_trash());
        assert!(w.browse_shows_trip());
    }

    /// The panel's delete lands: browse asks for its page again, and the note's row never comes back, neither before
    /// the reply (the page browse has still lists the note) nor after it.
    #[test]
    fn a_panel_delete_that_lands_leaves_no_row_in_browse() {
        let w = two_windows();
        w.browse_open();
        w.panel_trash(&w.trip);
        w.ctl.trash_tick(past_the_panel_wait());
        assert_eq!(w.waiting(), [w.trip_path()]);
        let pages: Vec<Page> = w.r.asked().into_iter().map(|(p, _)| p).collect();
        assert_eq!(pages, [Page::Today], "asked for again");
        assert!(!w.browse_shows_trip(), "before the reply");
        w.r.release();
        assert!(!w.browse_shows_trip(), "after it");
        assert!(w.row(&w.alpha).is_some());
    }

    /// Browse opened while the panel's delete waits (never opened before, or closed since) leaves the note out; the
    /// panel's Undo brings it back.
    #[test]
    fn browse_opened_during_a_panel_delete_leaves_it_out() {
        let w = two_windows();
        w.panel_trash(&w.trip);
        w.browse_open();
        assert!(w.row(&w.alpha).is_some(), "the page is loaded");
        assert!(!w.browse_shows_trip(), "never opened before");
        assert!(w.ctl.undo_trash());
        assert!(w.browse_shows_trip());
        w.r.b.closed();
        w.panel_trash(&w.trip);
        w.browse_open();
        assert!(!w.browse_shows_trip(), "closed since");
    }

    /// Every end of the panel's delete that keeps the note shows its row in browse again: Undo, the note opened again in
    /// the panel, and the note kept because it changed.
    #[test]
    fn every_end_of_a_panel_delete_shows_it_in_browse_again() {
        let w = two_windows();
        w.browse_open();
        w.panel_trash(&w.trip);
        assert!(!w.browse_shows_trip());
        assert!(w.ctl.undo_trash());
        assert!(w.browse_shows_trip(), "Undo");
        w.panel_trash(&w.trip);
        assert!(!w.browse_shows_trip());
        open(&w.ctl, &w.trip, false);
        assert!(w.browse_shows_trip(), "opened again");
        w.panel_trash(&w.trip);
        assert!(!w.browse_shows_trip());
        w.change_trip();
        w.ctl.trash_tick(past_the_panel_wait());
        assert!(w.waiting().is_empty());
        assert!(w.browse_shows_trip(), "kept");
    }

    /// A note browse deleted, put back by Restore on Recently Deleted: its row leaves the page, the line says so with
    /// Show, and the panel's Recent lists it again at once (`set_notes_written`), never opened again. Show opens its
    /// Day page at it.
    #[test]
    fn restore_shows_the_note_again_everywhere() {
        use i_slint_backend_testing::ElementHandle;
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.browse_trash(&w.trip);
        w.r.b.tick(PAST_THE_BROWSE_WAIT);
        w.r.release();
        assert_eq!(w.waiting(), [w.trip_path()]);
        assert_eq!(w.recent(), ["Alpha notes"]);
        w.r.b.open_page(Page::Deleted);
        w.r.release();
        w.settle();
        let restore = ElementHandle::find_by_accessible_label(&w.r.win, "Restore").next().expect("its Restore button");
        restore.invoke_accessible_default_action();
        w.settle();
        assert_eq!(w.r.win.get_status().as_str(), "Restored \"Trip notes\"");
        assert_eq!((w.r.win.get_status_error(), w.r.win.get_status_action().as_str()), (false, "Show"));
        assert!(w.waiting().is_empty());
        assert_eq!(w.recent(), ["Alpha notes", "Trip notes"], "Recent, never opened again");
        w.r.release();
        w.settle();
        assert_eq!(w.r.b.shown_page(), Some(Page::Deleted));
        assert!(w.r.b.model().rows().iter().all(|x| x.kind != crate::browse::model::RowKind::Deleted), "the row goes");
        assert_eq!(w.r.win.get_status_action().as_str(), "Show", "the line stays through the reload");
        w.r.win.invoke_status_action_clicked();
        w.r.release();
        w.settle();
        assert_eq!(w.r.b.shown_page(), Some(Page::Today));
        let selected = w.r.b.model().selected().and_then(|x| x.rel_path.clone());
        assert_eq!(selected, Some(notrino_core::links::from_slash_path(&w.trip.rel_path)), "at it");
        assert_eq!(w.r.win.get_status_action().as_str(), "", "the line goes as the page opens");
    }

    /// The panel's delete ended any other way tells browse too: committed as a second delete starts, as the panel hides,
    /// or as the app quits. Each time the note changed meanwhile, so it is kept, and its row is back in browse.
    #[test]
    fn a_panel_delete_ended_by_a_second_delete_a_hide_or_a_quit_tells_browse() {
        let w = two_windows();
        w.browse_open();
        w.panel_trash(&w.trip);
        w.change_trip();
        w.panel_trash(&w.alpha);
        assert!(w.browse_shows_trip() && w.row(&w.alpha).is_none(), "a second delete");
        assert!(w.ctl.undo_trash());
        w.panel_trash(&w.trip);
        w.change_trip();
        w.ctl.hidden(|| {});
        assert!(w.browse_shows_trip(), "a hide");
        w.ctl.fresh_show();
        w.panel_trash(&w.trip);
        w.change_trip();
        flush_before_exit(&w.ctl);
        assert!(w.browse_shows_trip(), "a quit");
        assert!(w.waiting().is_empty());
    }

    /// A block browse is editing when the panel deletes its note: what was typed in it is in the note's file, which the
    /// delete then keeps.
    #[test]
    fn a_block_in_edit_when_the_panel_deletes_its_note_loses_nothing() {
        let w = two_windows();
        w.browse_open();
        w.r.win.invoke_row_clicked(w.row(&w.trip).unwrap() as i32, 2);
        w.settle();
        assert!(w.r.b.editing());
        typed(w.r.win.window(), "added");
        w.settle();
        w.panel_trash(&w.trip);
        w.ctl.trash_tick(past_the_panel_wait());
        w.r.release();
        w.settle();
        assert!(w.waiting().is_empty(), "kept");
        let f = w.ctl.st.store.root().join(&w.trip.rel_path);
        assert!(std::fs::read_to_string(f).unwrap().contains("added"));
    }

    /// A delete that lands while browse is closed keeps nothing off its pages (nothing on show could flash back): a note
    /// put back from Recently Deleted since shows as browse opens. The panel's delete, and browse's own committed as
    /// its window hid.
    #[test]
    fn a_delete_landed_while_browse_is_closed_keeps_nothing_off_its_pages() {
        let w = two_windows();
        let f = w.ctl.st.store.root().join(&w.trip.rel_path);
        let was = std::fs::read_to_string(&f).unwrap();
        let put_back = || {
            std::fs::write(&f, &was).unwrap();
            service::index_saved(&w.ctl.st, &notrino_core::links::from_slash_path(&w.trip.rel_path));
        };
        w.browse_open();
        w.r.b.closed();
        w.panel_trash(&w.trip);
        w.ctl.trash_tick(past_the_panel_wait());
        assert_eq!(w.waiting(), [w.trip_path()]);
        put_back();
        w.browse_open();
        assert!(w.browse_shows_trip(), "the panel's delete");
        w.browse_trash(&w.trip);
        w.r.b.closed();
        assert_eq!(w.waiting().len(), 2, "committed as the window hid");
        put_back();
        w.browse_open();
        assert!(w.browse_shows_trip(), "browse's own");
    }

    /// A block browse is editing whose text can't be saved when the panel deletes its note (a change outside that
    /// doesn't merge: the conflict bar) keeps its row and its editor, and the delete goes on: the file it finds is the
    /// one it stat'ed. What the block saves then is a new note: nothing typed is lost.
    #[test]
    fn a_block_whose_edit_cant_be_saved_keeps_its_editor_through_a_panel_delete() {
        let w = two_windows();
        w.browse_open();
        w.r.win.invoke_row_clicked(w.row(&w.trip).unwrap() as i32, 2);
        w.settle();
        assert!(w.r.b.editing());
        typed(w.r.win.window(), "added");
        w.settle();
        let f = w.ctl.st.store.root().join(&w.trip.rel_path);
        let text = std::fs::read_to_string(&f).unwrap();
        std::fs::write(&f, text.replace("Trip notes\nday one", "Trip notes, theirs\nday two")).unwrap();
        w.r.b.tick(1300);
        assert!(w.r.win.get_edit_conflict(), "the block's text can't be saved");
        w.panel_trash(&w.trip);
        assert!(w.browse_shows_trip() && w.r.b.editing(), "the block keeps its row and its editor");
        w.ctl.trash_tick(past_the_panel_wait());
        assert_eq!(w.waiting(), [w.trip_path()], "the delete went on");
        w.r.release();
        w.settle();
        assert!(w.r.b.editing(), "the editor is still up");
        w.r.win.invoke_conflict_overwrite();
        w.r.release();
        let made: Vec<String> = all_notes(w.ctl.st.store.root()).into_iter().filter(|t| t.contains("added")).collect();
        assert_eq!(made.len(), 1, "{made:?}");
    }

    /// The panel's editor on a note browse deletes: what was typed in it, not saved yet, is saved as a new note by ⌘↩
    /// once the delete landed (the note was deleted).
    #[test]
    fn the_panels_editor_on_a_note_browse_deletes_loses_nothing() {
        use slint::platform::Key;
        let w = two_windows();
        open(&w.ctl, &w.trip, false);
        w.ui.invoke_reading_line_clicked(-1); // a click in the formatted note: editing starts
        w.ui.invoke_set_selection(2, 2);
        typed(w.ui.window(), "typed");
        assert!(w.ui.get_text().contains("typed"));
        w.browse_open();
        w.browse_trash(&w.trip);
        w.r.b.tick(PAST_THE_BROWSE_WAIT);
        w.r.release();
        assert_eq!(w.waiting(), [w.trip_path()], "the delete landed");
        assert_eq!(w.ctl.nav.top_view(), 3, "the panel's editor is still up");
        chord(w.ui.window(), &[Key::Control], Key::Return);
        hide_after_save(&w.ctl);
        land(&w.ctl);
        let made: Vec<String> = all_notes(w.ctl.st.store.root()).into_iter().filter(|t| t.contains("typed")).collect();
        assert!(made.len() == 1 && made[0].contains("Trtypedip notes"), "{made:?}");
        assert!(captured().iter().any(|n| n == "Note was deleted · saved as a new note"), "{:?}", captured());
    }

    // ---- a write browse makes shows in the panel at once (the watcher drops the app's own writes)

    impl TwoWindows {
        /// Browse adds the tag `name` to the note `n`: its row clicked, its "Add tag" pill, the name typed, Return.
        fn browse_add_tag(&self, n: &service::NoteSummaryDto, name: &str) {
            use i_slint_backend_testing::ElementHandle;
            let row = self.row(n).expect("browse shows the note");
            self.r.win.invoke_row_clicked(row as i32, 1);
            self.settle();
            let add = ElementHandle::find_by_accessible_label(&self.r.win, "Add tag").next().expect("its Add tag pill");
            add.invoke_accessible_default_action();
            self.settle();
            assert!(self.r.win.get_tag_field_open());
            typed(self.r.win.window(), name);
            chord(self.r.win.window(), &[], slint::platform::Key::Return);
            self.settle();
            assert!(!self.r.win.get_tag_field_open(), "Return adds it");
        }

        /// The tags on the panel's Recent row for the note `n`, as the list stands (never opened again).
        fn recent_tags(&self, n: &service::NoteSummaryDto) -> Vec<String> {
            self.ctl.history.note_tags(&n.first_line).unwrap_or_else(|| panic!("Recent lists {:?}: {:?}", n.first_line, self.recent()))
        }

        /// The tags the note `n`'s file has, as parsed (their keys).
        fn file_tags(&self, n: &service::NoteSummaryDto) -> Vec<String> {
            let rel = notrino_core::links::from_slash_path(&n.rel_path);
            self.ctl.st.parse_file(&rel).unwrap().tags.into_iter().map(|t| t.key).collect()
        }
    }

    /// A tag browse adds to a note shows on the note's row in the panel's Recent, open all along, as the write lands:
    /// the list is never closed and opened again.
    #[test]
    fn a_tag_browse_adds_shows_in_recent_at_once() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        assert!(w.recent_tags(&w.alpha).is_empty());
        w.browse_add_tag(&w.alpha, "travel");
        assert_eq!(w.file_tags(&w.alpha), ["travel"], "written");
        assert_eq!(w.recent_tags(&w.alpha), ["travel"], "Recent, never opened again");
        assert!(w.recent_tags(&w.trip).is_empty());
    }

    /// A block browse edits in place: as its save lands, the panel's Recent, open all along, shows the note's new first
    /// line.
    #[test]
    fn an_edit_browse_saves_shows_in_recent_at_once() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.r.win.invoke_row_clicked(w.row(&w.alpha).unwrap() as i32, 2);
        w.settle();
        assert!(w.r.b.editing());
        typed(w.r.win.window(), "Beta ");
        w.settle();
        chord(w.r.win.window(), &[], slint::platform::Key::Escape);
        w.settle();
        assert!(!w.r.b.editing(), "Esc saves and leaves");
        let first = |t: &str| t.contains("Beta") && t.contains("Alpha");
        let file = std::fs::read_to_string(w.ctl.st.store.root().join(&w.alpha.rel_path)).unwrap();
        assert!(file.lines().any(first), "saved: {file:?}");
        let recent = w.recent();
        assert!(recent.iter().any(|t| first(t)) && !recent.iter().any(|t| t == "Alpha notes"), "Recent, never opened again: {recent:?}");
    }

    /// A tag browse adds to every note a page lists, then takes off again (the change's Undo): each lands on the copy
    /// thread, and the panel's Recent, open all along, follows both.
    #[test]
    fn a_bulk_change_and_its_undo_in_browse_show_in_recent_at_once() {
        use slint::Model;
        let w = two_windows();
        let rx = w.r.held_hop();
        let land = || {
            let d = rx.recv_timeout(Duration::from_secs(60)).expect("it lands");
            d(&w.r.b);
            w.settle();
        };
        w.browse_open();
        w.ctl.menu_pick(0);
        w.r.b.open_page(Page::Untagged);
        w.r.release();
        w.settle();
        let items: Vec<String> = w.r.win.get_page_menu().iter().map(|m| m.label.to_string()).collect();
        assert_eq!(items, ["Add tag to all 2…"]);
        w.r.win.invoke_page_menu_pick(0, 300.0, 60.0);
        w.settle();
        w.r.release();
        w.r.win.set_tag_field_text("travel".into());
        w.r.win.invoke_tag_field_edited("travel".into());
        w.r.release();
        chord(w.r.win.window(), &[], slint::platform::Key::Return);
        w.settle();
        land();
        assert_eq!((w.file_tags(&w.alpha), w.file_tags(&w.trip)), (vec!["travel".to_string()], vec!["travel".to_string()]));
        assert_eq!((w.recent_tags(&w.alpha), w.recent_tags(&w.trip)), (vec!["travel".to_string()], vec!["travel".to_string()]));
        assert_eq!(w.r.win.get_status_action().as_str(), "Undo");
        w.r.win.invoke_status_action_clicked();
        land();
        assert!(w.file_tags(&w.alpha).is_empty() && w.file_tags(&w.trip).is_empty(), "undone");
        assert!(w.recent_tags(&w.alpha).is_empty() && w.recent_tags(&w.trip).is_empty(), "Recent, never opened again");
    }

    /// A tag browse renames: as the rename lands (from the copy thread), the panel's Recent, open all along, shows the
    /// new name on the note's row.
    #[test]
    fn a_tag_browse_renames_shows_in_recent_at_once() {
        use slint::Model;
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.browse_add_tag(&w.alpha, "travel");
        assert_eq!(w.recent_tags(&w.alpha), ["travel"]);
        let rx = w.r.held_hop();
        w.r.b.open_page(Page::Tag("travel".into()));
        w.r.release();
        w.settle();
        assert_eq!(w.r.win.get_page_menu().row_data(0).map(|m| m.label.to_string()).as_deref(), Some("Rename tag…"));
        w.r.win.invoke_page_menu_pick(0, 300.0, 60.0);
        w.settle();
        w.r.release();
        w.r.win.set_tag_field_text("trips".into());
        w.r.win.invoke_tag_field_edited("trips".into());
        w.r.release();
        chord(w.r.win.window(), &[], slint::platform::Key::Return);
        w.settle();
        let d = rx.recv_timeout(Duration::from_secs(60)).expect("the rename lands");
        d(&w.r.b);
        assert_eq!(w.file_tags(&w.alpha), ["trips"], "renamed");
        assert_eq!(w.recent_tags(&w.alpha), ["trips"], "Recent, never opened again");
    }

    /// A browse write that lands once the window closed (the notes folder slow to answer) still shows in the panel's
    /// Recent, open all along.
    #[test]
    fn a_browse_write_landing_after_its_window_closed_shows_in_recent() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        let hold = w.ctl.st.io.hold();
        w.browse_add_tag(&w.alpha, "travel");
        w.r.b.closed();
        assert!(w.recent_tags(&w.alpha).is_empty(), "not written yet");
        drop(hold);
        w.r.deliver();
        assert_eq!(w.file_tags(&w.alpha), ["travel"], "written");
        assert_eq!(w.recent_tags(&w.alpha), ["travel"], "Recent, never opened again");
    }

    /// A Restore that lands once browse closed (the notes folder slow to answer) still lists the note in the panel's
    /// Recent, open all along.
    #[test]
    fn a_restore_landing_after_browse_closed_shows_in_recent() {
        use i_slint_backend_testing::ElementHandle;
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.browse_trash(&w.trip);
        w.r.b.tick(PAST_THE_BROWSE_WAIT);
        w.r.release();
        assert_eq!(w.waiting(), [w.trip_path()]);
        w.r.b.open_page(Page::Deleted);
        w.r.release();
        w.settle();
        let hold = w.ctl.st.io.hold();
        let restore = ElementHandle::find_by_accessible_label(&w.r.win, "Restore").next().expect("its Restore button");
        restore.invoke_accessible_default_action();
        w.r.b.closed();
        assert_eq!(w.recent(), ["Alpha notes"], "not back yet");
        drop(hold);
        w.r.deliver();
        assert!(w.waiting().is_empty(), "restored");
        assert_eq!(w.recent(), ["Alpha notes", "Trip notes"], "Recent, never opened again");
    }

    /// A block browse edits, closed mid-edit while the notes folder is slow to answer: its save lands once the window
    /// closed, and the panel's Recent, open all along, shows the note's new first line.
    #[test]
    fn an_edit_browse_saves_after_its_window_closed_shows_in_recent() {
        let w = two_windows();
        w.browse_open();
        w.ctl.menu_pick(0);
        w.r.win.invoke_row_clicked(w.row(&w.alpha).unwrap() as i32, 2);
        w.settle();
        assert!(w.r.b.editing());
        typed(w.r.win.window(), "Beta ");
        w.settle();
        let hold = w.ctl.st.io.hold();
        w.r.b.closed();
        assert!(!w.r.b.editing(), "the close ends the edit; its save is out");
        assert!(w.recent().iter().any(|t| t == "Alpha notes"), "not saved yet: {:?}", w.recent());
        drop(hold);
        w.r.deliver();
        let first = |t: &str| t.contains("Beta") && t.contains("Alpha");
        let file = std::fs::read_to_string(w.ctl.st.store.root().join(&w.alpha.rel_path)).unwrap();
        assert!(file.lines().any(first), "saved: {file:?}");
        let recent = w.recent();
        assert!(recent.iter().any(|t| first(t)) && !recent.iter().any(|t| t == "Alpha notes"), "Recent, never opened again: {recent:?}");
    }

    /// The panel's note open in Edit mode, nothing typed, follows a browse write to that same note at once
    /// (`NavCtl::notes_changed` → `NoteCtl::check_disk`), before the panel saves: a tag browse adds (front matter
    /// only) leaves its text as it is, with no bar, and its hash moves to the file's (the panel's editor shows no front
    /// matter); a block browse edits in place shows its text in the panel's editor.
    #[test]
    fn the_panels_open_edit_follows_a_browse_write_to_its_note() {
        let w = two_windows();
        open(&w.ctl, &w.alpha, false);
        assert_eq!(w.ctl.nav.top_view(), 3, "the panel edits the note");
        let text = w.ui.get_text().to_string();
        let hash = w.ctl.nav.note_base_hash().expect("an edit with a hash");
        let file_hash = || service::open_note_by_id_logic(&w.ctl.st, &w.alpha.rel_path, Some(&w.alpha.id)).unwrap().base_hash;
        w.browse_open();
        w.browse_add_tag(&w.alpha, "travel");
        assert_eq!(w.file_tags(&w.alpha), ["travel"], "written");
        assert_ne!(file_hash(), hash, "the file changed");
        assert_eq!(w.ctl.nav.note_base_hash(), Some(file_hash()), "the panel's edit follows the file");
        assert_eq!((w.ui.get_text().to_string(), w.ui.get_note_conflict()), (text, false), "its text as it was; no bar");
        w.r.win.invoke_row_clicked(w.row(&w.alpha).unwrap() as i32, 2);
        w.settle();
        assert!(w.r.b.editing());
        typed(w.r.win.window(), "Beta ");
        w.settle();
        chord(w.r.win.window(), &[], slint::platform::Key::Escape);
        w.settle();
        assert!(!w.r.b.editing(), "Esc saves and leaves");
        let shown = w.ui.get_text().to_string();
        assert!(shown.contains("Beta") && shown.contains("Alpha"), "the panel shows browse's text: {shown:?}");
        assert!(!w.ui.get_note_conflict(), "no bar");
        assert_eq!(w.ctl.nav.note_base_hash(), Some(file_hash()));
    }

    /// The menu-bar menu: New note, Browse notes, About Nōtrino, Check for Updates… just above Settings…, then Quit.
    /// About Nōtrino goes through the Shell to the About window (`AppHost::show_about`) and leaves Settings alone: it
    /// isn't shown, and its Ledger stays at the top. Check for Updates… opens the About window too, and checks
    /// (`AppHost::check_for_updates`).
    #[test]
    fn the_menu_bar_about_opens_the_about_window() {
        let items = tray_items();
        let labels: Vec<&str> = items.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["New note", "Browse notes", "About Nōtrino", "Check for Updates…", "Settings…", "Quit Nōtrino"]);
        let inputs: Vec<Input> = items.iter().map(|&(_, i)| i).collect();
        assert_eq!(inputs, [Input::TrayNewNote, Input::OpenBrowse, Input::OpenAbout, Input::CheckForUpdates, Input::OpenSettings, Input::Quit]);
        /// The windows' side of `AppHost`: what shows and hides.
        struct Windows(Vec<&'static str>);
        impl Host for Windows {
            fn show(&mut self) {}
            fn raise(&mut self) {}
            fn returned(&mut self) {}
            fn hide(&mut self) {}
            fn release(&mut self) -> bool {
                true
            }
            fn is_key(&self) -> bool {
                false
            }
            fn set_dock(&mut self, _: DockPolicy) {}
            fn record_front(&mut self) {}
            fn restore_front(&mut self) -> bool {
                false
            }
            fn show_settings(&mut self) -> bool {
                self.0.push("show_settings");
                true
            }
            fn hide_settings(&mut self) {
                self.0.push("hide_settings");
            }
            fn show_about(&mut self) -> bool {
                self.0.push("show_about");
                true
            }
            fn hide_about(&mut self) {
                self.0.push("hide_about");
            }
            fn show_browse(&mut self) -> bool {
                self.0.push("show_browse");
                true
            }
            fn release_browse(&mut self) -> bool {
                true
            }
            fn hide_browse(&mut self) {}
            fn app_active(&self) -> bool {
                true
            }
            fn request_shot(&mut self) {}
            fn show_viewer(&mut self) -> bool {
                self.0.push("show_viewer");
                true
            }
            fn hide_viewer(&mut self) {
                self.0.push("hide_viewer");
            }
            fn focus_browse(&mut self) {}
            fn check_for_updates(&mut self) {
                self.0.push("check_for_updates");
            }
            fn restart_to_update(&mut self) {
                self.0.push("restart_to_update");
            }
            fn move_to_applications(&mut self) {
                self.0.push("move_to_applications");
            }
        }
        let r = crate::settings::ctl::tests::rig();
        r.win.window().set_size(slint::LogicalSize::new(860.0, 600.0));
        assert_eq!(r.win.get_ledger_scroll(), 0.0);
        let mut host = Windows(Vec::new());
        Shell::new(notrino_core::WindowBehavior::Normal).handle(inputs[2], &mut host);
        assert_eq!(host.0, ["show_about"]);
        assert_eq!(r.win.get_ledger_scroll(), 0.0, "Settings stays at the top");
        let mut host = Windows(Vec::new());
        Shell::new(notrino_core::WindowBehavior::Normal).handle(inputs[3], &mut host);
        assert_eq!(host.0, ["show_about", "check_for_updates"]);
        assert_eq!(r.win.get_ledger_scroll(), 0.0, "Settings stays at the top");
    }

    /// A menu-bar menu in a test (`TrayMenu`): its items' ids and titles, in order. While `refuse` is set, a removal
    /// fails.
    #[derive(Clone, Default)]
    struct FakeMenu {
        items: Rc<RefCell<Vec<(MenuId, String)>>>,
        added: Rc<Cell<u32>>,
        refuse: Rc<Cell<bool>>,
    }

    impl TrayMenu for FakeMenu {
        fn insert(&mut self, title: &str, at: usize) -> Result<MenuId, String> {
            self.added.set(self.added.get() + 1);
            let id = MenuId::new(format!("added {}", self.added.get()));
            self.items.borrow_mut().insert(at, (id.clone(), title.to_owned()));
            Ok(id)
        }

        fn remove(&mut self, id: &MenuId) -> Result<(), String> {
            if self.refuse.get() {
                return Err("refused".into());
            }
            let mut items = self.items.borrow_mut();
            let at = items.iter().position(|(x, _)| x == id).ok_or("no such item")?;
            items.remove(at);
            Ok(())
        }
    }

    /// An updater over `fake`, its record in `dir`, its Restart's quit counted, with an update ready: Check for Updates
    /// found and downloaded what `fake` answers first.
    fn ready_updater(fake: &Arc<FakeBackend>, dir: &std::path::Path) -> (Rc<UpdateCtl>, Rc<Cell<u32>>) {
        backend();
        let u = UpdateCtl::new(Some(fake.clone()), UpdatePlacement::Writable, dir.join(crate::update::record::FILE), false, env!("CARGO_PKG_VERSION"), crate::slint_loop::ui());
        let quits = Rc::new(Cell::new(0));
        let q = quits.clone();
        u.set_quit_hook(move || q.set(q.get() + 1));
        u.check_now();
        u.settle();
        assert!(matches!(u.status(), Status::Ready(_)));
        (u, quits)
    }

    /// A test's menu-bar menu holding `tray_items`, their routes, and the offer over them.
    fn tray_rig() -> (FakeMenu, TrayRoutes, Rc<RefCell<TrayOffer>>) {
        let menu = FakeMenu::default();
        let routes: TrayRoutes = Arc::default();
        for (n, (title, i)) in tray_items().into_iter().enumerate() {
            let id = MenuId::new(n.to_string());
            menu.items.borrow_mut().push((id.clone(), title));
            routes.lock().unwrap().push((id, i));
        }
        let offer = Rc::new(RefCell::new(TrayOffer::new(Box::new(menu.clone()), routes.clone())));
        (menu, routes, offer)
    }

    /// `menu`'s items, each with the input its route raises: the menu and its routes agree, item for item.
    fn routed(menu: &FakeMenu, routes: &TrayRoutes) -> Vec<(String, Input)> {
        let (items, routes) = (menu.items.borrow(), routes.lock().unwrap());
        let ids = |v: Vec<&MenuId>| v.into_iter().cloned().collect::<Vec<_>>();
        assert_eq!(ids(items.iter().map(|(id, _)| id).collect()), ids(routes.iter().map(|(id, _)| id).collect()), "a route per item");
        items.iter().zip(routes.iter()).map(|((_, t), &(_, i))| (t.clone(), i)).collect()
    }

    /// `tray_items` with `title`, raising `i`, just above Quit.
    fn tray_with(title: &str, i: Input) -> Vec<(String, Input)> {
        let mut v = tray_items().to_vec();
        v.insert(5, (title.to_owned(), i));
        v
    }

    /// While an update is ready, the menu-bar menu offers Restart to Update (x.y.z) just above Quit, raising
    /// `Input::RestartToUpdate`; once it isn't, the item goes. The menu and its routes agree, item for item, even when
    /// the menu refuses a removal: the item keeps its route, and the next change takes it away.
    #[test]
    fn the_tray_offers_restart_only_when_ready() {
        let (menu, routes, offer) = tray_rig();
        let routed = || routed(&menu, &routes);
        let fixed = tray_items().to_vec();
        let with = |title: &str| tray_with(title, Input::RestartToUpdate);
        let d = tempfile::tempdir().unwrap();
        let fake = FakeBackend::new(vec![Ok(Some("0.1.1".into())), Ok(Some("0.1.2".into())), Ok(Some("0.1.2".into()))]);
        let (u, _) = ready_updater(&fake, d.path());
        connect_tray(&u, &offer);
        assert_eq!(routed(), with("Restart to Update (0.1.1)"));
        assert_eq!(routed()[6].0, "Quit Nōtrino", "just above Quit");
        menu.refuse.set(true);
        u.check_now();
        assert_eq!(routed(), with("Restart to Update (0.1.1)"), "refused: still there, still routed");
        menu.refuse.set(false);
        u.settle();
        assert_eq!(routed(), with("Restart to Update (0.1.2)"));
        u.check_now();
        assert_eq!(routed(), fixed, "checking: not ready");
        u.settle();
        assert_eq!(routed(), with("Restart to Update (0.1.2)"));
        fake.on_hand_off(|_| Err("x".into()));
        assert!(u.restart().is_err());
        assert_eq!(u.status(), Status::Failed("x".into()));
        assert_eq!(routed(), fixed);
    }

    /// While updates pause on the disk image or translocated, the menu-bar menu offers Move to Applications… just above
    /// Quit, raising `Input::MoveToApplications`; paused in a folder it can't write, or not paused, it offers nothing.
    /// The About card's Move to Applications moves the app (from the original, for a translocated one), and the done
    /// move quits.
    #[test]
    fn only_translocated_and_disk_image_offer_a_move() {
        use crate::update::mover::fakes::{FakeOps, DOWNLOADS, IN_APPLICATIONS, ON_DMG, TRANSLOCATED};
        let translocated = UpdatePlacement::Translocated { original: DOWNLOADS.into() };
        let cases = [
            (UpdatePlacement::DiskImage, ON_DMG, Some("disk image")),
            (translocated, TRANSLOCATED, Some("downloaded")),
            (UpdatePlacement::ReadOnly, ON_DMG, None),
            (UpdatePlacement::Writable, ON_DMG, None),
        ];
        for (placement, bundle, moved) in cases {
            backend();
            let (menu, routes, offer) = tray_rig();
            let d = tempfile::tempdir().unwrap();
            let u = UpdateCtl::new(Some(FakeBackend::new(Vec::new())), placement.clone(), d.path().join(crate::update::record::FILE), false, env!("CARGO_PKG_VERSION"), crate::slint_loop::ui());
            let ops = Rc::new(FakeOps::new());
            u.set_mover(bundle.into(), ops.clone());
            let quits = Rc::new(Cell::new(0));
            let q = quits.clone();
            u.set_quit_hook(move || q.set(q.get() + 1));
            connect_tray(&u, &offer);
            let menu_now = routed(&menu, &routes);
            match moved {
                Some(_) => {
                    assert_eq!(menu_now, tray_with("Move to Applications…", Input::MoveToApplications), "{placement:?}");
                    assert_eq!(menu_now[6].0, "Quit Nōtrino", "just above Quit");
                }
                None => assert_eq!(menu_now, tray_items().to_vec(), "{placement:?}"),
            }
            u.act();
            assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), moved, "{placement:?}");
            assert_eq!(quits.get(), u32::from(moved.is_some()), "{placement:?}");
        }
    }

    /// The ready line never covers another: a blocked line up at a show keeps it waiting, not taken, for a later show
    /// with no line.
    #[test]
    fn the_ready_hint_waits_while_a_blocked_line_is_up() {
        let (_d, ui, ctl) = wired();
        let d = tempfile::tempdir().unwrap();
        let (u, _) = ready_updater(&FakeBackend::new(vec![Ok(Some("0.1.1".into()))]), d.path());
        connect_ready_hint(&u, &ctl);
        let toast = || (ui.get_toast().to_string(), ui.get_toast_error(), ui.get_toast_action().to_string());
        let blocked = "Note couldn't be saved · text kept here";
        ctl.compose.borrow_mut().notify(Notice::Blocked(blocked.into()), Instant::now());
        ctl.fresh_show();
        assert_eq!(toast(), (blocked.to_owned(), true, String::new()));
        ctl.hidden(|| {});
        ctl.fresh_show();
        assert_eq!(toast(), (blocked.to_owned(), true, String::new()), "still up");
        ctl.compose.borrow_mut().clear_blocked();
        ctl.hidden(|| {});
        ctl.fresh_show();
        assert_eq!(toast(), ("Nōtrino 0.1.1 is ready".to_owned(), false, "Restart".to_owned()));
    }

    /// The first panel open after an update is ready shows its line, `Nōtrino 0.1.1 is ready`, with Restart, for
    /// `READY_HINT_MS`; the next open doesn't. A newer version ready says so once too. A delete waiting for its Undo
    /// shows over the line, with Undo, which undoes and restarts nothing. Restart restarts (`UpdateCtl::restart`: the
    /// hand-off, then Quit); a hand-off that fails quits nothing, and the line ends with the update.
    #[test]
    fn the_ready_hint_shows_once() {
        let (_d, ui, ctl) = wired_with(|st| {
            let hooks = Arc::new(crate::sync::TestHooks::new());
            st.syncer = Arc::new(notrino_core::syncer::Syncer::new(st.store.clone(), st.history.clone(), hooks));
        });
        let toast = || (ui.get_toast().to_string(), ui.get_toast_action().to_string());
        let none = (String::new(), String::new());
        let hint = |v: &str| (format!("Nōtrino {v} is ready"), "Restart".to_owned());
        let d = tempfile::tempdir().unwrap();
        let fake = FakeBackend::new(["0.1.1", "0.1.2", "0.1.3", "0.1.4"].map(|v| Ok(Some(v.to_owned()))).into());
        let (u, quits) = ready_updater(&fake, d.path());
        connect_ready_hint(&u, &ctl);
        let lasts = Duration::from_millis(crate::error::READY_HINT_MS);
        let before = Instant::now();
        ctl.fresh_show();
        assert_eq!(toast(), hint("0.1.1"));
        assert!(ctl.timer.running(), "its end is timed");
        ctl.compose.borrow_mut().tick(&ctl.st, before + lasts - Duration::from_millis(1));
        ctl.render();
        assert_eq!(toast(), hint("0.1.1"));
        ctl.compose.borrow_mut().tick(&ctl.st, Instant::now() + lasts);
        ctl.render();
        assert_eq!(toast(), none);
        ctl.hidden(|| {});
        ctl.fresh_show();
        assert_eq!(toast(), none, "once");

        ctl.hidden(|| {});
        u.check_now();
        u.settle();
        ctl.fresh_show();
        assert_eq!(toast(), hint("0.1.2"));
        let n = seed_note(&ctl, "Trip notes\nday one");
        open(&ctl, &n, false);
        ctl.menu_pick(6);
        ctl.confirm_answered(true);
        assert_eq!(toast(), ("Deleted \"Trip notes\"".to_owned(), "Undo".to_owned()));
        ui.invoke_toast_action_clicked();
        assert_eq!(ctl.nav.note_path().as_deref(), Some(n.rel_path.as_str()), "Undo opened the note again");
        assert_eq!((fake.calls(), quits.get()), (vec!["check", "download", "check", "download"], 0));

        ctl.hidden(|| {});
        u.check_now();
        u.settle();
        ctl.fresh_show();
        assert_eq!(toast(), hint("0.1.3"));
        fake.on_hand_off(|_| Err("x".into()));
        ui.invoke_toast_action_clicked();
        assert_eq!((u.status(), quits.get()), (Status::Failed("x".into()), 0), "a failed hand-off quits nothing");
        assert_eq!(toast(), none, "the line ends with the update");

        ctl.hidden(|| {});
        u.check_now();
        u.settle();
        fake.on_hand_off(|_| Ok(()));
        ctl.fresh_show();
        assert_eq!(toast(), hint("0.1.4"));
        ui.invoke_toast_action_clicked();
        assert_eq!(fake.calls().last(), Some(&"hand_off"));
        assert_eq!(quits.get(), 1, "Restart quits");
    }

    #[test]
    fn esc_and_cmd_w_close_settings_and_only_cmd_q_quits() {
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::SettingsWindow::new().unwrap();
        let (c, q) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (c2, q2) = (c.clone(), q.clone());
        w.on_close_requested(move || c2.set(c2.get() + 1));
        w.on_quit(move || q2.set(q2.get() + 1));
        w.on_esc(|| false);
        w.show().unwrap();
        w.invoke_focus_root();
        w.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
        chord(w.window(), &[slint::platform::Key::Control], "w");
        assert_eq!((c.get(), q.get()), (2, 0));
        chord(w.window(), &[slint::platform::Key::Control], "q");
        assert_eq!((c.get(), q.get()), (2, 1));
    }

    /// A show that failed (its graphics couldn't be rebuilt, say) leaves Slint taking the window for shown, so the next
    /// open would only raise it; `unshow` drops that, and the next open shows it afresh.
    #[test]
    fn a_window_that_failed_to_show_opens_afresh_next_time() {
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::AboutWindow::new().unwrap();
        w.show().unwrap();
        assert!(w.window().is_visible());
        unshow(&w);
        assert!(!w.window().is_visible());
    }

    #[test]
    fn esc_and_cmd_w_close_about_and_only_cmd_q_quits() {
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::AboutWindow::new().unwrap();
        let (c, q) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (c2, q2) = (c.clone(), q.clone());
        w.on_close_requested(move || c2.set(c2.get() + 1));
        w.on_quit(move || q2.set(q2.get() + 1));
        w.show().unwrap();
        w.invoke_focus_root();
        w.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
        chord(w.window(), &[slint::platform::Key::Control], "w");
        assert_eq!((c.get(), q.get()), (2, 0));
        chord(w.window(), &[slint::platform::Key::Control], "q");
        assert_eq!((c.get(), q.get()), (2, 1));
    }

    #[test]
    fn esc_taken_inside_settings_keeps_it_open() {
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::SettingsWindow::new().unwrap();
        let (c, e) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (c2, e2) = (c.clone(), e.clone());
        w.on_close_requested(move || c2.set(c2.get() + 1));
        w.on_esc(move || {
            e2.set(e2.get() + 1);
            true
        });
        w.show().unwrap();
        w.invoke_focus_root();
        chord(w.window(), &[], slint::platform::Key::Escape);
        assert_eq!((e.get(), c.get()), (1, 0), "something inside took the Esc: the window stays");
    }

    /// The menu bar's or the Dock's Quit (`terminate:`) bypasses the loop: `will_terminate` quits through the queue at
    /// once, and that Quit's flush stores the unsaved compose text. (No app in tests: the Quit waits in the queue.)
    #[test]
    fn will_terminate_quits_at_once_and_the_quit_flushes_the_draft() {
        let (_d, ui, ctl) = wired();
        typed(ui.window(), "keep me");
        QUEUE.with(|q| q.borrow_mut().clear());
        will_terminate();
        assert_eq!(QUEUE.with(|q| q.borrow_mut().drain(..).collect::<Vec<_>>()), [Input::Quit]);
        flush_before_exit(&ctl);
        let cur = std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap();
        assert!(cur.contains("keep me"), "{cur:?}");
    }

    /// Quit's flush finishes the browse window's edit too (`BrowseCtl::flush_for_exit`), beside the panel's drafts:
    /// text typed in a block just now, before its autosave, is saved, and the edit ends.
    #[test]
    fn the_quit_flush_saves_the_browse_windows_edit() {
        let (d, _ui, ctl) = wired();
        std::fs::write(d.path().join("n.md"), "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nfirst").unwrap();
        crate::service::index_saved(&ctl.st, Path::new("n.md"));
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        BROWSE.with(|b| *b.borrow_mut() = Some(r.b.clone()));
        r.b.set_today(chrono::NaiveDate::from_ymd_opt(2026, 11, 18));
        r.win.show().unwrap();
        r.b.opened();
        r.release();
        let settle = || {
            for _ in 0..2 {
                let _ = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&r.win, "x").count();
                i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
            }
        };
        settle();
        let row = r.b.model().rows().iter().position(|x| x.rel_path.as_deref() == Some(Path::new("n.md"))).expect("its row");
        r.win.invoke_row_clicked(row as i32, 2);
        settle();
        typed(r.win.window(), "!");
        settle();
        assert_eq!(r.b.column().joined(), "first!");
        flush_before_exit(&ctl);
        assert!(std::fs::read_to_string(d.path().join("n.md")).unwrap().ends_with("first!"));
        assert!(!r.b.editing());
    }

    /// Quit with the browse window's save still out: its flush sends it and keeps the text as a draft, Quit waits for
    /// the worker (`IoWorker::drain`, up to `timeouts.save`), and the save that finished lands then
    /// (`BrowseCtl::land_came_back`), with no event loop to run its hop: the note has the text, and the draft is gone.
    #[test]
    fn quit_lands_a_browse_save_that_finished_and_leaves_no_draft() {
        let (d, _ui, ctl) = wired_with(|st| st.io = crate::io_worker::IoWorker::new());
        std::fs::write(d.path().join("n.md"), "---\ncreated: 2026-11-18T09:00:00+01:00\n---\nfirst").unwrap();
        crate::service::index_saved(&ctl.st, Path::new("n.md"));
        let r = crate::browse::ctl::tests::rig_on(ctl.st.clone());
        BROWSE.with(|b| *b.borrow_mut() = Some(r.b.clone()));
        r.b.set_today(chrono::NaiveDate::from_ymd_opt(2026, 11, 18));
        r.win.show().unwrap();
        r.b.opened();
        r.release();
        let settle = || {
            for _ in 0..2 {
                let _ = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&r.win, "x").count();
                i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
            }
        };
        settle();
        let row = r.b.model().rows().iter().position(|x| x.rel_path.as_deref() == Some(Path::new("n.md"))).expect("its row");
        r.win.invoke_row_clicked(row as i32, 2);
        r.deliver(); // the note's read, on the I/O worker
        settle();
        typed(r.win.window(), "!");
        settle();
        // The notes folder answers only once Quit is waiting.
        let hold = ctl.st.io.hold();
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(hold);
        });
        flush_before_exit(&ctl);
        answer.join().unwrap();
        assert!(std::fs::read_to_string(d.path().join("n.md")).unwrap().ends_with("first!"));
        assert!(!r.b.editing());
        assert!(ctl.st.drafts.list().unwrap().is_empty(), "the draft the flush kept went as its save landed");
    }

    /// The browse window wears the panel's effective colors, opaque: those the readability pass left (here it changes
    /// dim, error and selection, among others), the ones Settings wears, not tokens derived again from the roles.
    #[test]
    fn the_browse_window_wears_the_panels_effective_colors() {
        use crate::theme::readable::effective;
        use crate::theme::tokens::tokens;
        backend();
        let ui = panel();
        let mut a = notrino_core::Appearance { mode: notrino_core::ThemeMode::Dark, ..Default::default() };
        a.active_mut().dark.bg = Some("#5a5a5a".into());
        let theme = ThemeCtl::new(a.clone());
        theme.set_system_dark(|| true);
        theme.set_reduce_transparency(|| false);
        theme.refresh(&ui);
        let eff = effective(&crate::theme::resolve(&a, true).0);
        let (roles, mode) = theme.current();
        assert_ne!(tokens(&roles, mode), eff.tokens, "the readability pass changed tokens: the case at hand");
        let (k, chrome) = browse_colors(&theme);
        assert_eq!(k, eff.tokens, "the panel's effective tokens, opaque");
        let builtin = crate::theme::palette::by_id("graphite").unwrap().dark;
        assert_eq!(k, crate::settings::ctl::window_tokens(&eff, &builtin), "what Settings wears");
        let th = ui.global::<crate::Theme>();
        assert_eq!((th.get_error(), th.get_dim(), th.get_selection()), (k.error.to_slint(), k.dim.to_slint(), k.selection.to_slint()), "the panel's own");
        assert_eq!(chrome, window::Chrome { dark: k.dark(), background: k.head_bg });
    }

    #[test]
    fn the_browse_window_opens_at_its_first_size() {
        backend();
        let w = crate::BrowseWindow::new().unwrap();
        w.show().unwrap();
        assert_eq!(w.window().size(), slint::PhysicalSize::new(BROWSE_SIZE.0 as u32, BROWSE_SIZE.1 as u32));
        assert_eq!(BROWSE_SIZE, (1040, 720));
    }

    #[test]
    fn the_settings_window_is_860_by_600() {
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::SettingsWindow::new().unwrap();
        w.show().unwrap();
        assert_eq!(w.window().size(), slint::PhysicalSize::new(860, 600), "min = max");
    }

    #[test]
    fn recent_item_does_what_alt_up_does() {
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        open_menu(&ui);
        element(&ui, "Recent notes ⌥↑").invoke_accessible_default_action();
        assert!(!ui.get_overflow_open(), "every item closes the menu");
        assert_eq!(ctl.nav.top_view(), 1, "the history opened");
        assert!(ctl.history.is_open());
    }

    #[test]
    fn restore_item_restores_the_newest_draft() {
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        seed_draft(&ctl, "old thought");
        open_menu(&ui);
        element(&ui, "Restore draft ⌥⌘Z").invoke_accessible_default_action();
        assert!(!ui.get_overflow_open());
        assert_eq!(ui.get_text(), "old thought");
    }

    #[test]
    fn cmd_n_from_note_returns_to_empty_compose_keeping_drafts() {
        use notrino_core::drafts::DraftMode;
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        let n = seed_note(&ctl, "note one");
        // No parked compose text: ⌘N lands on an empty compose.
        open(&ctl, &n, false);
        typed(ui.window(), "✎");
        open_menu(&ui);
        element(&ui, "New note ⌘N").invoke_accessible_default_action();
        assert!(!ui.get_overflow_open());
        assert_eq!(ctl.nav.top_view(), 0);
        assert_eq!(ui.get_text(), "", "empty compose");
        let d = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(d.iter().any(|d| d.mode == DraftMode::Edit && d.text.contains('✎')), "the note's edit draft is kept: {d:?}");
        // Parked compose text (WebKit: the editor gets it back on leaving the note) is never discarded.
        typed(ui.window(), "parked");
        open(&ctl, &n, true);
        assert_eq!(ctl.nav.top_view(), 3);
        assert!(ctl.nav.on_key(crate::panel::nav::NavKey::CmdN, false));
        assert_eq!(ctl.nav.top_view(), 0);
        assert_eq!(ui.get_text(), "parked");
        ctl.dismiss();
        let d = service::list_drafts_logic(&ctl.st).unwrap();
        assert!(d.iter().any(|d| d.mode == DraftMode::New && d.text == "parked"), "kept as a draft: {d:?}");
    }

    #[test]
    fn esc_closes_menu_only() {
        use slint::platform::Key;
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        let esc = Rc::new(Cell::new(0));
        let e = esc.clone();
        ui.on_escape(move || e.set(e.get() + 1));
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, false);
        open_menu(&ui);
        chord(ui.window(), &[], Key::Escape);
        assert!(!ui.get_overflow_open() && !ctl.nav.menu_open());
        assert_eq!(ctl.nav.top_view(), 3, "the note stays");
        assert_eq!(esc.get(), 0, "the panel is not hidden");
        chord(ui.window(), &[], Key::Escape);
        assert_eq!(ctl.nav.top_view(), 0, "the next Esc goes back");
    }

    #[test]
    fn auto_screenshot_toggles() {
        let (_d, ui, ctl) = wired_with_fake_capture();
        ctl.history.on_show();
        assert!(!ctl.compose.borrow().auto_shot_wanted());
        open_menu(&ui);
        element(&ui, "Auto-screenshot").invoke_accessible_default_action();
        assert!(!ui.get_overflow_open());
        assert!(ui.get_auto_shot());
        assert!(ctl.compose.borrow().auto_shot);
        open_menu(&ui);
        assert!(has(&ui, "✓ Auto-screenshot"), "a check mark when on");
        element(&ui, "✓ Auto-screenshot").invoke_accessible_default_action();
        assert!(!ui.get_auto_shot());
        assert!(!ctl.compose.borrow().auto_shot);
        assert!(!ctl.compose.borrow().auto_shot_wanted());
    }

    fn has(ui: &PanelWindow, label: &str) -> bool {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label).next().is_some()
    }

    #[test]
    fn the_screenshot_hotkey_captures_only_without_a_shot() {
        let (_d, _ui, ctl) = wired_with_fake_capture();
        assert!(ctl.request_shot());
        ctl.compose.borrow_mut().shot = Some(ShotDto { thumb: String::new(), captured: String::new() });
        assert!(!ctl.request_shot());
    }

    // ---- The camera while a note is edited (`Ctl::shot_into_note`)

    /// A shown panel that can take screenshots, a note (`first\nsecond`) to open, and the screenshots (`set_shot_runner`)
    /// and the note's picture copies held until the test runs them.
    struct ShotRig {
        _d: tempfile::TempDir,
        ui: PanelWindow,
        ctl: Rc<Ctl>,
        shots: attach::Held<Ctl>,
        copies: attach::Held<NoteCtl>,
        n: service::NoteSummaryDto,
    }

    /// `ShotRig`, with `prep` run on the app state after a granted fake capture is set.
    fn shot_rig(prep: impl FnOnce(&mut AppState)) -> ShotRig {
        let (d, ui, ctl) = wired_with(|st| {
            st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted());
            prep(st);
        });
        ctl.fresh_show();
        let shots = attach::Held::new(&ctl.st);
        ctl.set_shot_runner(shots.copier());
        let copies = attach::Held::new(&ctl.st);
        ctl.note.set_copier(copies.copier());
        let n = seed_note(&ctl, "first\nsecond");
        ShotRig { _d: d, ui, ctl, shots, copies, n }
    }

    impl ShotRig {
        /// The note opens in edit mode, the caret on its first line.
        fn edit(&self) {
            open(&self.ctl, &self.n, false);
            assert_eq!(self.ui.get_text(), "first\nsecond");
            self.ui.invoke_set_selection(2, 2);
        }

        /// The held screenshot runs, then the copy it sent into the note.
        fn land(&self) {
            self.shots.land(&self.ctl);
            self.copies.land(&self.ctl.note);
            settle(&self.ui);
        }

        /// The note's file name without `.md`, as its links name its `.assets` folder.
        fn stem(&self) -> String {
            Path::new(&self.n.rel_path).file_stem().unwrap().to_string_lossy().into_owned()
        }

        /// The `screen-*` files in the note's `.assets` folder.
        fn screens(&self) -> Vec<String> {
            let dir = self.ctl.st.store.root().join(&self.n.rel_path).with_extension("assets");
            let names = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
            names.filter(|f| f.starts_with("screen-")).collect()
        }
    }

    /// A screen whose every capture differs from the last (its pixels count the captures): two screenshots, two files.
    struct EachShotNew(std::sync::atomic::AtomicU8);

    impl crate::platform::ScreenCapture for EachShotNew {
        fn permission(&self) -> crate::platform::Permission {
            crate::platform::Permission::Granted
        }
        fn request_permission(&self) -> crate::platform::Permission {
            crate::platform::Permission::Granted
        }
        fn capture(&self) -> Result<notrino_core::image::Frame, crate::platform::CaptureError> {
            let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(notrino_core::image::Frame { width: 2, height: 2, rgba: vec![n; 16].into() })
        }
    }

    /// 📷 while a note is edited: once the capture and its copy land, the screenshot's line is after the caret's line,
    /// in the screenshot form, and its file is in the note's `.assets`. Compose's pending screenshot is untouched.
    #[test]
    fn the_camera_while_editing_puts_the_screenshot_in_the_note() {
        let r = shot_rig(|_| {});
        r.edit();
        r.ui.invoke_toggle_shot();
        assert_eq!((r.ui.get_text().as_str(), r.copies.len()), ("first\nsecond", 0), "the capture is out");
        r.land();
        let text = r.ui.get_text().to_string();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!((lines.len(), lines[0], lines[2]), (3, "first", "second"), "{text}");
        assert!(lines[1].starts_with("![screenshot ") && lines[1].contains(&format!("({}.assets/screen-1-", r.stem())), "{text}");
        let screens = r.screens();
        assert!(screens.len() == 1 && lines[1].ends_with(&format!("/{})", screens[0])), "{screens:?} {text}");
        assert!(r.ctl.st.shots.take(Duration::ZERO).is_none(), "compose's pending screenshot is untouched");
        assert!(r.ctl.compose.borrow().shot.is_none() && !r.ui.get_shot_on(), "no chip");
    }

    /// ⌘⇧S in the editor and the screenshot hotkey do as 📷 does: each puts its screenshot in the note.
    #[test]
    fn cmd_shift_s_and_the_hotkey_do_the_same() {
        use slint::platform::Key;
        let r = shot_rig(|st| st.capturer = Arc::new(EachShotNew(Default::default())));
        r.edit();
        chord(r.ui.window(), &[Key::Control, Key::Shift], "s");
        r.land();
        assert!(r.ctl.request_shot(), "the hotkey starts one");
        r.land();
        let text = r.ui.get_text().to_string();
        assert_eq!(text.matches("![screenshot ").count(), 2, "{text}");
        assert!(text.contains("/screen-1-") && text.contains("/screen-2-"), "{text}");
        assert_eq!(r.screens().len(), 2);
        assert!(r.ctl.compose.borrow().shot.is_none(), "never compose's");
    }

    /// ⌘⇧S with the keyboard in a column run (a note with a picture): the screenshot goes into the note, after the run's
    /// caret line, and never to compose.
    #[test]
    fn cmd_shift_s_in_a_column_run_puts_the_screenshot_in_the_note() {
        use slint::platform::Key;
        let r = shot_rig(|_| {});
        let body = open_column_note(&r.ctl, &r.ui, "a\n![s](n.assets/s.png)\nb");
        let stem = Path::new(&r.ctl.nav.note_path().unwrap()).file_stem().unwrap().to_string_lossy().into_owned();
        focus_run(&r.ui, 2, 1);
        assert_eq!(r.ui.get_focused_run(), 2, "the keyboard in the run");
        chord(r.ui.window(), &[Key::Control, Key::Shift], "s");
        assert_eq!(r.shots.len(), 1, "a capture is out");
        r.land();
        let text = r.ui.get_text().to_string();
        let (before, shot) = text.split_at(body.len() + 1);
        assert_eq!(before, format!("{body}\n"), "{text}");
        assert!(shot.starts_with("![screenshot ") && shot.contains(&format!("({stem}.assets/screen-1-")), "{text}");
        assert!(!shot.contains('\n'), "one line, the last: {text}");
        assert!(r.ctl.compose.borrow().shot.is_none() && !r.ui.get_shot_on(), "never compose's");
    }

    /// One ⌘Z takes the screenshot's line back out.
    #[test]
    fn one_undo_removes_the_screenshot_line() {
        use slint::platform::Key;
        let r = shot_rig(|_| {});
        r.edit();
        r.ui.invoke_toggle_shot();
        r.land();
        assert!(r.ui.get_text().contains("![screenshot "));
        chord(r.ui.window(), &[Key::Control], "z");
        settle(&r.ui);
        assert_eq!(r.ui.get_text(), "first\nsecond");
    }

    /// A screenshot compose holds stays compose's: hidden while a note is edited (whose 📷 takes its own), shown again as
    /// the note switches to append and on leaving it, and saved with the new note.
    #[test]
    fn the_camera_while_editing_keeps_composes_screenshot() {
        use slint::platform::Key;
        let r = shot_rig(|_| {});
        r.ui.invoke_toggle_shot();
        r.shots.land(&r.ctl);
        assert!(r.ctl.compose.borrow().shot.is_some() && r.ui.get_shot_on(), "compose's chip");
        r.edit();
        assert!(!r.ui.get_shot_on(), "no chip, the camera unlit, while the note is edited");
        r.ctl.nav.on_key(crate::panel::nav::NavKey::CmdE, false);
        assert!(r.ui.get_shot_on(), "an append takes compose's: its chip");
        r.ctl.nav.on_key(crate::panel::nav::NavKey::CmdE, false);
        assert!(!r.ui.get_shot_on(), "edited again");
        r.ui.invoke_toggle_shot();
        r.land();
        assert!(r.ui.get_text().contains("/screen-1-"));
        assert!(r.ctl.compose.borrow().shot.is_some(), "compose still holds its own");
        r.ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        assert_eq!(r.ctl.nav.top_view(), 0);
        assert!(r.ui.get_shot_on(), "back with compose");
        typed(r.ui.window(), "new");
        chord(r.ui.window(), &[Key::Control], Key::Return);
        let made: Vec<String> = all_notes(r.ctl.st.store.root()).into_iter().filter(|t| t.contains("new")).collect();
        assert!(made.len() == 1 && made[0].contains("![screenshot ") && made[0].contains("/screen-1-"), "{made:?}");
    }

    /// The text of every note file under `root`, outside the hidden folder.
    fn all_notes(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(root).unwrap().flatten() {
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if p.is_dir() {
                out.extend(all_notes(&p));
            } else if p.extension().is_some_and(|x| x == "md") {
                out.push(std::fs::read_to_string(&p).unwrap());
            }
        }
        out
    }

    /// A capture that lands once its note left the editor, or the panel hid, puts nothing in and copies nothing.
    #[test]
    fn a_late_edit_capture_puts_nothing_in() {
        let r = shot_rig(|_| {});
        r.edit();
        r.ui.invoke_toggle_shot();
        r.ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        let text = r.ui.get_text();
        r.shots.land(&r.ctl);
        assert_eq!((r.ui.get_text(), r.copies.len()), (text, 0), "the note left: nothing in, no copy");
        r.edit();
        r.ui.invoke_toggle_shot();
        hide_as_the_app(&r.ctl);
        r.shots.land(&r.ctl);
        assert_eq!(r.copies.len(), 0, "the panel hid: no copy");
        assert!(r.screens().is_empty());
        let f = std::fs::read_to_string(r.ctl.st.store.root().join(&r.n.rel_path)).unwrap();
        assert!(!f.contains("screenshot"), "{f}");
    }

    /// One capture at a time: a press while one is out starts none.
    #[test]
    fn a_second_press_while_one_runs_starts_nothing() {
        let r = shot_rig(|_| {});
        r.edit();
        r.ui.invoke_toggle_shot();
        r.ui.invoke_toggle_shot();
        assert!(!r.ctl.request_shot(), "nor the hotkey");
        assert_eq!(r.shots.len(), 1);
        r.land();
        r.ui.invoke_toggle_shot();
        assert_eq!(r.shots.len(), 1, "once it landed, another");
    }

    /// A screen Screen Recording isn't allowed on, nor will be when asked.
    fn denied() -> crate::capture::fakes::FakeCapture {
        use crate::capture::fakes::FakeCapture;
        use crate::platform::Permission;
        FakeCapture { perm: std::sync::Mutex::new(Permission::Denied), after_request: Permission::Denied, ..FakeCapture::granted() }
    }

    /// A capture that fails says so as compose's does, and the note is as it was.
    #[test]
    fn a_failed_edit_capture_says_so() {
        let r = shot_rig(|st| st.capturer = Arc::new(denied()));
        r.edit();
        r.ui.invoke_toggle_shot();
        r.shots.land(&r.ctl);
        assert_eq!(r.ui.get_toast(), "Screen recording isn't allowed · allow it in System Settings");
        assert_eq!((r.ui.get_text().as_str(), r.copies.len()), ("first\nsecond", 0));
        r.ui.invoke_toggle_shot();
        assert_eq!(r.shots.len(), 1, "the next press tries again");
    }

    /// A failure from an earlier show says nothing: the panel hid and showed again before the note's capture failed,
    /// as compose's own (`Compose::apply_capture`).
    #[test]
    fn a_failed_edit_capture_from_an_earlier_show_says_nothing() {
        let r = shot_rig(|st| st.capturer = Arc::new(denied()));
        r.edit();
        r.ui.invoke_toggle_shot();
        hide_as_the_app(&r.ctl);
        r.ctl.fresh_show();
        r.shots.land(&r.ctl);
        assert_eq!(r.ui.get_toast(), "", "nothing in the new show");
        assert!(captured().is_empty(), "nor on the icon: {:?}", captured());
    }

    /// A screen whose captures Screen Recording, turned off since, refuses (`CaptureError::Revoked`).
    struct TurnedOff;

    impl crate::platform::ScreenCapture for TurnedOff {
        fn permission(&self) -> crate::platform::Permission {
            crate::platform::Permission::Granted
        }
        fn request_permission(&self) -> crate::platform::Permission {
            crate::platform::Permission::Granted
        }
        fn capture(&self) -> Result<notrino_core::image::Frame, crate::platform::CaptureError> {
            Err(crate::platform::CaptureError::Revoked)
        }
    }

    /// Screen Recording turned off: the note's capture says so once a session, as compose's does; later ones, the
    /// note's or compose's, don't say it again.
    #[test]
    fn a_revoked_edit_capture_is_said_once_per_session() {
        const OFF: &str = "Screen recording was turned off · turn it on in System Settings";
        let r = shot_rig(|st| st.capturer = Arc::new(TurnedOff));
        r.edit();
        r.ui.invoke_toggle_shot();
        r.shots.land(&r.ctl);
        assert_eq!(r.ui.get_toast(), OFF);
        hide_as_the_app(&r.ctl);
        r.ctl.fresh_show();
        assert_eq!(r.ui.get_toast(), "", "the last show's line is over");
        r.edit();
        r.ui.invoke_toggle_shot();
        r.shots.land(&r.ctl);
        assert_eq!(r.ui.get_toast(), "", "the note's again: said once a session");
        r.ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false);
        r.ui.invoke_toggle_shot();
        r.shots.land(&r.ctl);
        assert_eq!(r.ui.get_toast(), "", "nor compose's");
        assert!(captured().is_empty(), "nor on the icon: {:?}", captured());
    }

    /// The edit's save that writes the screenshot's line queues the note for OCR, as compose's save does: its text is
    /// found by search.
    #[test]
    fn the_edit_save_queues_the_screenshot_for_ocr() {
        use slint::platform::Key;
        let r = shot_rig(|st| st.ocr = Arc::new(crate::capture::fakes::FakeOcr("marigold".into())));
        assert!(r.ctl.st.ocr_jobs.set(crate::ocrjob::OcrQueue::start(r.ctl.st.clone())).is_ok());
        r.edit();
        r.ui.invoke_toggle_shot();
        r.land();
        chord(r.ui.window(), &[Key::Control], Key::Return);
        assert_ne!(r.ctl.nav.top_view(), 3, "saved");
        r.ctl.st.ocr_jobs.get().unwrap().settle();
        let hits = service::search_logic(&r.ctl.st, "marigold", 5).unwrap();
        assert!(hits.len() == 1 && hits[0].in_ocr && hits[0].note.id == r.n.id, "{hits:?}");
    }

    /// In append mode 📷 is compose's, as before: a chip the append saves, nothing in the editor.
    #[test]
    fn append_mode_camera_still_makes_a_chip() {
        let r = shot_rig(|_| {});
        open(&r.ctl, &r.n, true);
        let text = r.ui.get_text();
        r.ui.invoke_toggle_shot();
        r.shots.land(&r.ctl);
        assert!(r.ctl.compose.borrow().shot.is_some() && r.ui.get_shot_on(), "a chip");
        assert_eq!((r.ui.get_text(), r.copies.len()), (text, 0));
    }

    /// A note open in edit mode that can't be edited takes no screenshot, as it takes no picture: no capture starts,
    /// and compose's is left alone.
    #[test]
    fn the_camera_on_a_note_that_cant_be_edited_does_nothing() {
        let r = shot_rig(|_| {});
        std::fs::write(r.ctl.st.store.root().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
        let t = service::NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
        assert!(r.ctl.nav.open_note(t, "bad".into(), None, false));
        assert!(r.ui.get_read_only());
        r.ui.invoke_toggle_shot();
        assert!(!r.ctl.request_shot());
        assert_eq!(r.shots.len(), 0, "no capture");
        assert!(r.ctl.compose.borrow().shot.is_none() && !r.ui.get_shot_on());
    }

    fn wired_with_fake_capture() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        i_slint_backend_testing::init_no_event_loop();
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted());
        let ui = panel();
        let ctl = Ctl::new(Arc::new(st), &ui, Box::new(FakeSpell), &MotionConfig::default());
        ctl.connect(&ui);
        ctl.set_toast_sink(|_| {});
        ui.show().unwrap();
        ui.invoke_focus_panel();
        (d, ui, ctl)
    }

    #[test]
    fn outside_click_closes_the_menu_without_acting_underneath() {
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        open_menu(&ui);
        // The ⋯ button itself is underneath: a click there closes the menu, it does not toggle it back open.
        let (x, y) = more_button(&ui);
        click(&ui, x, y);
        assert!(!ui.get_overflow_open() && !ctl.nav.menu_open());
        // A click far from the card closes it too.
        open_menu(&ui);
        click(&ui, 600.0, 5.0);
        assert!(!ui.get_overflow_open());
        // The window-wide dismiss area is gone when nothing is open: the button works again.
        click(&ui, x, y);
        assert!(ui.get_overflow_open(), "the button toggles when no popup is open");
    }

    #[test]
    fn outside_click_closes_the_tag_popup_without_acting_underneath() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        ctl.history.on_show();
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        // The click lands on the ⋯ button: only the popup closes.
        let (x, y) = more_button(&ui);
        click(&ui, x, y);
        assert!(!ui.get_tag_popup_open() && !ctl.nav.tag_popup_open());
        assert!(!ui.get_overflow_open(), "the click did not reach the button");
        assert_eq!(ui.get_text(), "#wo");
        typed(ui.window(), "r");
        assert!(ui.get_tag_popup_open(), "typing opens it again");
        click(&ui, 600.0, 5.0);
        assert!(!ui.get_tag_popup_open());
    }

    #[test]
    fn menu_over_the_tag_popup_closes_it_first() {
        let (_d, ui, ctl) = wired();
        seed_tags(&ctl);
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open());
        // The popup's dismiss area covers the button: the toggle comes from the router, as ⌘-less callers do.
        ctl.nav.toggle_menu();
        assert!(ui.get_overflow_open() && !ui.get_tag_popup_open());
        typed(ui.window(), "r");
        assert!(!ui.get_tag_popup_open(), "no tag popup over the menu");
        assert!(ui.get_overflow_open());
    }

    #[test]
    fn a_note_save_that_hides_keeps_the_parked_text_without_a_draft_kept_toast() {
        use notrino_core::drafts::DraftMode;
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "parked");
        open(&ctl, &n, true);
        typed(ui.window(), "more");
        ui.invoke_save(); // Ctl::save_note: the toast, the level is left and popped
        // What `AppHost::hide` does after `dispatch(Saved)` (which does not reach a host in tests).
        ctl.history.on_hide();
        ctl.nav.on_hide();
        ctl.dismiss();
        land(&ctl);
        let c = captured();
        assert_eq!(c.len(), 1, "only the save toast: {c:?}");
        assert!(c[0].starts_with("Added to"), "{c:?}");
        let d = service::list_drafts_logic(&ctl.st).unwrap();
        assert_eq!(d.len(), 1, "the parked text once, nothing twice: {d:?}");
        assert_eq!((d[0].mode, d[0].text.as_str()), (DraftMode::New, "parked"));
    }

    #[test]
    fn esc_from_an_append_with_text_disables_save_on_an_empty_compose() {
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        let n = seed_note(&ctl, "note one");
        open(&ctl, &n, true);
        typed(ui.window(), "z");
        assert!(ui.get_can_save());
        assert!(ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false));
        assert_eq!(ctl.nav.top_view(), 0);
        assert_eq!(ui.get_text(), "");
        assert!(!ui.get_can_save(), "✓ follows the empty compose");
    }

    #[test]
    fn leaving_a_conflicted_edit_enables_save_for_the_compose_text() {
        let (d, ui, ctl) = wired();
        ctl.history.on_show();
        let n = seed_note(&ctl, "note one");
        typed(ui.window(), "abc");
        open(&ctl, &n, false);
        let path = d.path().join(&n.rel_path);
        let was = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, was.replace("note one", "external change")).unwrap();
        typed(ui.window(), "!");
        ctl.notes_changed(); // the notes folder's change shows the bar
        assert!(ui.get_note_conflict());
        assert!(!ui.get_can_save());
        assert!(ctl.nav.on_key(crate::panel::nav::NavKey::Esc, false));
        assert_eq!(ui.get_text(), "abc");
        assert!(ui.get_can_save(), "✓ follows the compose text");
        // ⌘N takes the same road.
        open(&ctl, &n, true);
        typed(ui.window(), "q");
        assert!(ctl.nav.on_key(crate::panel::nav::NavKey::CmdN, false));
        assert!(ui.get_can_save());
    }

    fn mark(ui: &PanelWindow) -> i_slint_backend_testing::ElementHandle {
        i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "ComposeCard::mark").next().expect("the mark")
    }

    #[test]
    fn the_mark_shows_with_the_footer_whatever_the_text_and_view() {
        let (_d, ui, ctl) = wired();
        ctl.history.on_show();
        // A hidden item is out of the element tree.
        let shown = |ui: &PanelWindow| i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "ComposeCard::mark").next().is_some();
        assert!(shown(&ui), "empty compose");
        typed(ui.window(), "a");
        assert!(shown(&ui), "it stays while typing");
        ui.set_text("".into());
        assert!(shown(&ui), "and after clearing");
        for v in [1, 2, 3] {
            ui.set_view(v);
            assert!(shown(&ui), "the footer is there in view {v}, and so is the mark");
        }
        ui.set_view(0);
        assert!(shown(&ui));
    }

    #[test]
    fn the_mark_follows_the_panel_polarity() {
        let (_d, ui, ctl) = wired();
        let mut s = ctl.st.settings.get();
        s.appearance.mode = notrino_core::ThemeMode::Dark;
        ctl.apply_settings(&s);
        assert!(ui.get_brand_dark());
        s.appearance.mode = notrino_core::ThemeMode::Light;
        ctl.apply_settings(&s);
        assert!(!ui.get_brand_dark());
    }

    #[test]
    fn the_mark_is_not_reachable_by_accessibility() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        let (_d, ui, _ctl) = wired();
        let m = mark(&ui);
        assert_eq!(m.accessible_label(), None, "no label");
        assert!(m.accessible_role().is_none_or(|r| r == AccessibleRole::None), "no role");
        // Of the elements that do carry a role or label, none is the mark.
        let carries = |e: &ElementHandle| e.accessible_label().is_some() || e.accessible_role().is_some_and(|r| r != AccessibleRole::None);
        assert!(!ElementHandle::find_by_element_id(&ui, "ComposeCard::mark").any(|e| carries(&e)));
    }

    // ---- Phase 2's stall tests (spec §1): each is ignored until the task that fixes its stall; their numbers are in
    // `docs/notes/responsiveness.md`.

    /// The panel for a stall test: `wired_with`, its saves on a worker of their own (`IoWorker::new`), three notes
    /// indexed, shown. The first note's row.
    fn stall_wired() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>, service::NoteSummaryDto) {
        let (d, ui, ctl) = wired_with(|st| st.io = crate::io_worker::IoWorker::new());
        let n = seed_note(&ctl, "note one");
        seed_note(&ctl, "note two");
        seed_note(&ctl, "note three");
        ctl.fresh_show();
        (d, ui, ctl, n)
    }

    #[test]
    fn stall_folder_panel_save_new() {
        let (_d, ui, ctl, _n) = stall_wired();
        typed(ui.window(), "a");
        let st = &*ctl.st;
        crate::stall::on_window("folder_panel_save_new", || st.hold_notes_folder(), || ctl.save());
    }

    #[test]
    fn stall_folder_panel_append() {
        let (_d, ui, ctl, n) = stall_wired();
        open(&ctl, &n, true);
        typed(ui.window(), "more");
        let st = &*ctl.st;
        crate::stall::on_window("folder_panel_append", || st.hold_notes_folder(), || ctl.save());
    }

    #[test]
    fn stall_folder_panel_edit() {
        let (_d, ui, ctl, n) = stall_wired();
        open(&ctl, &n, false);
        typed(ui.window(), "✎");
        let st = &*ctl.st;
        crate::stall::on_window("folder_panel_edit", || st.hold_notes_folder(), || ctl.save());
    }

    #[test]
    fn stall_folder_panel_open_from_recent() {
        let (_d, _ui, ctl, n) = stall_wired();
        let target = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        let (title, created) = (n.first_line.clone(), Some(n.created.clone()));
        let st = &*ctl.st;
        crate::stall::on_window("folder_panel_open_from_recent", || st.hold_notes_folder(), || ctl.nav.open_note(target, title, created, false));
    }

    #[test]
    fn stall_folder_panel_restore_read() {
        use notrino_core::drafts::DraftMode;
        let (_d, _ui, ctl, n) = stall_wired();
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        let hash = service::open_note_by_id_logic(&ctl.st, &t.rel_path, Some(&t.id)).unwrap().base_hash;
        let kept = service::keep_draft_logic(&ctl.st, "my edit", Some(&t), Some(DraftMode::Edit), Some(&hash), now());
        assert!(matches!(kept, Kept::Folder));
        let id = service::list_drafts_logic(&ctl.st).unwrap()[0].id.clone();
        let st = &*ctl.st;
        crate::stall::on_window("folder_panel_restore_read", || st.hold_notes_folder(), || ctl.nav.open_draft(&id));
    }

    // ---- The panel's opens never wait (spec §4): a note's read, and a draft's note read to restore it, go to the I/O
    // worker, and land through the panel's hop.

    /// The panel on a worker of its own (`IoWorker::new`) whose opens say the notes folder isn't responding past
    /// `draft`, with the notes `texts` indexed (the last the newest), shown.
    fn open_wired(draft: Duration, texts: &[&str]) -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        let (d, ui, ctl) = wired_with(|st| {
            st.io = crate::io_worker::IoWorker::new();
            st.timeouts.draft = draft;
        });
        for t in texts {
            seed_note(&ctl, t);
        }
        ctl.fresh_show();
        ctl.history.on_show();
        (d, ui, ctl)
    }

    /// The history list opened by its key, the newest note selected.
    fn drawer(ctl: &Ctl) {
        use crate::panel::nav::NavKey;
        ctl.nav.on_key(NavKey::Up, true);
        assert_eq!(ctl.nav.top_view(), 1, "the list shows");
    }

    /// The line the panel's footer shows, and whether it's red.
    fn footer(ui: &PanelWindow) -> (String, bool) {
        (ui.get_toast().to_string(), ui.get_toast_error())
    }

    /// Return on a Recent row with the I/O worker held: nothing waits, and the list stays on top. Once the read lands,
    /// the note opens with its text.
    #[test]
    fn a_panel_open_never_waits_and_opens_when_its_read_lands() {
        use crate::panel::nav::NavKey;
        let (_d, ui, ctl) = open_wired(Duration::from_secs(60), &["note one"]);
        drawer(&ctl);
        let hold = ctl.st.io.hold();
        assert!(ctl.nav.on_key(NavKey::Enter, false));
        assert_eq!(ctl.nav.top_view(), 1, "the list is still on top");
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 3, "the note level");
        assert_eq!(ui.get_text(), "note one");
        assert_eq!(footer(&ui), (String::new(), false));
    }

    /// Another row selected before the read lands: it's dropped, the list stays, and nothing is said.
    #[test]
    fn a_late_panel_open_is_dropped_when_the_row_changed() {
        use crate::panel::nav::NavKey;
        let (_d, ui, ctl) = open_wired(Duration::from_secs(60), &["note one", "note two"]);
        drawer(&ctl);
        assert!(ctl.nav.on_key(NavKey::Up, false), "the older row");
        let hold = ctl.st.io.hold();
        assert!(ctl.nav.on_key(NavKey::Enter, false));
        assert!(ctl.nav.on_key(NavKey::Down, true), "the newer row again");
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 1, "still the list");
        assert_eq!(footer(&ui), (String::new(), false), "no line");
        assert!(captured().is_empty());
    }

    /// A read not landed by `timeouts.draft` (100 ms here): the list says the notes folder isn't responding. Once it
    /// lands, the note opens, and the line goes.
    #[test]
    fn a_panel_open_past_1500_ms_says_the_folder_isnt_responding() {
        use crate::panel::nav::NavKey;
        let (_d, ui, ctl) = open_wired(Duration::from_millis(100), &["note one"]);
        drawer(&ctl);
        let hold = ctl.st.io.hold();
        assert!(ctl.nav.on_key(NavKey::Enter, false));
        std::thread::sleep(Duration::from_millis(150));
        service::poll_stalled();
        assert_eq!(footer(&ui), ("Notes folder isn't responding · try again in a moment".into(), true));
        assert_eq!(ctl.nav.top_view(), 1);
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 3);
        assert_eq!(footer(&ui), (String::new(), false), "the folder answered");
    }

    /// A note still in the cloud: its read reads nothing, and the note level opens downloading, its text not here yet.
    #[test]
    fn a_note_in_the_cloud_opens_downloading() {
        use crate::panel::stack::Fetch;
        let (_d, ui, ctl) = open_wired(Duration::from_secs(60), &[]);
        let n = seed_note(&ctl, "note one");
        ctl.st.store.set_stand_in_check(Arc::new(|_: &Path| true));
        open(&ctl, &n, false);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 3, "the level opens");
        assert_eq!(ctl.nav.trashable().and_then(|l| l.fetch), Some(Fetch::Downloading));
        assert_eq!(ui.get_note_status(), "Downloading…");
        assert_eq!(ui.get_text(), "");
    }

    /// An edit draft of `n`, kept with the hash its note has now: its id.
    fn edit_draft(ctl: &Ctl, n: &service::NoteSummaryDto, text: &str) -> String {
        use notrino_core::drafts::DraftMode;
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        let hash = service::open_note_by_id_logic(&ctl.st, &t.rel_path, Some(&t.id)).unwrap().base_hash;
        assert!(matches!(service::keep_draft_logic(&ctl.st, text, Some(&t), Some(DraftMode::Edit), Some(&hash), now()), Kept::Folder));
        service::list_drafts_logic(&ctl.st).unwrap()[0].id.clone()
    }

    /// Restoring an edit draft sends its note's read: nothing is restored yet. Once it lands, the note is open with the
    /// draft's text, and the draft has left the list.
    #[test]
    fn a_restore_read_lands_and_restores() {
        let (_d, ui, ctl) = open_wired(Duration::from_secs(60), &[]);
        let n = seed_note(&ctl, "note one");
        let id = edit_draft(&ctl, &n, "my edit");
        let hold = ctl.st.io.hold();
        assert!(matches!(ctl.nav.open_draft(&id), Some(Landing::Pending)));
        assert_eq!(ctl.nav.top_view(), 0, "nothing restored yet");
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 3);
        assert_eq!(ui.get_text(), "my edit");
        assert!(drafts(&ctl).is_empty(), "the draft was taken");
    }

    /// Esc before the restore's read lands (the list it was asked from closes): it's dropped, and the draft stays in the
    /// list.
    #[test]
    fn a_late_restore_read_is_dropped_and_the_draft_stays() {
        use crate::panel::nav::NavKey;
        let (_d, ui, ctl) = open_wired(Duration::from_secs(60), &["note one"]);
        let n = service::recent_logic(&ctl.st, None, 1).unwrap().remove(0);
        let id = edit_draft(&ctl, &n, "my edit");
        drawer(&ctl);
        let hold = ctl.st.io.hold();
        assert!(!ctl.restore_draft(Some(&id)), "nothing restored yet");
        ctl.nav.on_key(NavKey::Esc, false);
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 0);
        assert_eq!(ui.get_text(), "", "the draft's text isn't in the editor");
        assert_eq!(drafts(&ctl).len(), 1, "the draft stays in the list");
    }

    /// Final review I1: ⌥⌘Z on an edit draft whose note was deleted, and typing in Compose (still on top) before the
    /// read lands: the landing is dropped. What was typed stays in the editor, and the draft stays in the list.
    #[test]
    fn a_late_restore_is_dropped_once_compose_was_typed_in() {
        let (d, ui, ctl) = open_wired(Duration::from_secs(60), &[]);
        let n = seed_note(&ctl, "note one");
        let id = edit_draft(&ctl, &n, "my edit");
        std::fs::remove_file(d.path().join(&n.rel_path)).unwrap();
        let hold = ctl.st.io.hold();
        assert!(!ctl.restore_draft(Some(&id)), "nothing restored yet");
        typed(ui.window(), "typed meanwhile");
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 0);
        assert_eq!(ui.get_text(), "typed meanwhile");
        assert!(drafts(&ctl).iter().any(|x| x.id == id), "the draft stays in the list");
    }

    /// A note's read that fails as the notes folder stops answering (`TimedOut`) says so, worded as the line of a read
    /// not landed in time is: its landing never takes that line down, for an open and for a restore alike.
    #[test]
    fn a_read_that_times_out_leaves_its_line_up() {
        let (_d, ui, ctl) = wired();
        let n = seed_note(&ctl, "note one");
        ctl.fresh_show();
        service::READ_FAILS.with(|f| f.set(Some(std::io::ErrorKind::TimedOut)));
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        assert!(!ctl.nav.open_note(t, n.first_line.clone(), Some(n.created.clone()), false));
        assert_eq!(footer(&ui), ("Notes folder isn't responding · try again in a moment".into(), true));
        let id = edit_draft(&ctl, &n, "my edit");
        service::READ_FAILS.with(|f| f.set(Some(std::io::ErrorKind::TimedOut)));
        assert!(!ctl.restore_draft(Some(&id)));
        assert_eq!(footer(&ui), ("Notes folder isn't responding · the draft stays in the list".into(), true));
        assert_eq!(drafts(&ctl).len(), 1);
    }

    /// ⋯ → Restore draft over search: the edit draft's note read lands, and the note opens over search with the
    /// draft's text, the draft gone from the list.
    #[test]
    fn a_restore_asked_over_search_lands() {
        use crate::panel::nav::NavKey;
        let (_d, ui, ctl) = open_wired(Duration::from_secs(60), &[]);
        let n = seed_note(&ctl, "note one");
        seed_note(&ctl, "note two");
        let id = edit_draft(&ctl, &n, "my edit");
        assert!(ctl.nav.on_key(NavKey::CmdF, false));
        assert_eq!(ctl.nav.top_view(), 2, "search shows");
        let hold = ctl.st.io.hold();
        ctl.menu_pick(1);
        assert_eq!(ctl.nav.top_view(), 2, "nothing restored yet");
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 3, "the note over search");
        assert_eq!(ui.get_text(), "my edit");
        assert!(drafts(&ctl).iter().all(|d| d.id != id), "the draft was taken");
    }

    /// The history list's selected row moves by a way the router never sees (here the list itself; a click on a draft
    /// row whose restore stops early does the same) before the read lands: the open is dropped, and the list stays.
    #[test]
    fn a_late_panel_open_is_dropped_when_its_history_row_changed() {
        use crate::panel::nav::{NavAction, NavKey};
        let (_d, ui, ctl) = open_wired(Duration::from_secs(60), &["note one", "note two"]);
        drawer(&ctl);
        let hold = ctl.st.io.hold();
        assert!(ctl.nav.on_key(NavKey::Enter, false));
        ctl.history.apply(NavAction::MoveOlder, false);
        drop(hold);
        land(&ctl);
        assert_eq!(ctl.nav.top_view(), 1, "still the list");
        assert_eq!(footer(&ui), (String::new(), false));
    }
}
