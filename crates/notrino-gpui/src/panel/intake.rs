//! Pictures coming into the panel, as the Slint app takes them: "Attach Picture…" opens the system's dialog
//! (`attach_picture`), a paste takes the pictures on the clipboard (`on_paste`), and files dropped anywhere in the
//! window become chips (`Drops`). Where they go is the compose controller's (`ComposeCtl::take_pictures`). The dialog
//! and the clipboard are the system's only where the app launches (`system`); until then, and in a test, they are
//! stand-ins (`WaysIn`).
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use futures::future::LocalBoxFuture;
use futures::FutureExt as _;
use gpui::{App, ClipboardEntry, ClipboardItem, ExternalPaths, ImageFormat, Window};
use notrino_app::attach::{self, PasteOffer};
use notrino_app::panel::route;
use notrino_app::platform;
use notrino_app::shell::Input;

use super::compose_ctl::ComposeCtl;
use super::ops::PanelOps;
use crate::dispatch::defer_native;

/// GPUI makes the app active at a drop (`Window::dispatch_event`), and only the Mac gives the app that was in front
/// back (`Drops`).
const MAC: bool = cfg!(target_os = "macos");

/// The open dialog, a sheet on the window. It runs once its future is polled; the future gives the files picked, none
/// when it was canceled.
pub type Pick = Rc<dyn Fn(&Window) -> LocalBoxFuture<'static, Vec<PathBuf>>>;

/// What a paste offers, given what GPUI read of the clipboard.
pub type ReadPaste = Rc<dyn Fn(&ClipboardItem) -> PasteOffer>;

/// Where pictures come into the panel from, as the Slint app's `attach::WaysIn`. The app's are the system's (`system`),
/// given at launch.
#[derive(Clone)]
pub struct WaysIn {
    pub pick: Pick,
    pub paste: ReadPaste,
}

impl WaysIn {
    /// Until the app gives the system's: the dialog picks nothing and a paste offers nothing (text pastes as ever),
    /// each logged.
    pub fn none() -> WaysIn {
        WaysIn {
            pick: Rc::new(|_| {
                log::warn!("a picture dialog was asked for before the app gave the system's");
                std::future::ready(Vec::new()).boxed_local()
            }),
            paste: Rc::new(|_| {
                log::warn!("a paste was offered pictures before the app gave the system's clipboard");
                PasteOffer::default()
            }),
        }
    }
}

/// The system's: its open dialog (`platform::pictures_dialog`); on the Mac its pasteboard as the Slint app reads it
/// (`platform::read_paste`: every image type it holds, HEIC too, where GPUI reads one); elsewhere what GPUI read of the
/// clipboard (`offer_from`).
pub fn system() -> WaysIn {
    WaysIn {
        pick: Rc::new(|window| platform::pictures_dialog(window).boxed_local()),
        paste: Rc::new(|item| if MAC { platform::read_paste() } else { offer_from(item) }),
    }
}

/// "Attach Picture…" (⌘⇧A, the footer's button, the editor's menu): the Slint app's `Ctl::attach_picture`. The shell is
/// told the dialog is up (`Input::PickerOpened`: the panel losing the keyboard to it is no click-away) before it opens,
/// and that it closed (`PickerClosed`) once its answer was taken (`PickerOpen`). The dialog opens on the job task's
/// next turn, after that input, and is awaited in a foreground task of its own, never inside the action. The files
/// picked go where pictures went as it opened (`ComposeCtl::picked`). Nothing where the panel takes no pictures.
pub fn attach_picture(ctl: &Rc<ComposeCtl>, ways: WaysIn, raise: Rc<dyn Fn(Input)>, window: &Window, cx: &App) {
    let Some(asked) = ctl.picked_for() else { return };
    let open = PickerOpen::new(raise);
    let (ctl, handle, mut app) = (ctl.clone(), window.window_handle(), cx.to_async());
    defer_native(move || {
        let dialog = match handle.update(&mut app, |_, window, _| (ways.pick)(window)) {
            Ok(d) => d,
            Err(e) => return log::warn!("the picture dialog has no window to open on: {e:#}"),
        };
        app.spawn(async move |_| {
            let files = dialog.await;
            ctl.picked(asked, files);
            drop(open);
        })
        .detach();
    });
}

/// The dialog is up: the shell was told as it opened, and is told it closed when this goes, with the dialog's answer
/// or without one.
struct PickerOpen(Rc<dyn Fn(Input)>);

impl PickerOpen {
    fn new(raise: Rc<dyn Fn(Input)>) -> PickerOpen {
        raise(Input::PickerOpened);
        PickerOpen(raise)
    }
}

impl Drop for PickerOpen {
    fn drop(&mut self) {
        (self.0)(Input::PickerClosed);
    }
}

/// What GPUI read of the clipboard, as a paste's offer (`attach::choose_paste`): the files on it, whether it holds
/// text, and each image by the type the shared code knows it by. A BMP (what Windows gives for a copied screenshot) is
/// turned into a PNG; an image of a kind no note takes is left out.
pub fn offer_from(item: &ClipboardItem) -> PasteOffer {
    let mut offer = PasteOffer::default();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(_) => offer.has_text = true,
            ClipboardEntry::ExternalPaths(paths) => offer.files.extend(paths.paths().iter().cloned()),
            ClipboardEntry::Image(image) => offer.images.extend(typed(image.format, &image.bytes)),
        }
    }
    offer
}

