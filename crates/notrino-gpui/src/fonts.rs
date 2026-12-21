//! The UI font and the monospace, resolved once at startup. GPUI falls back silently when a family is missing, so a
//! candidate counts only when the text system resolves exactly that family.
use gpui::{font, App, Global, SharedString, TextSystem};

use crate::theme::FONT_PX;

/// The two families the app draws with.
pub struct Fonts {
    pub ui: SharedString,
    pub mono: SharedString,
}

impl Global for Fonts {}

/// The UI font's candidates, first choice first.
#[cfg(target_os = "macos")]
pub const UI: &[&str] = &[".SystemUIFont"];
#[cfg(target_os = "windows")]
pub const UI: &[&str] = &["Segoe UI"];
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const UI: &[&str] = &["DejaVu Sans"];

/// The monospace's candidates, first choice first. The last one is never gpui-component's platform default (Menlo,
/// Consolas, DejaVu Sans Mono): the library treats a theme font equal to its default as unchosen and swaps it for one it
/// finds installed (`theme/mono_font.rs`), so a last-resort pick that equalled it would not stay ours. On Linux the
/// tail is the library's own alternates.
#[cfg(target_os = "macos")]
pub const MONO: &[&str] = &["Menlo", "SF Mono", "Monaco"];
#[cfg(target_os = "windows")]
pub const MONO: &[&str] = &["Consolas", "Cascadia Mono", "Courier New"];
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const MONO: &[&str] = &["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono", "Ubuntu Mono"];

/// The first candidate `ok` takes, and whether that wasn't the first choice. With none taken: the last, `true`.
pub fn pick(candidates: &[&str], ok: impl Fn(&str) -> bool) -> (String, bool) {
    match candidates.iter().position(|c| ok(c)) {
        Some(i) => (candidates[i].to_string(), i > 0),
        None => (candidates.last().copied().unwrap_or_default().to_string(), true),
    }
}

/// Whether the text system resolves `family` itself, not through its fallback stack: the platform lists it (its
/// internal name for the system UI font, which starts with a dot, isn't listed, so that one counts when it loads).
fn resolves(ts: &TextSystem, family: &str) -> bool {
    let listed = family.starts_with('.') || ts.all_font_names().iter().any(|n| n == family);
    // `resolve_font` panics when not even the fallbacks load; that is "doesn't resolve" here too.
    listed && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ts.resolve_font(&font(family.to_string())))).is_ok()
}

/// A monospace gives `i` and `W` one advance (GPUI's silent fallback can be proportional).
fn is_monospace(ts: &TextSystem, family: &str) -> bool {
    let id = ts.resolve_font(&font(family.to_string()));
    let size = gpui::px(FONT_PX);
    match (ts.advance(id, size, 'i'), ts.advance(id, size, 'W')) {
        (Ok(i), Ok(w)) => i.width == w.width,
        _ => false,
    }
}

/// Resolves both once, at startup, and logs what it chose.
pub fn install(cx: &mut App) {
    let (ui, mono) = choose(cx.text_system());
    cx.set_global(Fonts { ui: ui.into(), mono: mono.into() });
}

/// What `install` picks from `ts`, logged.
fn choose(ts: &TextSystem) -> (String, String) {
    let (ui, ui_fell) = pick(UI, |n| resolves(ts, n));
    let (mono, mono_fell) = pick(MONO, |n| resolves(ts, n) && is_monospace(ts, n));
    log::info!("fonts: ui {ui}, mono {mono}");
    if ui_fell {
        log::warn!("font fell back: wanted {}, using {ui}", UI[0]);
    }
    if mono_fell {
        log::warn!("font fell back: wanted {}, using {mono}", MONO[0]);
    }
    (ui, mono)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_font_that_resolves_is_picked() {
        assert_eq!(pick(&["A", "B", "C"], |n| n == "B"), ("B".into(), true));
        assert_eq!(pick(&["A", "B"], |_| true), ("A".into(), false));
        assert_eq!(pick(&["A", "B"], |_| false), ("B".into(), true));
    }

    /// The test platform's text system is a stub, so the real one is built from the platform (the Mac's; Windows and
    /// Linux resolve through their CI runs).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_text_system_resolves_a_ui_font_and_a_monospace_with_equal_advances() {
        let ts = TextSystem::new(std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new()));
        let (ui, mono) = choose(&ts);
        eprintln!("fonts: ui {ui}, mono {mono}");
        assert!(UI.contains(&ui.as_str()) && MONO.contains(&mono.as_str()));
        assert_eq!(mono, MONO[0], "the first choice resolves on a Mac");
        assert!(is_monospace(&ts, &mono));
    }
}
