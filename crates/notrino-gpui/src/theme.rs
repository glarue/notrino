//! The palette as a GPUI global for our own drawing, and the same palette on gpui-component's `Theme`, so the
//! library's controls wear it and every window redraws at once. No letter spacing anywhere.
use gpui::{px, transparent_black, App, Global, Hsla, Subscription, Window, WindowAppearance};
use gpui_component::input::CursorBlink;
use gpui_component::{Theme, ThemeMode};
use notrino_app::platform;
use notrino_app::theme::color::Rgba;
use notrino_app::theme::palette::Mode;
use notrino_app::theme::readable::{self, Picked};
use notrino_app::theme::tokens::Tokens;
use notrino_app::theme::{opacity_of, resolve};
use notrino_core::Appearance;

use crate::fonts::Fonts;

pub const RADIUS_PX: f32 = 6.0;
pub const FONT_PX: f32 = 15.0;

/// The app's colors, for our own drawing. The same change also dresses gpui-component's `Theme`. `tokens` are opaque;
/// the card and its fades take `card_alpha` (`tokens.see_through(card_alpha)`).
pub struct ThemeGlobal {
    pub tokens: Tokens,
    pub mode: Mode,
    /// The card's alpha.
    pub card_alpha: f64,
}

impl Global for ThemeGlobal {}

/// What `install` was last given, so a system light/dark change can install again.
#[derive(Clone)]
struct Chosen(Appearance);

impl Global for Chosen {}

/// Whether carets blink now (`set_carets_blink`): no, until a window of ours is active.
struct CaretsBlink(bool);

impl Global for CaretsBlink {}

/// The carets' blink: half the system's cycle, steady when the system asks for no blink or while none of our windows
/// is active (`set_carets_blink`).
fn caret_blink(cx: &App) -> CursorBlink {
    let half = platform::caret_blink_cycle() / 2;
    let on = cx.try_global::<CaretsBlink>().is_some_and(|b| b.0);
    if half.is_zero() || !on {
        CursorBlink::steady()
    } else {
        CursorBlink::blinking(half)
    }
}

/// Carets blink only while one of our windows is active, as in the Slint app; each window with a field tells its
/// activation here (phase 1: the panel's). A window that isn't active draws no caret anyway, but gpui-component's
/// blink is a timer that runs while its field has the focus, whatever the window, and only a focus event stops it,
/// which GPUI hands out in a frame it draws: a hidden window draws none, so its field would blink unseen, waking the
/// app every half cycle. Steady, no caret keeps a timer.
pub fn set_carets_blink(cx: &mut App, on: bool) {
    if cx.try_global::<CaretsBlink>().is_some_and(|b| b.0 == on) {
        return;
    }
    cx.set_global(CaretsBlink(on));
    let blink = caret_blink(cx);
    Theme::update(cx, |t| t.cursor_blink = blink);
}

/// Our color as GPUI's.
pub fn color(c: Rgba) -> Hsla {
    gpui::Rgba { r: c.r as f32, g: c.g as f32, b: c.b as f32, a: c.a as f32 }.into()
}

/// How see-through the card is: `opacity`, but 1.0 on Windows (pick 13) and under Reduce transparency.
pub fn card_alpha(opacity: f64, windows: bool, reduce_transparency: bool) -> f64 {
    if windows || reduce_transparency {
        1.0
    } else {
        opacity
    }
}

