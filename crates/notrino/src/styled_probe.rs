//! Probes of Slint's built-in `StyledText`, which Browse draws note lines with. `LinkProbe` checks the vendored
//! `i-slint-core` patch (`vendor/i-slint-core/NOTRINO-PATCH.md`): a click that isn't on a link, and any button but the
//! left, reaches what is under the text, and a double click on a link opens it once. `WrapProbe` checks that a styled
//! line wraps to the height a plain one of the same text has, which Browse's block heights rely on. `ElideProbe` and
//! `PressProbe` check the patch's other two changes: a `StyledText` with `max-lines: 1` elides as a one-line `Text`
//! does, and a left press over a `Text` or `StyledText` records where in its plain text it landed
//! (`i_slint_core::styled_text::take_press_offset`).
use i_slint_backend_testing::mock_elapsed_time;
use i_slint_core::styled_text::take_press_offset;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, StyledText};
use std::time::Duration;

slint::slint! {
    export component LinkProbe inherits Window {
        in property <styled-text> text;
        out property <int> under;
        out property <int> under-double;
        out property <int> under-right;
        out property <int> links;
        out property <string> link;
        width: 400px;
        height: 40px;
        TouchArea {
            clicked => { root.under += 1; }
            double-clicked => { root.under-double += 1; }
            pointer-event(e) => {
                if e.kind == PointerEventKind.down && e.button == PointerEventButton.right { root.under-right += 1; }
            }
        }
        StyledText {
            width: 400px;
            height: 40px;
            text: root.text;
            default-font-size: 14px;
            link-clicked(l) => { root.links += 1; root.link = l; }
        }
    }
    export component WrapProbe inherits Window {
        in property <string> plain;
        in property <styled-text> styled;
        in property <length> w: 200px;
        out property <length> plain-h: t.preferred-height;
        out property <length> styled-h: s.preferred-height;
        t := Text { width: root.w; wrap: word-wrap; font-size: 14px; text: root.plain; }
        // No `min-width: 0px` as Browse's line has: Slint refuses it beside a set `width`, which fixes the width anyway.
        s := StyledText { width: root.w; default-font-size: 14px; text: root.styled; }
    }
    export component CodeProbe inherits Window {
        in property <styled-text> styled;
        in property <length> w: 1200px;
        out property <length> styled-w: s.preferred-width;
        out property <length> menlo-w: m.preferred-width;
        out property <length> styled-h: s.preferred-height;
        out property <length> plain-h: t.preferred-height;
        width: 1200px;
        s := StyledText { width: root.w; default-font-size: 15px; text: root.styled; }
        // 4 x 36 characters: Courier and Menlo differ by under 1px in 36, but by about 4px in 144.
        m := Text { font-family: "Menlo"; font-size: 13px; wrap: no-wrap; text: "abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789"; }
        t := Text { width: root.w; wrap: word-wrap; font-size: 15px; text: "one two three four five six"; }
    }
    export component ElideProbe inherits Window {
        in property <styled-text> text;
        in property <string> plain;
        out property <length> one-line-h: one.preferred-height;
        out property <length> one-line-min-w: one.min-width;
        out property <length> wrapped-h: wrapped.preferred-height;
        out property <length> elided-min-w: elided.min-width;
        width: 100px;
        one := StyledText { width: 100px; max-lines: 1; default-font-size: 14px; text: root.text; }
        wrapped := StyledText { width: 100px; default-font-size: 14px; text: root.text; }
        elided := Text { width: 100px; wrap: no-wrap; overflow: elide; font-size: 14px; text: root.plain; }
    }
    export component PressProbe inherits Window {
        in property <styled-text> styled;
        in property <string> plain;
        out property <int> under;
        width: 400px;
        height: 80px;
        TouchArea {
            pointer-event(e) => {
                if e.kind == PointerEventKind.down && e.button == PointerEventButton.left { root.under += 1; }
            }
        }
        StyledText { y: 0px; width: 400px; height: 40px; default-font-size: 14px; text: root.styled; }
        // A `Text` of only these properties is Slint's `SimpleText`; one that wraps is its `ComplexText`.
        Text { y: 40px; width: 400px; height: 20px; font-size: 14px; text: root.plain; }
        Text { y: 60px; width: 400px; height: 20px; font-size: 14px; wrap: word-wrap; text: root.plain; }
    }
}

