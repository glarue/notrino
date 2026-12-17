//! Benchmark spike: the GPUI quick-capture panel, drawing and doing what ../slint-panel does. The text field is
//! adapted from gpui's `examples/input.rs` (made multi-line, with Slint's caret blink). See ../README.md for the log
//! contract and for what differs from the Slint panel. On Windows: GPUI's own Windows platform (D3D11 presenting through
//! DirectComposition) and the Win32 panel host in ../common/win_panel.rs (../README-WINDOWS.md).

use std::cell::Cell;
#[cfg(target_os = "macos")]
use std::cell::RefCell;
use std::io::Write;
use std::ops::Range;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use gpui::{
    actions, div, fill, point, prelude::*, px, relative, rgb, size, App, AsyncApp, Bounds, Context, CursorStyle,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, GlobalElementId, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, PaintQuad, Pixels, Point, SharedString, Style, Subscription, Task, TextAlign,
    TextRun, UTF16Selection, UnderlineStyle, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, WrappedLine,
};
#[cfg(target_os = "macos")]
use gpui::WindowingRequest;
#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2::runtime::{AnyObject, Bool};
#[cfg(target_os = "macos")]
use objc2::{sel, MainThreadMarker};
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSScreen, NSView, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSPoint, NSString, NSUserDefaults};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(windows)]
#[path = "../../common/win_panel.rs"]
mod win_panel;

const STACK: &str = "gpui";
/// The card's text: 15 px system font, light on dark, lines 18 px apart (about the natural line height of 15 px SF Pro,
/// which Slint's TextInput uses).
const FONT_SIZE: f32 = 15.0;
const LINE_HEIGHT: f32 = 18.0;
const TEXT_COLOR: u32 = 0xe6e6e6;
const CARD_COLOR: u32 = 0x1e1f24;

fn now_us() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros()
}

/// ~/Library/Logs/notrino-bench on macOS, `logs` next to the exe on Windows.
fn log_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    return win_panel::logs_dir();
    #[cfg(not(windows))]
    std::path::PathBuf::from(std::env::var("HOME").unwrap()).join("Library/Logs/notrino-bench")
}

/// Appends one JSON line to <log dir>/gpui.jsonl (`extra` starts with a comma, or is empty).
fn log(ev: &str, extra: &str) {
    let line = format!("{{\"stack\":\"{STACK}\",\"ev\":\"{ev}\",\"t_us\":{}{extra}}}\n", now_us());
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{STACK}.jsonl"))) {
        let _ = f.write_all(line.as_bytes());
    }
}

thread_local! {
    #[cfg(target_os = "macos")]
    static WIN: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
    /// Set by `focused`: the next drawn frame logs `frame`.
    static AWAIT_FRAME: Cell<bool> = const { Cell::new(false) };
    /// False from a show until `focused` is logged.
    static FOCUS_LOGGED: Cell<bool> = const { Cell::new(true) };
    /// The text length after the latest edit not yet on screen: the next drawn frame logs `typed_frame`.
    static AWAIT_TYPED: Cell<Option<usize>> = const { Cell::new(None) };
}

