//! One `connect` for a column's window callbacks, whichever window shows it (`ColumnWindow`: the panel now, the browse
//! window later), and the macro that makes a Slint window one.
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, SharedString, Weak};

use super::{ColumnCtl, ColumnUi};
use crate::{ColumnKey, PictureAction};

/// A Slint window that shows a `NoteColumn` and re-exposes its properties and callbacks under the same names.
pub trait ColumnWindow: ColumnUi + ComponentHandle + 'static {
    fn on_run_edited(&self, f: impl FnMut(i32, SharedString) + 'static);
    fn on_run_focused(&self, f: impl FnMut(i32) + 'static);
    fn on_run_caret_moved(&self, f: impl FnMut(i32, i32, SharedString) + 'static);
    fn on_column_key(&self, f: impl FnMut(ColumnKey) -> bool + 'static);
    fn on_column_typed(&self, f: impl FnMut(SharedString) + 'static);
    fn on_picture_clicked(&self, f: impl FnMut(i32, bool) + 'static);
    fn on_picture_drag(&self, f: impl FnMut(i32, f32) -> f32 + 'static);
    fn on_picture_dropped(&self, f: impl FnMut(bool) + 'static);
    fn on_picture_resizing(&self, f: impl FnMut(i32, f32) -> f32 + 'static);
    fn on_picture_resized(&self, f: impl FnMut(i32, f32) + 'static);
    fn on_picture_action(&self, f: impl FnMut(PictureAction) + 'static);
    fn on_picture_menu(&self, f: impl FnMut(i32, f32, f32) + 'static);
    fn on_files_hover(&self, f: impl FnMut(f32) -> f32 + 'static);
}

/// `impl ColumnUi` and `impl ColumnWindow` for a Slint window type, forwarding to its generated methods.
#[macro_export]
macro_rules! column_window {
    ($w:ty) => {
        impl $crate::panel::column_ctl::ColumnUi for $w {
            fn show_column(&self, on: bool) {
                self.set_column_mode(on);
            }
            fn set_rows(&self, rows: ::slint::ModelRc<$crate::PieceRow>) {
                self.set_pieces(rows);
            }
            fn mirror(&self, text: &str) {
                self.set_text(text.into());
            }
            fn focus_run(&self, i: usize, at: Option<usize>) {
                self.invoke_focus_run(i as i32, at.map_or(-1, |a| a as i32));
            }
            fn focused_run(&self) -> Option<usize> {
                usize::try_from(self.get_focused_run()).ok()
            }
            fn run_caret(&self) -> usize {
                self.get_run_caret().max(0) as usize
            }
            fn run_anchor(&self) -> usize {
                self.get_run_anchor().max(0) as usize
            }
            fn column_width(&self) -> f32 {
                self.get_column_w()
            }
            fn scale(&self) -> f32 {
                ::slint::ComponentHandle::window(self).scale_factor()
            }
            fn reset_view(&self) {
                self.invoke_reset_column();
            }
            fn has_keyboard(&self) -> bool {
                self.get_column_has_keyboard()
            }
            fn renumber(&self, i: usize, at: usize) {
                self.invoke_renumber_run(i as i32, at as i32);
            }
            fn read_only(&self) -> bool {
                self.get_read_only()
            }
            fn focus_column(&self) {
                self.invoke_focus_column();
            }
            fn caret_point(&self, i: usize, at: usize) -> (f32, f32) {
                let p = self.invoke_caret_point(i as i32, at as i32);
                (p.x, p.y)
            }
            fn row_height(&self, i: usize) -> f32 {
                self.invoke_row_height(i as i32)
            }
            fn line_top(&self, i: usize, at: usize) -> f32 {
                self.invoke_line_top(i as i32, at as i32)
            }
        }

        // `<$w>::on_x` names the window's own (generated) method: an inherent method wins over a trait's.
        // A window missing one of the thirteen callbacks makes `<$w>::on_x` resolve to the trait method: fail the build.
        #[deny(unconditional_recursion)]
        impl $crate::panel::column_ctl::ColumnWindow for $w {
            fn on_run_edited(&self, f: impl FnMut(i32, ::slint::SharedString) + 'static) {
                <$w>::on_run_edited(self, f)
            }
            fn on_run_focused(&self, f: impl FnMut(i32) + 'static) {
                <$w>::on_run_focused(self, f)
            }
            fn on_run_caret_moved(&self, f: impl FnMut(i32, i32, ::slint::SharedString) + 'static) {
                <$w>::on_run_caret_moved(self, f)
            }
            fn on_column_key(&self, f: impl FnMut($crate::ColumnKey) -> bool + 'static) {
                <$w>::on_column_key(self, f)
            }
            fn on_column_typed(&self, f: impl FnMut(::slint::SharedString) + 'static) {
                <$w>::on_column_typed(self, f)
            }
            fn on_picture_clicked(&self, f: impl FnMut(i32, bool) + 'static) {
                <$w>::on_picture_clicked(self, f)
            }
            fn on_picture_drag(&self, f: impl FnMut(i32, f32) -> f32 + 'static) {
                <$w>::on_picture_drag(self, f)
            }
            fn on_picture_dropped(&self, f: impl FnMut(bool) + 'static) {
                <$w>::on_picture_dropped(self, f)
            }
            fn on_picture_resizing(&self, f: impl FnMut(i32, f32) -> f32 + 'static) {
                <$w>::on_picture_resizing(self, f)
            }
            fn on_picture_resized(&self, f: impl FnMut(i32, f32) + 'static) {
                <$w>::on_picture_resized(self, f)
            }
            fn on_picture_action(&self, f: impl FnMut($crate::PictureAction) + 'static) {
                <$w>::on_picture_action(self, f)
            }
            fn on_picture_menu(&self, f: impl FnMut(i32, f32, f32) + 'static) {
                <$w>::on_picture_menu(self, f)
            }
            fn on_files_hover(&self, f: impl FnMut(f32) -> f32 + 'static) {
                <$w>::on_files_hover(self, f)
            }
        }
    };
}

/// What a host is told when the column's text changes: the text joined, and whether it was typed.
pub type Changed = dyn Fn(&str, bool);

/// What the window hosting a column supplies.
pub struct ColumnHost {
    /// The column on show now, if any (the panel's note view is injected late).
    pub column: Rc<dyn Fn() -> Option<Rc<ColumnCtl>>>,
    /// A popup (the `#` popup, the link picker) has the keys.
    pub popup_open: Rc<dyn Fn() -> bool>,
    /// Runs for text typed in a run (`typed` is then true), with the text joined. Undo, redo and changes to the pieces
    /// (a picture moved, resized or removed, link edits) come through `ColumnCtl::set_on_change`: the host wires that too.
    pub changed: Rc<Changed>,
    /// A picture's menu should open (the panel first grows its frame to fit it).
    pub menu: Rc<dyn Fn()>,
}

/// The column on show and its window, when both are there.
fn both<W: ComponentHandle>(ui: &Weak<W>, column: &dyn Fn() -> Option<Rc<ColumnCtl>>) -> Option<(Rc<ColumnCtl>, W)> {
    Some((column()?, ui.upgrade()?))
}

/// Binds `ui`'s thirteen column callbacks to the column `host` has on show: while it has none, each does nothing
/// (`column-key` takes no key, `picture-drag` and `files-hover` show no drop line, `picture-resizing` shows the width
/// asked).
pub fn connect<W: ColumnWindow>(ui: &W, host: ColumnHost) {
    let ColumnHost { column, popup_open, changed, menu } = host;
    // Typed in a run: the column takes it and mirrors it, and the host follows with the text joined.
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_run_edited(move |i, text| {
        let Some((c, ui)) = both(&w, &*c) else { return };
        if let Some(joined) = c.on_run_edited(&ui, i.max(0) as usize, &text) {
            changed(&joined, true);
        }
    });
    // Another run took the keyboard: typing there is an undo step of its own.
    let c = column.clone();
    ui.on_run_focused(move |i| {
        if let Some(c) = c() {
            c.run_focused(i.max(0) as usize);
        }
    });
    // Where a run's caret is: leaving a line whose link is edited classifies it again.
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_run_caret_moved(move |i, caret, text| {
        let Some((col, ui)) = both(&w, &*c) else { return };
        let left = col.caret_moved(&ui, i.max(0) as usize, caret.max(0) as usize, &text);
        // The line opened before a leading picture, left empty, goes on the next turn: the run reporting still reads its
        // own row number until then.
        if left {
            let (w, c) = (w.clone(), c.clone());
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some((col, ui)) = both(&w, &*c) {
                    col.close_left_head(&ui);
                }
            });
        }
    });
    // A key at the column moves across runs and pictures and acts on the picture selected; an open popup keeps its keys.
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_column_key(move |k| {
        let Some((c, ui)) = both(&w, &*c) else { return false };
        c.on_key(&ui, &k, popup_open())
    });
    // What the column took in while a picture was selected (typed, composed or pasted).
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_column_typed(move |t| {
        if let Some((c, ui)) = both(&w, &*c) {
            c.on_typed(&ui, &t);
        }
    });
    // A click on a picture opens it full size (⌥: edits its link).
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_picture_clicked(move |i, alt| {
        if let Some((c, ui)) = both(&w, &*c) {
            c.picture_clicked(&ui, i.max(0) as usize, alt);
        }
    });
    // A picture dragged by its grip, or after a held press, moves where it is let go; its corner handle resizes it.
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_picture_drag(move |i, y| match both(&w, &*c) {
        Some((c, ui)) => c.drag_to(&ui, i.max(0) as usize, y).unwrap_or(-1.0),
        None => -1.0,
    });
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_picture_dropped(move |drop| {
        if let Some((c, ui)) = both(&w, &*c) {
            c.drag_end(&ui, drop);
        }
    });
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_picture_resizing(move |i, width| match both(&w, &*c) {
        Some((c, ui)) => c.resize_preview(&ui, i.max(0) as usize, width),
        None => width,
    });
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_picture_resized(move |i, width| {
        if let Some((c, ui)) = both(&w, &*c) {
            c.resize_picture(&ui, i.max(0) as usize, width);
        }
    });
    // Files hovering over the window show where they would land (the drop line).
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_files_hover(move |y| match both(&w, &*c) {
        Some((c, ui)) => c.hover_files(&ui, y).unwrap_or(-1.0),
        None => -1.0,
    });
    // The open picture menu's choices.
    let (w, c) = (ui.as_weak(), column.clone());
    ui.on_picture_action(move |a| {
        if let Some((c, ui)) = both(&w, &*c) {
            c.menu_action(&ui, a);
        }
    });
    // A picture's menu is for that picture (the column keeps which), and the host makes room for it, then opens it.
    ui.on_picture_menu(move |i, _, _| {
        if let Some(c) = column() {
            c.menu_opened(i.max(0) as usize);
            menu();
        }
    });
}
