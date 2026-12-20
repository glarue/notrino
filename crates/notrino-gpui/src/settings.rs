//! The settings as a GPUI global: every window that observes it redraws when they change.
use gpui::{App, Global};
use notrino_core::Settings;

/// The app's settings. `observe_global::<SettingsGlobal>` fires in each observing window when `set` replaces them.
pub struct SettingsGlobal(pub Settings);

impl Global for SettingsGlobal {}

/// Holds `s` for the app's life (until `set`).
pub fn install(cx: &mut App, s: Settings) {
    cx.set_global(SettingsGlobal(s));
}

/// Replaces the settings; observers fire.
pub fn set(cx: &mut App, s: Settings) {
    cx.set_global(SettingsGlobal(s));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[gpui::test]
    fn a_settings_change_reaches_its_observers(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| install(cx, Settings::default()));
        let seen = Rc::new(Cell::new(Vec::<bool>::new()));
        let s = seen.clone();
        cx.update(|cx| {
            cx.observe_global::<SettingsGlobal>(move |cx| {
                let mut v = s.take();
                v.push(cx.global::<SettingsGlobal>().0.spell_check);
                s.set(v);
            })
            .detach();
        });
        assert!(cx.update(|cx| cx.global::<SettingsGlobal>().0.spell_check), "on by default");
        cx.update(|cx| set(cx, Settings { spell_check: false, ..Settings::default() }));
        assert_eq!(seen.take(), vec![false]);
    }
}
