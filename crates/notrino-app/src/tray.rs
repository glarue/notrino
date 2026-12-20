//! The menu-bar icon and its menu: what each item raises, what the updater offers in it, and the switch that shows and
//! hides it. The Slint app and the other UI both build it, each raising the menu's inputs its own way (`build_tray`).
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::appstate::tray_wanted;
use crate::hotkey::ctl::{HotkeyCtl, Slot};
use crate::shell::Input;
use crate::update::ctl::UpdateCtl;

/// Side of the menu-bar icon in pixels: tray-icon shows it 22 pt tall on macOS, so 44 px is sharp on Retina.
pub const TRAY_ICON_PX: u32 = 44;
/// The Nōtrino mark as a menu-bar template image: black RGBA whose alpha is the drawing (macOS tints it for the
/// menu bar), rendered from `docs/brand/tracks.json` with the left stem at 75%.
const TRAY_ICON_RGBA: &[u8] = include_bytes!("../../notrino/assets/menubar-icon-44.rgba");

pub fn tray_icon_image() -> Icon {
    Icon::from_rgba(TRAY_ICON_RGBA.to_vec(), TRAY_ICON_PX, TRAY_ICON_PX).expect("tray icon")
}

/// The menu-bar menu, top to bottom: each item's title and the input it raises.
pub fn tray_items() -> [(String, Input); 6] {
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
pub fn tray_offer(s: &crate::update::Status) -> Option<(String, Input)> {
    use crate::update::{place::Placement, Status};
    match s {
        Status::Ready(v) => Some((format!("Restart to Update ({v})"), Input::RestartToUpdate)),
        Status::Paused(Placement::DiskImage | Placement::Translocated { .. }) => Some(("Move to Applications…".into(), Input::MoveToApplications)),
        _ => None,
    }
}

/// What a menu-bar menu item raises, by its id, in menu order: read on any thread (`MenuEvent`'s handler), so an item
/// added later routes once its id is here.
pub type TrayRoutes = Arc<std::sync::Mutex<Vec<(MenuId, Input)>>>;

/// The menu-bar menu's items as they change while the app runs (`TrayOffer`): muda's menu (made and changed on the
/// main thread only), or a test's list.
pub trait TrayMenu {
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
pub struct TrayOffer {
    menu: Box<dyn TrayMenu>,
    routes: TrayRoutes,
    /// The item offered now: its id, title and input.
    shown: Option<(MenuId, String, Input)>,
}

impl TrayOffer {
    /// Over `menu`, whose items `routes` lists in order.
    pub fn new(menu: Box<dyn TrayMenu>, routes: TrayRoutes) -> TrayOffer {
        TrayOffer { menu, routes, shown: None }
    }

    /// Offers `offer` just above Quit in place of what is offered now; none takes that away. The same offer again
    /// changes nothing. An item the menu won't remove stays, routed as before, and the next offer tries again: the menu
    /// and its routes never part.
    pub fn offer(&mut self, offer: Option<(String, Input)>) {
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
pub struct Tray {
    pub icon: TrayIcon,
    pub offer: Rc<RefCell<TrayOffer>>,
}

/// What a left click on the menu-bar icon raises itself (review pick 4): on Windows it opens the panel, as the menu's
/// New note does (a right click opens the menu); elsewhere it opens the menu, as tray-icon does, and raises nothing.
pub fn left_click_opens(windows: bool) -> Option<Input> {
    windows.then_some(Input::TrayNewNote)
}

pub fn build_tray(raise: impl Fn(Input) + Send + Sync + 'static) -> Result<Tray, String> {
    let menu = Menu::new();
    let items: Vec<(MenuItem, Input)> = tray_items().into_iter().map(|(title, i)| (MenuItem::new(&title, true, None), i)).collect();
    for (item, _) in &items {
        menu.append(item).map_err(|e| e.to_string())?;
    }
    let routes: TrayRoutes = Arc::new(std::sync::Mutex::new(items.iter().map(|(item, i)| (item.id().clone(), *i)).collect()));
    let r = routes.clone();
    let raise: Arc<dyn Fn(Input) + Send + Sync> = Arc::new(raise);
    #[cfg(windows)]
    let click_raise = raise.clone();
    // Any thread: the Ctl settings hook is the main thread's, so Settings opens through the dispatch queue.
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let raised = r.lock().ok().and_then(|r| r.iter().find(|(id, _)| *id == e.id).map(|&(_, i)| i));
        if let Some(i) = raised {
            raise(i);
        }
    }));
    let builder = TrayIconBuilder::new().with_menu(Box::new(menu.clone())).with_tooltip(crate::DISPLAY_NAME);
    // macOS draws a template from its alpha alone, tinted for the menu bar and its highlight.
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(tray_icon_image());
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(tray_icon_image());
    // Windows: the left button's release raises what `left_click_opens` says (any thread, as the menu's items do); the
    // menu opens on a right click only.
    #[cfg(windows)]
    let builder = {
        use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                if let Some(i) = left_click_opens(true) {
                    click_raise(i);
                }
            }
        }));
        builder.with_menu_on_left_click(false)
    };
    let icon = builder.build().map_err(|e| e.to_string())?;
    let offer = TrayOffer::new(Box::new(MudaMenu { menu, added: Vec::new() }), routes);
    Ok(Tray { icon, offer: Rc::new(RefCell::new(offer)) })
}