/// Image data of `format` by its type (`attach::PASTE_IMAGE_TYPES`, `attach::PASTE_TIFF`), a BMP as a PNG.
fn typed(format: ImageFormat, bytes: &[u8]) -> Option<(String, Vec<u8>)> {
    let ext = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Webp => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Tiff => return Some((attach::PASTE_TIFF.to_string(), bytes.to_vec())),
        ImageFormat::Bmp => return Some((kind("png")?, bmp_to_png(bytes)?)),
        ImageFormat::Svg | ImageFormat::Ico | ImageFormat::Pnm => return None,
    };
    Some((kind(ext)?, bytes.to_vec()))
}

/// The type pasted image data saved as `ext` goes by.
fn kind(ext: &str) -> Option<String> {
    attach::PASTE_IMAGE_TYPES.iter().find(|(_, e)| *e == ext).map(|(t, _)| t.to_string())
}

/// A BMP as a PNG of the same picture, quickly compressed (a paste waits for it). `None` when it doesn't decode.
fn bmp_to_png(bmp: &[u8]) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let converted = (|| -> image::ImageResult<Vec<u8>> {
        let picture = image::load_from_memory_with_format(bmp, image::ImageFormat::Bmp)?;
        let mut png = Vec::new();
        picture.write_with_encoder(PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive))?;
        Ok(png)
    })();
    converted.inspect_err(|e| log::warn!("a pasted BMP didn't convert: {e}")).ok()
}

/// A paste's hook in the editor (`Editor::set_pictures`): true when it took the paste.
pub type PasteHook = Rc<dyn Fn(&ClipboardItem) -> bool>;

/// `Textarea::on_paste`'s hook, for ⌘V and the editor's Paste: the Slint app's `Ctl::paste_pictures`. Where the panel
/// takes pictures, those the clipboard offers (`ways.paste`, `attach::choose_paste`) go there
/// (`ComposeCtl::take_pictures`), and true: nothing is typed. False leaves the paste to the field: text, files that
/// aren't pictures, an image beside text. Never while an input method composes: the editor keeps Paste then.
pub fn on_paste(ctl: &Rc<ComposeCtl>, ways: &WaysIn, item: &ClipboardItem) -> bool {
    if route::pictures_go_to(ctl.top()).is_none() {
        return false;
    }
    let Some(incoming) = attach::choose_paste((ways.paste)(item)) else { return false };
    ctl.take_pictures(incoming);
    true
}

/// Files dragged into the window and dropped anywhere in it, as the Slint app takes them (its drops are the whole
/// window's). GPUI's `on_drop` takes one only over an element it counts as hovered, and after a key, or under the
/// catcher of the popup, the bubble or the prompt, nothing is. So the drag's files are kept from its moves, which
/// `on_drag_move` sees wherever they are (`moved`), and the drop is the mouse-up GPUI makes of it, seen by a listener
/// on the whole window (`submitted`). GPUI makes this app the active one at a drop; on the Mac the app in front as the
/// files came in is given back, the keyboard left where it was (item 20).
#[derive(Default)]
pub struct Drops {
    /// The drag's files, from its first move in the window until it drops or ends.
    files: RefCell<Option<Vec<PathBuf>>>,
    /// The panel had the keyboard as the drag came in: read where the app in front is remembered (the Mac's).
    was_key: Rc<Cell<bool>>,
}

impl Drops {
    /// A move of a drag of `paths`, anywhere in the window. At the first, its files are kept; on the Mac the app in
    /// front is remembered in the drag's own record (`PanelOps::record_drag_front`), and whether the panel has the
    /// keyboard. The panel never activates this app, so the app remembered is another's even then.
    pub fn moved(&self, paths: &ExternalPaths, ops: &Rc<dyn PanelOps>) {
        if self.files.borrow().is_some() {
            return;
        }
        *self.files.borrow_mut() = Some(paths.paths().to_vec());
        if !MAC {
            return;
        }
        let (ops, was_key) = (ops.clone(), self.was_key.clone());
        defer_native(move || {
            was_key.set(ops.is_key());
            ops.record_drag_front();
        });
    }