/// Whether the system is dark, from GPUI (on both systems).
pub fn system_dark(cx: &App) -> bool {
    matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

/// Resolves `a` (with the system's mode) and sets both themes. Called at launch and at every change; every window
/// redraws at once.
pub fn install(cx: &mut App, a: &Appearance, system_dark: bool) {
    let (picked, mode): (Picked, Mode) = resolve(a, system_dark);
    let tokens = readable::effective(&picked).tokens;
    let alpha = card_alpha(opacity_of(a.opacity), cfg!(windows), platform::reduce_transparency());
    let (ui, mono) = cx.try_global::<Fonts>().map(|f| (f.ui.clone(), f.mono.clone())).unzip();
    let blink = caret_blink(cx);
    let lib_mode = if mode == Mode::Dark { ThemeMode::Dark } else { ThemeMode::Light };
    // A mode change loads the mode's colors, so the palette goes on in a second update.
    Theme::change(lib_mode, None, cx);
    Theme::update(cx, |t| {
        if let Some(ui) = ui {
            t.font_family = ui;
        }
        if let Some(mono) = mono {
            t.mono_font_family = mono;
        }
        t.font_size = px(FONT_PX);
        t.radius = px(RADIUS_PX);
        t.focus_ring = false;
        t.cursor_blink = blink;
        t.background = transparent_black();
        t.input = transparent_black();
        t.foreground = color(tokens.fg);
        t.caret = color(tokens.fg);
        t.muted_foreground = color(tokens.placeholder);
        t.selection = color(tokens.selection);
        t.border = color(tokens.hairline);
        t.accent = color(tokens.accent);
        t.primary = color(tokens.accent);
        t.link = color(tokens.blue);
        t.popover = color(tokens.tip_bg);
        t.red = color(tokens.error);
        // The line under a misspelled word: without the library's highlighter it takes this one.
        t.danger = color(tokens.error);
    });
    cx.set_global(Chosen(a.clone()));
    cx.set_global(ThemeGlobal { tokens, mode, card_alpha: alpha });
}

/// Installs the last appearance again with the system's current mode.
pub fn reinstall(cx: &mut App) {
    if let Some(Chosen(a)) = cx.try_global::<Chosen>().cloned() {
        install(cx, &a, system_dark(cx));
    }
}

/// Follows the system's light and dark through `window` (GPUI reports it per window): install again when it changes,
/// and once when the window opens. The panel window keeps the returned subscription for its life; dropping it stops
/// the following.
pub fn follow_system(window: &Window) -> Subscription {
    window.observe_window_appearance(|_, cx| reinstall(cx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn the_card_is_opaque_on_windows_and_under_reduce_transparency() {
        assert_eq!(card_alpha(0.8, false, false), 0.8);
        assert_eq!(card_alpha(0.8, true, false), 1.0);
        assert_eq!(card_alpha(0.8, false, true), 1.0);
    }

    #[gpui::test]
    fn the_library_theme_wears_our_tokens(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::fonts::install(cx);
            install(cx, &Appearance::default(), true);
            let k = cx.global::<ThemeGlobal>().tokens;
            let f = cx.global::<Fonts>();
            let (ui, mono) = (f.ui.clone(), f.mono.clone());
            let t = Theme::global(cx);
            assert_eq!(t.foreground, color(k.fg));
            assert_eq!(t.caret, color(k.fg));
            assert_eq!(t.selection, color(k.selection));
            assert_eq!(t.muted_foreground, color(k.placeholder));
            assert_eq!(t.border, color(k.hairline));
            assert_eq!(t.background, transparent_black());
            assert_eq!(t.input, transparent_black());
            assert_eq!(t.accent, color(k.accent));
            assert_eq!(t.primary, color(k.accent));
            assert_eq!(t.link, color(k.blue));
            assert_eq!(t.popover, color(k.tip_bg));
            assert_eq!(t.red, color(k.error));
            assert_eq!(t.color_tokens().destructive, color(k.error), "a misspelled word's line");
            assert_eq!(t.radius, px(6.));
            assert_eq!(t.font_size, px(15.));
            assert_eq!(t.font_family, ui);
            assert_eq!(t.mono_font_family, mono);
            assert!(!t.focus_ring);
        });
    }

    /// Steady until a window of ours is active, then half the system's cycle (steady when the system asks for no
    /// blink), steady again once none is; a theme installed meanwhile (a system light/dark flip while the panel is
    /// hidden) keeps it.
    #[gpui::test]
    fn carets_blink_only_while_a_window_is_active(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            install(cx, &Appearance::default(), true);
            let half = platform::caret_blink_cycle() / 2;
            let on = if half.is_zero() { CursorBlink::steady() } else { CursorBlink::blinking(half) };
            let blink = |cx: &App| Theme::global(cx).cursor_blink;
            assert_eq!(blink(cx), CursorBlink::steady(), "before any window is active");
            set_carets_blink(cx, true);
            assert_eq!(blink(cx), on);
            install(cx, &Appearance::default(), false);
            assert_eq!(blink(cx), on, "a theme change keeps it");
            set_carets_blink(cx, false);
            assert_eq!(blink(cx), CursorBlink::steady());
            install(cx, &Appearance::default(), true);
            assert_eq!(blink(cx), CursorBlink::steady(), "a theme change keeps it");
        });
    }

    #[gpui::test]
    fn a_theme_change_reaches_every_observer_at_once(cx: &mut gpui::TestAppContext) {
        let fired = Rc::new(Cell::new((0, 0)));
        cx.update(|cx| {
            gpui_component::init(cx);
            install(cx, &Appearance::default(), true);
            for which in 0..2 {
                let f = fired.clone();
                cx.observe_global::<ThemeGlobal>(move |_| {
                    let (a, b) = f.get();
                    f.set(if which == 0 { (a + 1, b) } else { (a, b + 1) });
                })
                .detach();
            }
            assert_eq!(cx.global::<ThemeGlobal>().mode, Mode::Dark);
            assert!(Theme::global(cx).mode.is_dark());
        });
        cx.run_until_parked();
        fired.set((0, 0));
        cx.update(|cx| {
            let a = Appearance { mode: notrino_core::ThemeMode::System, ..Appearance::default() };
            install(cx, &a, false);
            assert_eq!(cx.global::<ThemeGlobal>().mode, Mode::Light);
            let t = Theme::global(cx);
            assert!(!t.mode.is_dark());
            // Our colors survived `Theme::change`, not the library's light defaults.
            assert_eq!(t.foreground, color(cx.global::<ThemeGlobal>().tokens.fg));
            assert_eq!(t.background, transparent_black());
        });
        cx.run_until_parked();
        assert_eq!(fired.get(), (1, 1));
    }

    struct Blank;

    impl gpui::Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            gpui::div()
        }
    }

    /// GPUI's test platform has no public way to flip a window's appearance (`TestWindow` is out of reach), but it
    /// reports the appearance to a window's observers once the window is open, and then reads the system's current
    /// mode (light on the test platform). So: dark is installed, the window opens following the system, and the theme
    /// goes light with the library's colors; a window whose subscription was dropped changes nothing.
    #[gpui::test]
    fn the_theme_follows_the_systems_light_and_dark_while_the_subscription_lives(cx: &mut gpui::TestAppContext) {
        let a = Appearance { mode: notrino_core::ThemeMode::System, ..Appearance::default() };
        cx.update(|cx| {
            gpui_component::init(cx);
            install(cx, &a, true);
            assert_eq!(cx.global::<ThemeGlobal>().mode, Mode::Dark);
        });
        let kept = Rc::new(std::cell::RefCell::new(None));
        let k = kept.clone();
        let _window = cx.add_window(move |window, _| {
            *k.borrow_mut() = Some(follow_system(window));
            Blank
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.global::<ThemeGlobal>().mode, Mode::Light, "the system says light");
            let fg = color(cx.global::<ThemeGlobal>().tokens.fg);
            assert_eq!(Theme::global(cx).foreground, fg);
            assert!(!Theme::global(cx).mode.is_dark());
        });
        // A window that dropped its subscription: dark installed again stays dark.
        kept.borrow_mut().take();
        cx.update(|cx| install(cx, &a, true));
        let _dropped = cx.add_window(|window, _| {
            drop(follow_system(window));
            Blank
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.global::<ThemeGlobal>().mode, Mode::Dark);
            let fg = color(cx.global::<ThemeGlobal>().tokens.fg);
            assert_eq!(Theme::global(cx).foreground, fg);
        });
    }
}