/// A click as a real mouse sends it (as `app::key_tests::press`): two moves (the first one into a new item only sets up
/// hover), a press, a release.
fn click(w: &slint::Window, x: f32, y: f32, button: PointerEventButton) {
    let position = slint::LogicalPosition::new(x, y);
    w.dispatch_event(WindowEvent::PointerMoved { position });
    w.dispatch_event(WindowEvent::PointerMoved { position });
    w.dispatch_event(WindowEvent::PointerPressed { position, button });
    w.dispatch_event(WindowEvent::PointerReleased { position, button });
}

/// A second passes, so the next click isn't a double click's second.
fn pause() {
    mock_elapsed_time(Duration::from_millis(1000));
}

#[test]
fn a_click_beside_a_link_reaches_what_is_under_it() {
    crate::app::key_tests::backend();
    let p = LinkProbe::new().unwrap();
    p.show().unwrap();
    let text = "[link](https://example.com) plain words plain words plain words plain words";
    p.set_text(StyledText::from_markdown(text).unwrap());
    let w = p.window();
    let (link, plain) = ((6.0, 8.0), (150.0, 8.0));
    let (left, right) = (PointerEventButton::Left, PointerEventButton::Right);

    click(w, plain.0, plain.1, left);
    assert_eq!(p.get_under(), 1, "a click on plain text reaches the TouchArea under it");
    assert_eq!(p.get_links(), 0);
    pause();
    click(w, plain.0, plain.1, left);
    click(w, plain.0, plain.1, left);
    assert_eq!(p.get_under_double(), 1, "a double click on plain text reaches the TouchArea under it");
    pause();
    click(w, plain.0, plain.1, right);
    assert_eq!(p.get_under_right(), 1, "a right click on plain text reaches the TouchArea under it");
    pause();

    let under = p.get_under();
    click(w, link.0, link.1, left);
    assert_eq!(p.get_links(), 1, "a click on the link opens it");
    assert_eq!(p.get_link(), "https://example.com");
    assert_eq!(p.get_under(), under, "the link took the click");
    pause();
    click(w, link.0, link.1, left);
    click(w, link.0, link.1, left);
    assert_eq!(p.get_links(), 2, "a double click on the link opens it once");
    assert_eq!(p.get_under_double(), 1, "the link took the double click");
    pause();
    click(w, link.0, link.1, right);
    assert_eq!(p.get_under_right(), 2, "a right click on the link reaches the TouchArea under it");
    assert_eq!(p.get_links(), 2, "a right click doesn't open the link");
}

#[test]
fn a_styled_line_wraps_to_the_height_of_its_plain_text() {
    crate::app::key_tests::backend();
    let p = WrapProbe::new().unwrap();
    p.show().unwrap();
    let t = "word ".repeat(40);
    let t = t.trim();
    p.set_plain(t.into());
    p.set_styled(StyledText::from_markdown(t).unwrap());
    let (plain_h, styled_h) = (p.get_plain_h(), p.get_styled_h());
    assert_eq!(styled_h, plain_h, "a styled line wraps as its plain text does");
    p.set_w(2000.0);
    assert!(p.get_plain_h() < plain_h, "the plain text wrapped at 200px ({plain_h} vs {} at 2000px)", p.get_plain_h());
    p.set_w(200.0);
    p.set_styled(StyledText::from_markdown(&format!("**{t}**")).unwrap());
    let (plain_h, styled_h) = (p.get_plain_h(), p.get_styled_h());
    assert!(styled_h >= plain_h, "a bold line is at least as tall as its plain text ({styled_h} vs {plain_h})");
}

// macOS only: inline code is set in Menlo, a font only macOS has.
#[cfg(target_os = "macos")]
#[test]
fn inline_code_is_menlo_at_thirteen_fifteenths() {
    crate::app::key_tests::backend();
    let p = CodeProbe::new().unwrap();
    p.show().unwrap();
    p.set_styled(StyledText::from_markdown(&format!("`{}`", "abcdefghijklmnopqrstuvwxyz0123456789".repeat(4))).unwrap());
    let (styled, menlo) = (p.get_styled_w(), p.get_menlo_w());
    assert!((styled - menlo).abs() <= 1.0, "inline code is Menlo at 13px in a 15px text ({styled} vs {menlo})");
}

// macOS only: inline code is set in Menlo, a font only macOS has; another font changes the wrap and line height.
#[cfg(target_os = "macos")]
#[test]
fn inline_code_keeps_the_line_height() {
    crate::app::key_tests::backend();
    let p = CodeProbe::new().unwrap();
    p.show().unwrap();
    p.set_styled(StyledText::from_markdown("one `two` three `four five` six").unwrap());
    let one_line = p.get_plain_h();
    for w in [200.0, 120.0, 90.0] {
        p.set_w(w);
        assert!(w == 200.0 || p.get_plain_h() > one_line, "the plain text wraps at {w}px");
        assert_eq!(p.get_styled_h(), p.get_plain_h(), "inline code leaves the height as plain text's at {w}px");
    }
}

