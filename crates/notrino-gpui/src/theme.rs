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
struct Chosen(Appearance);

impl Global for Chosen {}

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
    let half = platform::caret_blink_cycle() / 2;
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
        t.cursor_blink = if half.is_zero() { CursorBlink::steady() } else { CursorBlink::blinking(half) };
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
    });
    cx.set_global(Chosen(a.clone()));
    cx.set_global(ThemeGlobal { tokens, mode, card_alpha: alpha });
}

/// Installs the last appearance again with the system's current mode.
pub fn reinstall(cx: &mut App) {
    if let Some(Chosen(a)) = cx.try_global::<Chosen>().map(|c| Chosen(c.0.clone())) {
        install(cx, &a, system_dark(cx));
    }
}

/// Follows the system's light and dark for `window`: install again when it changes. Keep the subscription.
pub fn follow_system(window: &Window, cx: &mut App) -> Subscription {
    let _ = cx;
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
            install(cx, &Appearance::default(), true);
            let k = cx.global::<ThemeGlobal>().tokens;
            let t = Theme::global(cx);
            assert_eq!(t.foreground, color(k.fg));
            assert_eq!(t.caret, color(k.fg));
            assert_eq!(t.selection, color(k.selection));
            assert_eq!(t.muted_foreground, color(k.placeholder));
            assert_eq!(t.border, color(k.hairline));
            assert_eq!(t.background, transparent_black());
            assert_eq!(t.radius, px(6.));
            assert_eq!(t.font_size, px(15.));
            assert!(!t.focus_ring);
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
            assert!(!Theme::global(cx).mode.is_dark());
        });
        cx.run_until_parked();
        let (a, b) = fired.get();
        assert_eq!((a, b), (1, 1));
    }
}