    /// A mouse-up while something is dragged: a drop, when files are. They go where pictures go
    /// (`ComposeCtl::drop_files`), and on the Mac, whatever they attached, a native call makes the app in front as they
    /// came in the active one again (`PanelOps::restore_drag_front`). Where the panel had the keyboard then and still
    /// shows, it is raised after, keeping it; the restore makes this app resign under its own panel, so the shell is
    /// told just before (`Input::GivingFrontBack`: no click-away), and that it is over (`FrontGivenBack`) on a later
    /// turn, once the raise has run. Elsewhere the panel isn't raised: the Slint app's drop takes no keyboard.
    pub fn submitted(&self, ctl: &Rc<ComposeCtl>, ops: &Rc<dyn PanelOps>, raise: &Rc<dyn Fn(Input)>, cx: &App) {
        let Some(files) = self.files.take() else { return };
        ctl.drop_files(files);
        if !MAC {
            return;
        }
        let (ctl, ops, was_key, tell) = (ctl.clone(), ops.clone(), self.was_key.clone(), raise.clone());
        let (raised, given_back) = futures::channel::oneshot::channel::<()>();
        // The record, deferred at the drag's first move, runs before this.
        defer_native(move || {
            if !was_key.get() || !ctl.visible() {
                return ops.restore_drag_front();
            }
            // `raise` defers it too: the shell hears it next in this turn, then the restore runs.
            tell(Input::GivingFrontBack);
            defer_native(move || {
                ops.restore_drag_front();
                // A hide may have run since the check above.
                if ctl.visible() {
                    ops.raise();
                }
                let _ = raised.send(());
            });
        });
        let tell = raise.clone();
        cx.foreground_executor()
            .spawn(async move {
                if given_back.await.is_ok() {
                    tell(Input::FrontGivenBack);
                }
            })
            .detach();
    }

    /// No drag is under way: one that left the window ended with no drop, and the next starts afresh.
    pub fn ended(&self) {
        self.files.take();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::dispatch::run_deferred;
    use crate::keys::AttachPicture;
    use crate::panel::menu::Item;
    use crate::panel::ops::FakePanel;
    use crate::panel::view::tests::{ctl, field_text, hide, panel, panel_hearing, panel_in_a_window, popup_of};
    use crate::panel::view::tests::{panel_in_a_window_raising, seed_tags, settle, show, state};
    use crate::panel::view::PanelView;
    use crate::testrig::{by_role, click, keys, type_text};
    use attach::Incoming;
    use futures::channel::oneshot;
    use gpui::{point, px, ClipboardEntry, Entity, FileDropEvent, Image, Modifiers, Pixels, Point, TestAppContext};
    use gpui::VisualTestContext;
    use notrino_app::shell::fakes::FakeHost;
    use notrino_app::shell::Shell;
    use notrino_core::store::PictureSource;
    use notrino_core::WindowBehavior;
    use std::sync::Arc;

    // --- the stand-ins

    thread_local! {
        /// How often each `unreached_ways` made on this thread was asked: a test's, since each runs on a thread of its own.
        static UNREACHED: RefCell<Vec<Rc<Cell<usize>>>> = const { RefCell::new(Vec::new()) };
    }

    /// Where pictures come in from in a test that gives none (the view's rig gives these): a dialog that picks nothing
    /// and a clipboard that offers nothing, as `WaysIn::none`, never the system's. `unreached` fails the test once
    /// either was asked.
    pub(crate) fn unreached_ways() -> WaysIn {
        let asked = Rc::new(Cell::new(0));
        UNREACHED.with(|u| u.borrow_mut().push(asked.clone()));
        let (p, o) = (asked.clone(), asked);
        WaysIn {
            pick: Rc::new(move |_| {
                p.set(p.get() + 1);
                std::future::ready(Vec::new()).boxed_local()
            }),
            paste: Rc::new(move |_| {
                o.set(o.get() + 1);
                PasteOffer::default()
            }),
        }
    }

    /// Fails the test when one of its `unreached_ways` was asked. The view's rig checks at each `settle`.
    pub(crate) fn unreached() {
        let asked: usize = UNREACHED.with(|u| u.borrow().iter().map(|a| a.get()).sum());
        assert_eq!(asked, 0, "a test reached the panel's dialog or clipboard ({asked} calls): give the view a `FakeWaysIn`");
    }

    /// A dialog and a clipboard for a test. The dialog picks `picks`, at once, or once the test `answer`s while it
    /// `hold`s; a paste offers `offer`. Each counts what it was asked.
    #[derive(Default)]
    pub(crate) struct FakeWaysIn {
        pub(crate) picks: RefCell<Vec<PathBuf>>,
        pub(crate) hold: Cell<bool>,
        /// The dialogs opened.
        pub(crate) asked: Cell<usize>,
        held: RefCell<Vec<oneshot::Sender<Vec<PathBuf>>>>,
        pub(crate) offer: RefCell<PasteOffer>,
        /// The pastes that read the clipboard.
        pub(crate) read: Cell<usize>,
    }

    impl FakeWaysIn {
        /// What `view`'s pictures come in from now.
        pub(crate) fn on(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Rc<FakeWaysIn> {
            let fake = Rc::new(FakeWaysIn::default());
            let ways = fake.ways_in();
            view.update(cx, |v, _| v.set_ways_in(ways));
            fake
        }

        fn ways_in(self: &Rc<Self>) -> WaysIn {
            let (p, o) = (self.clone(), self.clone());
            WaysIn {
                pick: Rc::new(move |_| {
                    p.asked.set(p.asked.get() + 1);
                    if !p.hold.get() {
                        return std::future::ready(p.picks.borrow().clone()).boxed_local();
                    }
                    let (tx, rx) = oneshot::channel();
                    p.held.borrow_mut().push(tx);
                    async move { rx.await.unwrap_or_default() }.boxed_local()
                }),
                paste: Rc::new(move |_| {
                    o.read.set(o.read.get() + 1);
                    o.offer.borrow().clone()
                }),
            }
        }

        /// The dialogs held answer, each with `picks`.
        pub(crate) fn answer(&self) {
            for tx in self.held.take() {
                let _ = tx.send(self.picks.borrow().clone());
            }
        }
    }

    /// A picture file `name` (any file; its name says what it is) in `dir`.
    fn file(dir: &tempfile::TempDir, name: &str) -> PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, format!("bytes of {name}")).unwrap();
        p
    }