/// The menu-bar menu follows `u`: what its status offers (`tray_offer`) sits just above Quit, now and at every change.
pub fn connect_tray(u: &UpdateCtl, t: &Rc<RefCell<TrayOffer>>) {
    t.borrow_mut().offer(tray_offer(&u.status()));
    let w = Rc::downgrade(t);
    u.on_change(move |s| {
        if let Some(t) = w.upgrade() {
            t.borrow_mut().offer(tray_offer(s));
        }
    });
}

/// Shows or hides the menu-bar icon through its sink (the tray icon in the app, a log in tests), telling it only when
/// that changes. It shows while the last `show` (`sync`) asked for it (the setting, a broken Open Nōtrino, or an icon
/// forced on for the session) or the `Toaster` holds it on (a toast that must be seen, or a pinned line). Main thread.
pub struct TraySwitch {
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
    pub fn new() -> Rc<Self> {
        Rc::new(TraySwitch { sink: RefCell::new(None), shown: Cell::new(None), wanted: Cell::new(false), held: Cell::new(false) })
    }

    /// Where `show` goes from now on; the next `show` reaches it whatever it asks for.
    pub fn set_sink(&self, f: impl Fn(bool) + 'static) {
        *self.sink.borrow_mut() = Some(Box::new(f));
        self.shown.set(None);
    }

    /// Shows (true) or hides the icon, unless the `Toaster` holds it on; the sink hears only a change.
    pub fn show(&self, on: bool) {
        self.wanted.set(on);
        self.apply();
    }

    /// The `Toaster` holds the icon on (true) while a toast that must be seen or a pinned line shows, or lets it go back
    /// to what `show` asked for.
    pub fn hold(&self, on: bool) {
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
    pub fn sync(&self, s: &notrino_core::Settings, h: &HotkeyCtl, forced: bool) {
        self.show(tray_wanted(s, h.error(Slot::Open).is_some(), forced));
    }

    /// `sync` before the shortcuts are attached, taking Open Nōtrino as working: a switched-off icon hides at once, and
    /// the `sync` once they are attached shows it again if Open Nōtrino is broken.
    pub fn sync_unattached(&self, s: &notrino_core::Settings, forced: bool) {
        self.show(tray_wanted(s, false, forced));
    }
}

/// The test menu (`TrayMenu`) the Slint app's tests and this module's use.
#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    use super::*;

    /// A menu-bar menu in a test (`TrayMenu`): its items' ids and titles, in order. While `refuse` is set, a removal
    /// fails.
    #[derive(Clone, Default)]
    pub struct FakeMenu {
        pub items: Rc<RefCell<Vec<(MenuId, String)>>>,
        pub added: Rc<Cell<u32>>,
        pub refuse: Rc<Cell<bool>>,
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_left_click_on_the_windows_tray_icon_opens_the_panel() {
        assert_eq!(left_click_opens(true), Some(Input::TrayNewNote));
        assert_eq!(left_click_opens(false), None);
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
}