/// The caret's whole visible-hidden cycle, by Slint 1.18.1's rule on macOS (`cursor_flash_cycle` in
/// i-slint-backend-winit): none when Accessibility asks for a non-blinking caret, else `NSTextInsertionPointBlinkPeriod`
/// from the user defaults, else 1000 ms. GPUI has no caret of its own; this one toggles every half cycle, as Slint's.
#[cfg(target_os = "macos")]
fn cursor_flash_cycle() -> Duration {
    extern "C" {
        fn dlopen(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> *mut std::ffi::c_void;
        fn dlsym(handle: *mut std::ffi::c_void, symbol: *const std::ffi::c_char) -> *mut std::ffi::c_void;
    }
    let prefers_steady = unsafe {
        let fw = dlopen(c"/System/Library/Frameworks/Accessibility.framework/Accessibility".as_ptr(), 1);
        let sym = if fw.is_null() { std::ptr::null_mut() } else { dlsym(fw, c"AXPrefersNonBlinkingTextInsertionIndicator".as_ptr()) };
        !sym.is_null() && std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn() -> Bool>(sym)().as_bool()
    };
    if prefers_steady {
        return Duration::ZERO;
    }
    let period = NSUserDefaults::standardUserDefaults().integerForKey(&NSString::from_str("NSTextInsertionPointBlinkPeriod"));
    match period {
        p if p < 0 => Duration::ZERO,
        0 => Duration::from_millis(1000),
        p => Duration::from_millis(p as u64),
    }
}

/// Windows: Slint's rule there (`GetCaretBlinkTime`), the same as the Slint panel's.
#[cfg(windows)]
fn cursor_flash_cycle() -> Duration {
    win_panel::caret_blink_cycle()
}

#[cfg(target_os = "macos")]
/// GPUI's `WindowKind::PopUp` already makes an NSPanel (its `GPUIPanel` class) with NonactivatingPanel and
/// CanJoinAllSpaces | FullScreenAuxiliary, but Titled | FullSizeContentView, at the pop-up level (101), and with
/// NSPanel's hidesOnDeactivate. This brings it to the treatment the Slint panel gets (Notrino's): Borderless |
/// NonactivatingPanel, `_setPreventsActivation:`, a floating panel at the floating level, never hidden on deactivation,
/// with the system shadow, and with AppKit's default ordering animation (as winit's window; GPUI sets UtilityWindow for a
/// pop-up). GPUI's own transparent background stays (a 0.0001-alpha black, not clearColor).
fn make_panel(ns: &NSWindow) {
    ns.setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
    ns.setAnimationBehavior(NSWindowAnimationBehavior::Default);
    unsafe {
        let o: &AnyObject = ns;
        let ok: bool = objc2::msg_send![o, respondsToSelector: sel!(_setPreventsActivation:)];
        if ok {
            let _: () = objc2::msg_send![o, _setPreventsActivation: true];
        }
        let _: () = objc2::msg_send![o, setFloatingPanel: true];
    }
    ns.setHidesOnDeactivate(false);
    ns.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
    ns.setLevel(3); // NSFloatingWindowLevel
    ns.setHasShadow(true);
}

#[cfg(target_os = "macos")]
fn center_on_main_screen(win: &NSWindow) {
    let mtm = MainThreadMarker::new().unwrap();
    if let Some(s) = NSScreen::mainScreen(mtm) {
        let (f, w) = (s.frame(), win.frame().size);
        win.setFrameOrigin(NSPoint::new(
            f.origin.x + ((f.size.width - w.width) / 2.0).round(),
            f.origin.y + ((f.size.height - w.height) / 2.0).round(),
        ));
    }
}

#[cfg(target_os = "macos")]
fn ns_window() -> Option<Retained<NSWindow>> {
    WIN.with(|w| w.borrow().clone())
}

fn note_focused() {
    if !FOCUS_LOGGED.replace(true) {
        log("focused", "");
        AWAIT_FRAME.set(true);
    }
}

/// Orders the same window front and makes it key, as the Slint panel does. Runs from the hotkey task, outside any
/// GPUI update: `makeKeyWindow` lets GPUI draw synchronously (its `windowDidBecomeKey:` handler), which needs the app.
#[cfg(target_os = "macos")]
fn show_panel(cx: &mut AsyncApp, handle: WindowHandle<Root>) {
    let Some(win) = ns_window() else { return };
    FOCUS_LOGGED.set(false);
    AWAIT_FRAME.set(false);
    center_on_main_screen(&win);
    win.setAlphaValue(1.0); // as the Slint panel (Notrino's `unconceal`)
    win.orderFrontRegardless();
    win.makeKeyWindow();
    VISIBLE.set(true);
    log("shown", "");
    let _ = handle.update(cx, |root, window, cx| {
        let fh = root.input.read(cx).focus_handle.clone();
        window.focus(&fh, cx);
        if window.is_window_active() && fh.is_focused(window) {
            note_focused();
        }
        window.refresh();
    });
}

#[cfg(target_os = "macos")]
fn hide_panel() {
    let Some(win) = ns_window() else { return };
    win.orderOut(None);
    VISIBLE.set(false);
    AWAIT_FRAME.set(false);
    log("hidden", "");
}

/// Windows: the shared Win32 show (topmost, centered, then foreground and focused), then GPUI's focus as on macOS.
/// Runs from the hotkey task, outside any GPUI update: the Win32 calls send messages to GPUI's window procedure
/// synchronously (activation, move), and its handlers need the app.
#[cfg(windows)]
fn show_panel(cx: &mut AsyncApp, handle: WindowHandle<Root>) {
    let hwnd = win_panel::hwnd();
    if hwnd.is_null() {
        return;
    }
    FOCUS_LOGGED.set(false);
    AWAIT_FRAME.set(false);
    let shown = win_panel::show(hwnd);
    VISIBLE.set(true);
    log("shown", &shown.json());
    let _ = handle.update(cx, |root, window, cx| {
        let fh = root.input.read(cx).focus_handle.clone();
        window.focus(&fh, cx);
        if window.is_window_active() && fh.is_focused(window) {
            note_focused();
        }
        window.refresh();
    });
}

/// Windows: the foreground goes back to the window that had it, then `SW_HIDE`.
#[cfg(windows)]
fn hide_panel() {
    let hwnd = win_panel::hwnd();
    if hwnd.is_null() {
        return;
    }
    win_panel::hide(hwnd);
    VISIBLE.set(false);
    AWAIT_FRAME.set(false);
    log("hidden", "");
}

/// Hand check (`--show` or BENCH_SHOW_AT_LAUNCH=1): show once at launch, as the hotkey would.
fn show_at_launch() -> bool {
    std::env::var_os("BENCH_SHOW_AT_LAUNCH").is_some() || std::env::args().any(|a| a == "--show")
}

actions!(bench_panel, [Backspace, Delete, Left, Right, Newline, HidePanel]);

/// A multi-line text field: gpui's `examples/input.rs` with wrapped, newline-separated lines and a blinking caret.
/// No selection drawing, undo, clipboard or vertical caret movement.
struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    /// Each drawn line (a paragraph, wrapped) with the byte offset it starts at.
    last_layout: Option<Vec<(usize, WrappedLine)>>,
    last_bounds: Option<Bounds<Pixels>>,
    blink_cycle: Duration,
    cursor_visible: bool,
    /// Toggles the caret every half cycle; dropping it stops the blink.
    blink_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl TextInput {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            // As Slint's TextInput: the caret shows (and blinks) while the window is key and the field focused.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && this.focus_handle.is_focused(window) {
                    this.restart_blink(cx);
                    note_focused();
                } else {
                    this.stop_blink(cx);
                }
            }),
            cx.on_focus_in(&focus_handle, window, |this, window, cx| {
                if window.is_window_active() {
                    this.restart_blink(cx);
                    note_focused();
                }
            }),
        ];
        Self {
            focus_handle,
            content: SharedString::default(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            blink_cycle: cursor_flash_cycle(),
            cursor_visible: false,
            blink_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Shows the caret and (re)starts its blink: on focus and after every edit or move, as Slint does.
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        cx.notify();
        let half = self.blink_cycle / 2;
        if half.is_zero() {
            self.blink_task = None;
            return;
        }
        self.blink_task = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(half).await;
            let alive = this
                .update(cx, |this, cx| {
                    this.cursor_visible = !this.cursor_visible;
                    cx.notify();
                })
                .is_ok();
            if !alive {
                break;
            }
        }));
    }

    fn stop_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_task = None;
        if self.cursor_visible {
            self.cursor_visible = false;
            cx.notify();
        }
    }

    /// After every change to the text: the `text` event, and the next frame logs `typed_frame`.
    fn edited(&mut self, window: &Window, cx: &mut Context<Self>) {
        let len = self.content.chars().count();
        log("text", &format!(",\"len\":{len}"));
        AWAIT_TYPED.set(Some(len));
        window.notify_text_input_changed(&self.focus_handle);
        self.restart_blink(cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx)
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx)
        }
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_text_in_range(None, "\n", window, cx)
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.index_for_position(event.position);
        self.move_to(ix, window, cx)
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        self.restart_blink(cx);
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    /// The byte offset nearest a window position, from the last drawn layout.
    fn index_for_position(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(lines)) = (self.last_bounds.as_ref(), self.last_layout.as_ref()) else {
            return self.content.len();
        };
        let lh = px(LINE_HEIGHT);
        let mut top = bounds.top();
        for (start, line) in lines {
            let h = line.size(lh).height;
            if position.y < top + h {
                let local = point(position.x - bounds.left(), (position.y - top).max(px(0.)));
                let (Ok(ix) | Err(ix)) = line.closest_index_for_position(local, lh);
                return start + ix;
            }
            top += h;
        }
        self.content.len()
    }

    /// Where the caret for byte `offset` goes, in window coordinates (its top-left), from the last drawn layout.
    fn position_for_offset(&self, offset: usize) -> Option<Point<Pixels>> {
        let bounds = self.last_bounds?;
        caret_position(self.last_layout.as_ref()?, offset, bounds.origin)
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content.grapheme_indices(true).rev().find_map(|(idx, _)| (idx < offset).then_some(idx)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

/// The caret's top-left for byte `offset` in `lines` (each with the byte offset it starts at), drawn from `origin`.
fn caret_position(lines: &[(usize, WrappedLine)], offset: usize, origin: Point<Pixels>) -> Option<Point<Pixels>> {
    let lh = px(LINE_HEIGHT);
    let mut top = origin.y;
    for (start, line) in lines {
        if offset >= *start && offset <= start + line.len() {
            let p = line.position_for_index(offset - start, lh)?;
            return Some(point(origin.x + p.x, top + p.y));
        }
        top += line.size(lh).height;
    }
    None
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selected_range), reversed: self.selection_reversed })
    }

    fn set_selected_text_range(&mut self, range_utf16: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.content = (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..]).into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        self.marked_range.take();
        self.edited(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.content = (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..]).into();
        self.marked_range = (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        self.edited(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let start = self.position_for_offset(range.start)?;
        let end = self.position_for_offset(range.end).filter(|e| e.y == start.y).unwrap_or(start);
        Some(Bounds::from_corners(start, point(end.x, start.y + px(LINE_HEIGHT))))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx).into_iter().collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.last_layout.as_ref()?;
        Some(self.offset_to_utf16(self.index_for_position(point)))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    lines: Vec<(usize, WrappedLine)>,
    cursor: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let style = window.text_style();
        let run = TextRun {
            len: content.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match input.marked_range.as_ref() {
            Some(marked) => [
                TextRun { len: marked.start, ..run.clone() },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle { color: Some(run.color), thickness: px(1.0), wavy: false }),
                    ..run.clone()
                },
                TextRun { len: content.len() - marked.end, ..run },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect(),
            None => vec![run],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let shaped = window
            .text_system()
            .shape_text(content, font_size, &runs, Some(bounds.size.width), None)
            .unwrap_or_default();
        let mut lines = Vec::with_capacity(shaped.len());
        let mut start = 0;
        for line in shaped {
            let len = line.len();
            lines.push((start, line));
            start += len + 1; // the '\n' between paragraphs
        }
        let cursor = (input.cursor_visible && input.selected_range.is_empty())
            .then(|| caret_position(&lines, input.cursor_offset(), bounds.origin))
            .flatten()
            .map(|p| fill(Bounds::new(p, size(px(2.), px(LINE_HEIGHT))), style.color));
        PrepaintState { lines, cursor }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(&focus_handle, ElementInputHandler::new(bounds, self.input.clone()), cx);
        let lh = px(LINE_HEIGHT);
        let mut top = bounds.top();
        for (_, line) in &prepaint.lines {
            let _ = line.paint(point(bounds.left(), top), lh, TextAlign::Left, None, window, cx);
            top += line.size(lh).height;
        }
        if focus_handle.is_focused(window) {
            if let Some(cursor) = prepaint.cursor.take() {
                window.paint_quad(cursor);
            }
        }
        let lines = std::mem::take(&mut prepaint.lines);
        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(lines);
            input.last_bounds = Some(bounds);
        });

        // The frame events. `cx.defer` runs at the end of the update that draws this frame, which also presents it
        // (`Window::present`: the Metal command buffer is committed with the drawable's present scheduled).
        let await_frame = AWAIT_FRAME.replace(false);
        let typed = AWAIT_TYPED.take();
        if await_frame || typed.is_some() {
            cx.defer(move |_| {
                if await_frame {
                    log("frame", "");
                }
                if let Some(len) = typed {
                    log("typed_frame", &format!(",\"len\":{len}"));
                }
            });
        }
    }
}