    /// A clipboard holding image data of type `uti` alone.
    fn image_offer(uti: &str, bytes: &[u8]) -> PasteOffer {
        PasteOffer { images: vec![(uti.into(), bytes.to_vec())], ..Default::default() }
    }

    /// The picture chips' names, in order.
    fn chip_labels(cx: &mut VisualTestContext) -> Vec<String> {
        by_role(cx, "Label").into_iter().filter_map(|f| f.label.strip_prefix("Picture ").map(str::to_owned)).collect()
    }

    /// The footer's line.
    fn line(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Option<String> {
        ctl(view, cx).compose().line().map(str::to_owned)
    }

    /// The editor's menu row `label` picked: the system hands its action to the field (`NativeMenu`).
    fn pick_in_editor(view: &Entity<PanelView>, cx: &mut VisualTestContext, label: &str) {
        let editor = view.read_with(cx, |v, _| v.editor().clone());
        let items = cx.update(|_, cx| editor.update(cx, |e, cx| e.menu(cx)));
        let action = items.into_iter().find_map(|i| match i {
            Item::Row { label: l, action, enabled: true, .. } if l == label => Some(action),
            _ => None,
        });
        let action = action.unwrap_or_else(|| panic!("no row {label:?} that is on"));
        cx.update(|window, cx| window.dispatch_action(action, cx));
        settle(cx);
    }

    /// A point on the card: the middle of its text.
    fn on_card(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Point<Pixels> {
        let f = crate::panel::view::tests::field(view, cx);
        f.read_with(cx, |f, _| f.text_bounds()).expect("the field was drawn").center()
    }

    /// Files dragged into the window at `at`, as the system tells GPUI.
    fn drag_in(cx: &mut VisualTestContext, at: Point<Pixels>, paths: &[PathBuf]) {
        cx.simulate_event(FileDropEvent::Entered { position: at, paths: ExternalPaths(paths.to_vec().into()) });
    }

    fn drag_to(cx: &mut VisualTestContext, at: Point<Pixels>) {
        cx.simulate_event(FileDropEvent::Pending { position: at });
    }

    fn drop_at(cx: &mut VisualTestContext, at: Point<Pixels>) {
        cx.simulate_event(FileDropEvent::Submit { position: at });
    }

    fn drag_out(cx: &mut VisualTestContext) {
        cx.simulate_event(FileDropEvent::Exited);
    }

    /// A `w` x `h` BMP, as Windows hands over a copied screenshot.
    fn bmp(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let picture = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 10, 10, 255]));
        picture.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Bmp).unwrap();
        out
    }

    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

    // --- what GPUI reads of the clipboard

    #[test]
    fn a_bitmap_on_the_clipboard_is_offered_as_png() {
        let item = ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Bmp, bmp(2, 2)));
        let offer = offer_from(&item);
        assert!(!offer.has_text && offer.files.is_empty(), "{offer:?}");
        assert_eq!(offer.images.len(), 1);
        let (kind, png) = &offer.images[0];
        assert_eq!(kind, "public.png");
        assert!(png.starts_with(PNG_SIGNATURE));
        let decoded = image::load_from_memory_with_format(png, image::ImageFormat::Png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
    }

    /// Files copied in the file manager are offered as files (pictures among them paste as chips); image data beside
    /// text pastes as text. Each image kind goes by the type the shared code knows it by; one no note takes is left out.
    #[test]
    fn copied_files_are_offered_as_files_and_an_image_beside_text_pastes_as_text() {
        let files = vec![PathBuf::from("/copied/shot.png"), PathBuf::from("/copied/paper.pdf")];
        let item = ClipboardItem { entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(files.clone().into()))] };
        assert_eq!(attach::choose_paste(offer_from(&item)), Some(Incoming::Files(files)));
        let mut item = ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, b"png".to_vec()));
        item.entries.extend(ClipboardItem::new_string("a caption".into()).entries);
        let offer = offer_from(&item);
        assert_eq!((offer.has_text, offer.images.clone()), (true, vec![("public.png".to_string(), b"png".to_vec())]));
        assert_eq!(attach::choose_paste(offer), None, "the field pastes the text");
        let kind = |f: ImageFormat| offer_from(&ClipboardItem::new_image(&Image::from_bytes(f, b"x".to_vec()))).images.pop().map(|i| i.0);
        assert_eq!(kind(ImageFormat::Jpeg).as_deref(), Some("public.jpeg"));
        assert_eq!(kind(ImageFormat::Gif).as_deref(), Some("com.compuserve.gif"));
        assert_eq!(kind(ImageFormat::Webp).as_deref(), Some("org.webmproject.webp"));
        assert_eq!(kind(ImageFormat::Tiff).as_deref(), Some(attach::PASTE_TIFF));
        assert_eq!(kind(ImageFormat::Svg), None);
    }

    // --- the dialog

    /// "Attach Picture…": the action returns before the dialog is asked for, and the shell hears that it is up before
    /// it opens. The dialog awaited, the shell hears it closed, and the two files picked are chips.
    #[gpui::test]
    fn the_dialog_opens_from_its_own_task_and_the_shell_knows_while_it_is_up(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        let ways = FakeWaysIn::on(&view, cx);
        ways.hold.set(true);
        let src = tempfile::tempdir().unwrap();
        *ways.picks.borrow_mut() = vec![file(&src, "a.png"), file(&src, "b.png")];
        cx.update(|window, cx| window.dispatch_action(Box::new(AttachPicture), cx));
        assert_eq!(ways.asked.get(), 0, "the action returned first");
        assert_eq!(*raised.borrow(), [Input::PickerOpened], "told before it opens");
        settle(cx);
        assert_eq!(ways.asked.get(), 1);
        assert_eq!(*raised.borrow(), [Input::PickerOpened], "up");
        ways.answer();
        settle(cx);
        assert_eq!(*raised.borrow(), [Input::PickerOpened, Input::PickerClosed]);
        assert_eq!(chip_labels(cx), ["a.png", "b.png"]);
    }

    /// The dialog answers once the panel hid: nothing joins the hidden panel, nor the next show, and the icon names
    /// what wasn't attached.
    #[gpui::test]
    fn pictures_picked_after_the_panel_hid_are_not_attached_and_the_notice_says_so(cx: &mut TestAppContext) {
        let (view, cx, raised, heard) = panel_hearing(cx);
        show(&view, cx);
        let ways = FakeWaysIn::on(&view, cx);
        ways.hold.set(true);
        let src = tempfile::tempdir().unwrap();
        *ways.picks.borrow_mut() = vec![file(&src, "shot.png")];
        keys(cx, "secondary-shift-a");
        settle(cx);
        assert_eq!(ways.asked.get(), 1);
        hide(&view, cx);
        ways.answer();
        settle(cx);
        assert!(ctl(&view, cx).compose().pictures.is_empty(), "nothing joined the hidden panel");
        assert_eq!(heard.said().last().map(String::as_str), Some("Didn't attach shot.png · the note was closed"));
        assert_eq!(*raised.borrow(), [Input::PickerOpened, Input::PickerClosed]);
        show(&view, cx);
        settle(cx);
        assert!(chip_labels(cx).is_empty() && ctl(&view, cx).compose().pictures.is_empty());
    }

    /// "Attach Picture…" in compose (⌘⇧A, the footer's button, the editor's menu): the dialog's pictures become chips,
    /// the rest counted; a canceled dialog adds none.
    #[gpui::test]
    fn attach_picture_in_compose_adds_the_pictures_picked(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let ways = FakeWaysIn::on(&view, cx);
        keys(cx, "secondary-shift-a");
        settle(cx);
        assert_eq!((ways.asked.get(), chip_labels(cx).len()), (1, 0), "canceled: none");
        let src = tempfile::tempdir().unwrap();
        *ways.picks.borrow_mut() = vec![file(&src, "shot.png"), file(&src, "paper.pdf")];
        keys(cx, "secondary-shift-a");
        settle(cx);
        assert_eq!(chip_labels(cx), ["shot.png"]);
        assert_eq!(line(&view, cx).as_deref(), Some("Didn't attach 1 file · it isn't a picture"));
        click(cx, "Attach picture");
        settle(cx);
        assert_eq!((ways.asked.get(), chip_labels(cx)), (3, vec!["shot.png".to_string(); 2]));
        pick_in_editor(&view, cx, "Attach Picture…");
        assert_eq!((ways.asked.get(), chip_labels(cx).len()), (4, 3));
        assert!(ctl(&view, cx).can_save(), "pictures alone save");
        assert_eq!(field_text(cx), "", "nothing typed");
    }

    // --- a paste

    /// ⌘V in compose: image data on the clipboard becomes a chip and types nothing; the pictures among a file manager
    /// copy's files become chips and the rest are counted; text pastes as ever. The editor's Paste asks the same.
    #[gpui::test]
    fn a_paste_in_compose_adds_its_pictures_as_chips_and_text_pastes_as_ever(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let ways = FakeWaysIn::on(&view, cx);
        type_text(cx, "abc");
        keys(cx, "secondary-a secondary-c right");
        *ways.offer.borrow_mut() = PasteOffer { has_text: true, images: vec![("public.png".into(), b"png".to_vec())], ..Default::default() };
        keys(cx, "secondary-v");
        settle(cx);
        assert_eq!((field_text(cx), chip_labels(cx).len()), ("abcabc".to_string(), 0), "text with image data: the text");
        *ways.offer.borrow_mut() = image_offer("public.png", b"png");
        keys(cx, "secondary-v");
        settle(cx);
        assert_eq!(field_text(cx), "abcabc", "nothing typed");
        assert_eq!(ctl(&view, cx).compose().pictures, [PictureSource::Pasted { bytes: Arc::new(b"png".to_vec()), ext: "png".into() }]);
        let src = tempfile::tempdir().unwrap();
        let (shot, pdf) = (file(&src, "shot.png"), file(&src, "paper.pdf"));
        *ways.offer.borrow_mut() = PasteOffer { files: vec![pdf, shot], has_text: true, images: vec![("public.tiff".into(), b"icon".to_vec())] };
        keys(cx, "secondary-v");
        settle(cx);
        assert_eq!(chip_labels(cx), ["Pasted picture", "shot.png"]);
        assert_eq!(line(&view, cx).as_deref(), Some("Didn't attach 1 file · it isn't a picture"));
        assert_eq!(field_text(cx), "abcabc");
        // The editor's menu: Paste.
        *ways.offer.borrow_mut() = image_offer("public.jpeg", b"jpeg");
        pick_in_editor(&view, cx, "Paste");
        assert_eq!(chip_labels(cx), ["Pasted picture", "shot.png", "Pasted picture"]);
        assert_eq!(field_text(cx), "abcabc");
        assert_eq!(ways.read.get(), 4, "each paste read the clipboard once");
    }

    /// Pick 7: where the paste reads what GPUI read of the clipboard (off the Mac), a copied screenshot (a BMP on
    /// Windows) becomes a chip, as a PNG; copied picture files become chips; text pastes as ever.
    #[gpui::test]
    fn a_copied_screenshot_pastes_as_a_chip_where_gpui_reads_the_clipboard(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        view.update(cx, |v, _| v.set_ways_in(WaysIn { paste: Rc::new(offer_from), ..WaysIn::none() }));
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Bmp, bmp(2, 2))));
        keys(cx, "secondary-v");
        settle(cx);
        assert_eq!((field_text(cx), chip_labels(cx)), (String::new(), vec!["Pasted picture".to_string()]));
        let pictures = ctl(&view, cx).compose().pictures.clone();
        let [PictureSource::Pasted { bytes, ext }] = &pictures[..] else { panic!("{pictures:?}") };
        assert!(ext == "png" && bytes.starts_with(PNG_SIGNATURE));
        let src = tempfile::tempdir().unwrap();
        let mut copied = ClipboardItem::new_string("shot.png".into());
        copied.entries.insert(0, ClipboardEntry::ExternalPaths(ExternalPaths(vec![file(&src, "shot.png")].into())));
        cx.write_to_clipboard(copied);
        keys(cx, "secondary-v");
        settle(cx);
        assert_eq!(chip_labels(cx), ["Pasted picture", "shot.png"]);
        cx.write_to_clipboard(ClipboardItem::new_string("text".into()));
        keys(cx, "secondary-v");
        settle(cx);
        assert_eq!((field_text(cx), chip_labels(cx).len()), ("text".to_string(), 2));
    }

    // --- drops

    /// Files that come over the card and leave drop nothing. Dropped, the pictures among them become chips and the
    /// rest are counted. (The drop line is a note's: 2b.)
    #[gpui::test]
    fn files_dropped_on_compose_become_chips_and_files_that_leave_drop_nothing(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let src = tempfile::tempdir().unwrap();
        let (shot, pdf) = (file(&src, "shot.png"), file(&src, "paper.pdf"));
        let at = on_card(&view, cx);
        drag_in(cx, at, std::slice::from_ref(&shot));
        drag_to(cx, at + point(px(10.), px(0.)));
        drag_out(cx);
        settle(cx);
        assert!(chip_labels(cx).is_empty(), "nothing dropped");
        drag_in(cx, at, &[shot, pdf]);
        drop_at(cx, at);
        settle(cx);
        assert_eq!(chip_labels(cx), ["shot.png"]);
        assert_eq!(line(&view, cx).as_deref(), Some("Didn't attach 1 file · it isn't a picture"));
        assert!(ctl(&view, cx).can_save(), "a picture alone saves");
    }

    /// Files dropped while the panel hides (its window still there) join nothing, nor the next show. The drop made this
    /// app the active one all the same: on the Mac the app the files came from is the active one again.
    #[gpui::test]
    fn files_dropped_while_the_panel_hides_change_nothing(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        drag_in(cx, at, &[file(&src, "shot.png")]);
        run_deferred();
        hide(&view, cx);
        ops.calls.take();
        drop_at(cx, at);
        settle(cx);
        assert!(ctl(&view, cx).compose().pictures.is_empty() && chip_labels(cx).is_empty(), "nothing joined the hidden panel");
        assert_eq!(front_calls(&ops), on_mac(&["restore_drag_front"]), "given back, and the hiding panel isn't raised");
        show(&view, cx);
        settle(cx);
        assert!(ctl(&view, cx).compose().pictures.is_empty());
    }

    /// The calls a test made on the panel's window that touch the app in front or the keyboard, since the last.
    fn front_calls(ops: &FakePanel) -> Vec<String> {
        let touch = ["record_front", "restore_front", "record_drag_front", "restore_drag_front", "raise"];
        ops.calls.take().into_iter().filter(|c| touch.contains(&c.as_str())).collect()
    }

    /// `calls` on the Mac; none elsewhere, where nothing gives the app in front back.
    fn on_mac(calls: &[&str]) -> Vec<String> {
        if cfg!(target_os = "macos") { calls.iter().map(|c| c.to_string()).collect() } else { Vec::new() }
    }

    /// After a key in the panel GPUI counts nothing as hovered; a drop is taken all the same, as the Slint app takes
    /// one anywhere in the window.
    #[gpui::test]
    fn a_drop_after_typing_attaches(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        keys(cx, "h i");
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        drag_in(cx, at, &[file(&src, "shot.png")]);
        drop_at(cx, at);
        settle(cx);
        assert_eq!((chip_labels(cx), field_text(cx)), (vec!["shot.png".to_string()], "hi".to_string()));
    }

    /// Under the tag popup (its catcher covers the card) a drop attaches, and the popup stays as it was: the Slint
    /// app's drop never reaches what is drawn.
    #[gpui::test]
    fn a_drop_under_the_tag_popup_attaches_and_leaves_the_popup_be(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#wo");
        let before = popup_of(&view, cx);
        assert!(before.open && before.labels == ["#work"], "{before:?}");
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        drag_in(cx, at, &[file(&src, "shot.png")]);
        drag_to(cx, at + point(px(5.), px(0.)));
        drop_at(cx, at);
        settle(cx);
        assert_eq!(chip_labels(cx), ["shot.png"]);
        assert_eq!(popup_of(&view, cx), before);
        assert_eq!(field_text(cx), "#wo");
    }

    /// Off the card, where the window has room above it, a drop attaches too.
    #[gpui::test]
    fn a_drop_off_the_card_attaches(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let card_top = on_card(&view, cx).y - px(40.);
        let off = point(px(20.), px(10.));
        assert!(off.y < card_top, "above the card: {off:?}, the card from about {card_top:?}");
        let src = tempfile::tempdir().unwrap();
        drag_in(cx, off, &[file(&src, "shot.png")]);
        drop_at(cx, off);
        settle(cx);
        assert_eq!(chip_labels(cx), ["shot.png"]);
    }

    /// GPUI makes this app the active one at a drop. On the Mac, with the panel not having the keyboard (the files come
    /// from Finder), the app in front is remembered at the drag's first move into the window, once, in a record of the
    /// drag's own; after the drop one native call makes it the active one again, and the panel isn't raised (the Slint
    /// app's drop leaves the keyboard where it is) nor the shell told anything. A drag that leaves remembers anew next
    /// time, and gives nothing back. Elsewhere none of these is asked.
    #[gpui::test]
    fn a_drop_gives_the_drags_app_back_and_leaves_the_keyboard_where_it_was(cx: &mut TestAppContext) {
        let (view, ops, cx, raised) = panel_in_a_window_raising(cx);
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        ops.calls.take();
        ops.key.set(false);
        drag_in(cx, at, &[file(&src, "shot.png")]);
        drag_to(cx, at + point(px(5.), px(0.)));
        drag_to(cx, at + point(px(10.), px(0.)));
        run_deferred();
        assert_eq!(front_calls(&ops), on_mac(&["record_drag_front"]), "at the drag's first move, once");
        drop_at(cx, at);
        run_deferred();
        assert_eq!(front_calls(&ops), on_mac(&["restore_drag_front"]), "Finder keeps the keyboard");
        settle(cx);
        assert_eq!(chip_labels(cx), ["shot.png"]);
        assert!(raised.borrow().is_empty(), "nothing for the shell: {:?}", raised.borrow());
        drag_in(cx, at, &[file(&src, "c.png")]);
        drag_out(cx);
        settle(cx);
        let calls = front_calls(&ops);
        assert_eq!(calls, on_mac(&["record_drag_front"]), "a new drag remembers anew; one that leaves gives none back");
    }

    /// The panel has the keyboard as the drag comes in (from what doesn't take it: a screenshot's thumbnail, a Finder
    /// window ⌘-dragged from behind), while another app is the active one: the panel never activates this one. The drop
    /// did; on the Mac the app in front is given back and the panel raised, keeping the keyboard. The shell is told
    /// just before, so this app's resign is no click-away, and once more on a later turn, once the raise has run. The
    /// hide still gives back the app the show remembered.
    #[gpui::test]
    fn a_drop_while_the_panel_has_the_keyboard_gives_the_front_app_back_without_a_click_away(cx: &mut TestAppContext) {
        let (view, ops, cx, raised) = panel_in_a_window_raising(cx);
        ops.front.set("Safari");
        // The shell's show remembers it.
        ops.record_front();
        ops.calls.take();
        ops.key.set(true);
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        drag_in(cx, at, &[file(&src, "b.png")]);
        drag_to(cx, at + point(px(5.), px(0.)));
        run_deferred();
        assert_eq!(front_calls(&ops), on_mac(&["record_drag_front"]));
        drop_at(cx, at);
        run_deferred();
        assert_eq!(front_calls(&ops), on_mac(&["restore_drag_front", "raise"]));
        let guard = if cfg!(target_os = "macos") { vec![Input::GivingFrontBack] } else { vec![] };
        assert_eq!(*raised.borrow(), guard, "up before the restore, and still up once the raise ran");
        settle(cx);
        let both = if cfg!(target_os = "macos") { vec![Input::GivingFrontBack, Input::FrontGivenBack] } else { vec![] };
        assert_eq!(*raised.borrow(), both, "down on a later turn");
        type_text(cx, "x");
        assert_eq!(chip_labels(cx), ["b.png"]);
        assert_eq!(field_text(cx), "x", "the keyboard is still the field's");
        assert_eq!(ops.front.get(), "Safari", "the app in front at the drag");
        // The shell's hide gives back what the show remembered.
        ops.front.set("Finder");
        ops.restore_front();
        assert_eq!(ops.front.get(), "Safari");
    }

    /// A hide lands after the drop was taken, between the check that the panel shows and the restore and raise that
    /// follow: the app in front is given back all the same, the hidden panel isn't raised, and the shell's guard comes
    /// down at that hide (its `order_out`), before the guard's own end arrives.
    #[gpui::test]
    fn a_hide_between_a_drops_check_and_its_raise_raises_nothing(cx: &mut TestAppContext) {
        let (view, ops, cx, raised) = panel_in_a_window_raising(cx);
        ops.key.set(true);
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        drag_in(cx, at, &[file(&src, "b.png")]);
        drag_to(cx, at + point(px(5.), px(0.)));
        run_deferred();
        ops.calls.take();
        drop_at(cx, at);
        // The shell's hide (an Esc), deferred right behind the drop's first call.
        let (o, c, r) = (ops.clone(), ctl(&view, cx), raised.clone());
        defer_native(move || {
            r.borrow_mut().push(Input::Esc);
            o.hide();
            c.hidden("");
        });
        run_deferred();
        let touch = ["hide", "restore_drag_front", "raise"];
        let calls: Vec<String> = ops.calls.take().into_iter().filter(|c| touch.contains(&c.as_str())).collect();
        let want = if cfg!(target_os = "macos") { vec!["hide", "restore_drag_front"] } else { vec!["hide"] };
        assert_eq!(calls, want, "no raise of the hidden panel");
        settle(cx);
        let mut shell = Shell::new(WindowBehavior::HideOnClickAway);
        let mut host = FakeHost::default();
        shell.handle(Input::Hotkey, &mut host);
        for i in raised.borrow().iter() {
            shell.handle(*i, &mut host);
            if *i == Input::Esc {
                assert!(!shell.visible && !shell.giving_front_back, "down at the hide");
            }
        }
        let heard = if cfg!(target_os = "macos") {
            vec![Input::GivingFrontBack, Input::Esc, Input::FrontGivenBack]
        } else {
            vec![Input::Esc]
        };
        assert_eq!(*raised.borrow(), heard);
        assert!(!shell.giving_front_back);
    }

    /// Files that come into the window and leave arm nothing: a click after them attaches nothing, and the next drag's
    /// drop attaches its own files alone.
    #[gpui::test]
    fn a_drag_that_leaves_arms_nothing(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        drag_in(cx, at, &[file(&src, "shot.png")]);
        drag_to(cx, at + point(px(5.), px(0.)));
        drag_out(cx);
        settle(cx);
        cx.simulate_click(at, Modifiers::none());
        settle(cx);
        let none = chip_labels(cx).is_empty() && ctl(&view, cx).compose().pictures.is_empty();
        assert!(none, "the click attached nothing");
        drag_in(cx, at, &[file(&src, "other.png")]);
        drop_at(cx, at);
        settle(cx);
        assert_eq!(chip_labels(cx), ["other.png"]);
    }

    /// Shown over Safari; the user goes to Finder (the panel stays) and drags a file from it onto the panel. The drop
    /// gives Finder back, and the show's record stands: the hide gives Safari back, as the Slint app's does.
    #[gpui::test]
    fn a_drag_keeps_the_shows_front_app_for_the_hide(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        ops.front.set("Safari");
        // The shell's show remembers it.
        ops.record_front();
        ops.calls.take();
        ops.front.set("Finder");
        let src = tempfile::tempdir().unwrap();
        let at = on_card(&view, cx);
        drag_in(cx, at, &[file(&src, "shot.png")]);
        drag_to(cx, at + point(px(5.), px(0.)));
        run_deferred();
        drop_at(cx, at);
        settle(cx);
        assert_eq!(chip_labels(cx), ["shot.png"]);
        assert_eq!(ops.front.get(), "Finder", "the app the files came from");
        let calls = ops.calls.take();
        let shows = calls.iter().any(|c| c == "record_front" || c == "restore_front");
        assert!(!shows, "the show's record untouched: {calls:?}");
        // The shell's hide gives back what the show remembered.
        ops.restore_front();
        assert_eq!(ops.front.get(), "Safari");
    }
}