#[test]
fn a_one_line_styled_text_elides_instead_of_wrapping() {
    crate::app::key_tests::backend();
    let p = ElideProbe::new().unwrap();
    p.show().unwrap();
    p.set_text(StyledText::from_markdown("word").unwrap());
    let word_h = p.get_one_line_h();
    p.set_text(StyledText::from_markdown("**a long** styled line that cannot fit in a hundred pixels").unwrap());
    p.set_plain("a long styled line that cannot fit in a hundred pixels".into());
    assert!(p.get_wrapped_h() > word_h, "the line wraps at 100px ({} vs {word_h})", p.get_wrapped_h());
    assert_eq!(p.get_one_line_h(), word_h, "with `max-lines: 1` it stays one line tall");
    // Only an eliding text shrinks to its ellipsis; a wrapping one keeps its longest word.
    assert_eq!(p.get_one_line_min_w(), p.get_elided_min_w(), "it shrinks to an ellipsis, as an eliding `Text` does");
}

/// Presses at the start, the middle and past the end of the line at `y`, which shows `text`; each records where in
/// `text` it landed, and takes it back.
fn assert_press_offsets(p: &PressProbe, y: f32, text: &str) {
    let w = p.window();
    let left = PointerEventButton::Left;
    let under = p.get_under();
    let _ = take_press_offset(); // a press an earlier probe left on this thread can't pass for these
    click(w, 1.0, y, left);
    let at = take_press_offset().expect("a press at the start records its offset");
    assert_eq!((at.text.as_str(), at.offset), (text, 0), "a press at the start");
    assert_eq!(p.get_under(), under + 1, "the press still reaches the TouchArea under the text");
    pause();
    click(w, 399.0, y, left);
    let at = take_press_offset().expect("a press past the end records its offset");
    assert_eq!((at.text.as_str(), at.offset), (text, text.len()), "a press past the end");
    pause();
    click(w, 35.0, y, left);
    let at = take_press_offset().expect("a press mid-text records its offset");
    assert!(0 < at.offset && at.offset < text.len(), "a press mid-text lands inside {text:?}: {}", at.offset);
    assert!(take_press_offset().is_none(), "take clears it");
    pause();
    click(w, 35.0, y, PointerEventButton::Right);
    assert!(take_press_offset().is_none(), "only a left press records");
    pause();
}

#[test]
fn a_press_on_styled_text_records_its_byte_offset() {
    crate::app::key_tests::backend();
    let p = PressProbe::new().unwrap();
    p.show().unwrap();
    p.set_styled(StyledText::from_markdown("**bold** words").unwrap());
    assert_press_offsets(&p, 8.0, "bold words");
    // A line break starts a second paragraph: its offsets count from its start in the raw text.
    p.set_styled(StyledText::from_markdown("**bold** words\nmore *text*").unwrap());
    click(p.window(), 1.0, 28.0, PointerEventButton::Left);
    let at = take_press_offset().expect("a press on the second line records its offset");
    assert_eq!((at.text.as_str(), at.offset), ("bold words\nmore text", "bold words\n".len()));
}

#[test]
fn a_press_on_text_records_its_byte_offset() {
    crate::app::key_tests::backend();
    let p = PressProbe::new().unwrap();
    p.show().unwrap();
    p.set_plain("plain words".into());
    assert_press_offsets(&p, 48.0, "plain words");
    assert_press_offsets(&p, 68.0, "plain words");
}

#[test]
fn a_press_on_a_link_records_it_and_still_opens_it() {
    crate::app::key_tests::backend();
    let p = LinkProbe::new().unwrap();
    p.show().unwrap();
    p.set_text(StyledText::from_markdown("[link](https://example.com) plain words").unwrap());
    let _ = take_press_offset(); // a press an earlier probe left on this thread can't pass for this one
    click(p.window(), 6.0, 8.0, PointerEventButton::Left);
    assert_eq!(p.get_links(), 1, "a click on the link opens it once");
    assert_eq!(p.get_under(), 0, "the link took the click");
    let at = take_press_offset().expect("a press on a link records its offset");
    assert_eq!(at.text.as_str(), "link plain words");
    assert!(at.offset < "link".len(), "the press landed in the link: {}", at.offset);
}