impl Render for TextInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .key_context("TextInput")
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::newline))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .text_size(px(FONT_SIZE))
            .line_height(px(LINE_HEIGHT))
            .text_color(rgb(TEXT_COLOR))
            .child(TextElement { input: cx.entity() })
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

static KEYDOWN_INSERT: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("BENCH_KEYDOWN_INSERT").is_some());
static DEBUG_KEYS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("BENCH_DEBUG_KEYS").is_some());

/// The window's root: transparent, holding the opaque card with the text field inset 16 px.
struct Root {
    input: Entity<TextInput>,
}

impl Root {
    fn hide(&mut self, _: &HidePanel, _window: &mut Window, _cx: &mut Context<Self>) {
        hide_panel();
    }
}

impl Render for Root {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .key_context("Panel")
            .on_action(cx.listener(Self::hide))
            // Bench only (BENCH_KEYDOWN_INSERT=1, set by run.sh): a printable key is inserted here. Keys the harness
            // posts to this pid reach GPUI but its normal route (NSTextInputContext -> insertText:) drops them, while
            // winit falls back to the event's characters. BENCH_DEBUG_KEYS=1 prints every key-down.
            .on_key_down(cx.listener(|this: &mut Self, ev: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>| {
                if *DEBUG_KEYS {
                    eprintln!("keydown key={:?} key_char={:?} mods={:?}", ev.keystroke.key, ev.keystroke.key_char, ev.keystroke.modifiers);
                }
                let m = &ev.keystroke.modifiers;
                if !*KEYDOWN_INSERT || m.control || m.platform || m.function || m.alt {
                    return;
                }
                if let Some(c) = ev.keystroke.key_char.clone().filter(|c| !c.is_empty() && c.chars().all(|ch| !ch.is_control())) {
                    this.input.update(cx, |input, cx| input.replace_text_in_range(None, &c, window, cx));
                    cx.stop_propagation();
                }
            }))
            .child(
            div().size_full().rounded(px(12.)).bg(rgb(CARD_COLOR)).p(px(16.)).child(self.input.clone()),
        )
    }
}

fn main() {
    let app = gpui_platform::application();
    // On macOS, "headless" is GPUI's name for the Accessory activation policy (no Dock icon), applied before the
    // run loop starts, as winit's ActivationPolicy::Accessory is for the Slint panel. Windows still draw.
    // (Not on Windows: there "headless" means no graphics at all, and opening a window fails.)
    #[cfg(target_os = "macos")]
    let app = app.with_windowing(WindowingRequest::Headless);
    app.run(|cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("backspace", Backspace, None),
            KeyBinding::new("delete", Delete, None),
            KeyBinding::new("left", Left, None),
            KeyBinding::new("right", Right, None),
            KeyBinding::new("enter", Newline, None),
            KeyBinding::new("escape", HidePanel, None),
        ]);
        let bounds = Bounds::centered(None, size(px(640.), px(220.)), cx);
        // Created hidden at startup and never destroyed: the hotkey orders this same window in and out.
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            |window, cx| {
                let input = cx.new(|cx| TextInput::new(window, cx));
                cx.new(|_| Root { input })
            },
        );
        cx.spawn(async move |cx: &mut AsyncApp| {
            let handle = opening.await.expect("open the panel window");
            #[cfg(target_os = "macos")]
            let ready_extra = {
                let win = handle
                    .update(cx, |root, window, cx| {
                        // The field keeps GPUI's focus from now on; the window's key status comes and goes.
                        let fh = root.input.read(cx).focus_handle.clone();
                        window.focus(&fh, cx);
                        let view = match HasWindowHandle::window_handle(window).expect("window handle").as_raw() {
                            RawWindowHandle::AppKit(h) => h.ns_view.as_ptr() as *const NSView,
                            _ => panic!("not an AppKit window"),
                        };
                        (unsafe { &*view }.window().expect("no NSWindow"), view as usize)
                    })
                    .expect("the panel's NSWindow");
                let (win, view) = win;
                // Outside the update: AppKit may call back into GPUI while the window is restyled.
                make_panel(&win);
                // A style-mask change makes AppKit drop the first responder (GPUI's own fullscreen code says so and
                // restores it). Without this the window, not GPUI's view, takes the keys: key-downs still reach GPUI
                // through `performKeyEquivalent:`, but no NSTextInputContext is active and typed text is lost.
                let _: Bool = unsafe { objc2::msg_send![&*win, makeFirstResponder: view as *mut AnyObject] };
                win.orderOut(None);
                WIN.with(|w| *w.borrow_mut() = Some(win));
                String::new()
            };
            // Windows: GPUI's `PopUp` is already a topmost tool window (WS_EX_TOOLWINDOW | WS_EX_TOPMOST, no
            // WS_EX_APPWINDOW) presenting through DirectComposition with premultiplied alpha. The shared restyle
            // only turns DWM's corner rounding off (GPUI already hides the DWM border of a pop-up) and leaves the
            // window style and keyboard focus alone. A window created hidden keeps Windows' default size until GPUI
            // places it on its first `activate`, which this panel never calls, so it is sized here.
            #[cfg(windows)]
            let ready_extra = {
                let (hwnd, renderer) = handle
                    .update(cx, |root, window, cx| {
                        // The field keeps GPUI's focus from now on; the window's activation comes and goes.
                        let fh = root.input.read(cx).focus_handle.clone();
                        window.focus(&fh, cx);
                        let hwnd = match HasWindowHandle::window_handle(window).expect("window handle").as_raw() {
                            RawWindowHandle::Win32(h) => h.hwnd.get() as windows_sys::Win32::Foundation::HWND,
                            _ => panic!("not a Win32 window"),
                        };
                        let dcomp = std::env::var_os("GPUI_DISABLE_DIRECT_COMPOSITION").is_none();
                        let api = if dcomp { "d3d11 (DirectComposition)" } else { "d3d11 (HWND swapchain)" };
                        let renderer = match window.gpu_specs() {
                            Some(g) => format!(
                                "{api}: {} ({}; driver {}){}",
                                g.device_name,
                                g.driver_name,
                                g.driver_info,
                                if g.is_software_emulated { " software" } else { "" }
                            ),
                            None => api.to_string(),
                        };
                        (hwnd, renderer)
                    })
                    .expect("the panel's HWND");
                // Outside the update: these Win32 calls send messages to GPUI's window procedure synchronously.
                win_panel::restyle(hwnd);
                let experiments = win_panel::frame_experiments(hwnd);
                win_panel::set_client_size(hwnd, 640, 220);
                format!(",\"renderer\":{}{}{experiments}", win_panel::json_str(&renderer), win_panel::ready_json(hwnd))
            };

            let mgr = GlobalHotKeyManager::new().expect("hotkey manager");
            // macOS: Ctrl+Opt+Cmd+F19, unused by Notrino (Cmd+Shift+Space) and by macOS.
            #[cfg(target_os = "macos")]
            let (mods, name) = (Modifiers::CONTROL | Modifiers::ALT | Modifiers::META, "Ctrl+Opt+Cmd+F19");
            // Windows: Ctrl+Alt+Shift+F19, unused by Windows and by Notrino.
            #[cfg(windows)]
            let (mods, name) = (Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT, "Ctrl+Alt+Shift+F19");
            let hk = HotKey::new(Some(mods), Code::F19);
            mgr.register(hk).unwrap_or_else(|e| panic!("register {name} (is another process holding it?): {e}"));
            std::mem::forget(mgr);
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
            // Hand check (`--show` or BENCH_SHOW_AT_LAUNCH=1): show once at launch, as the hotkey would, for typing
            // by hand.
            let show_at_launch = show_at_launch().then(|| tx.clone());
            GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
                if e.id == hk.id() && e.state == HotKeyState::Pressed {
                    log("hotkey", "");
                    let _ = tx.unbounded_send(());
                }
            }));
            log(
                "ready",
                &format!(",\"pid\":{},\"blink_cycle_ms\":{}{ready_extra}", std::process::id(), cursor_flash_cycle().as_millis()),
            );
            if let Some(tx) = show_at_launch {
                let _ = tx.unbounded_send(());
            }

            // The hotkey's hop to the main thread: the handler wakes this task, which GPUI's executor runs on the
            // main queue (the Slint panel hops through `slint::invoke_from_event_loop`).
            while rx.next().await.is_some() {
                if VISIBLE.get() {
                    hide_panel();
                } else {
                    show_panel(cx, handle);
                }
            }
        })
        .detach();
    });
}
