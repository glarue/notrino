//! The GPUI port of Nōtrino. It runs only in a sandbox until cut-over.

pub mod app;
pub mod dispatch;
pub mod fonts;
pub mod host;
pub mod keys;
pub mod panel;
pub mod settings;
pub mod theme;
pub mod ui_loop;
pub mod workers;

#[cfg(test)]
pub(crate) mod testrig;

/// Names an element: its accessible label, and the same text as its debug selector, where the test rig reads its
/// bounds (GPUI's accessibility tree has none). Every element the app names goes through here: `named`, or `named_at`
/// for one that shares its label with others. A gpui-component control, which takes its own `aria_label`, gets its
/// bounds from a parent with the same text as its debug selector. The selector costs nothing in the app: GPUI keeps it
/// only in debug builds with its `test-support` feature.
pub trait Named: gpui::StatefulInteractiveElement {
    fn named(self, label: impl Into<gpui::SharedString>) -> Self {
        let label = label.into();
        self.debug_selector(|| label.to_string()).aria_label(label)
    }

    /// For elements that repeat a label (chips, rows): `key` tells this one from the others, in the selector alone
    /// (`"{label}#{key}"`).
    fn named_at(self, label: impl Into<gpui::SharedString>, key: impl std::fmt::Display) -> Self {
        let label = label.into();
        self.debug_selector(|| format!("{label}#{key}")).aria_label(label)
    }
}

impl<E: gpui::StatefulInteractiveElement> Named for E {}

/// The Slint app's version (`build.rs` reads it): the updater compares versions, and this crate's own stays `0.0.0`
/// until it takes the app's name.
pub const VERSION: &str = env!("NOTRINO_VERSION");

/// Why this launch is refused, if it is: the port runs only in a sandbox until cut-over.
pub fn port_refusal(sandboxed: bool) -> Option<&'static str> {
    (!sandboxed).then_some(
        "this is the GPUI port, which runs only in a sandbox until cut-over (NOTRINO_SANDBOX and NOTRINO_TRASH_DIR aren't set)",
    )
}

/// What kind of build this is, for the sandbox guard: a bench build (the `bench` feature) runs only in a sandbox, a
/// release build never in one.
pub fn build() -> notrino_app::sandbox::Build {
    use notrino_app::sandbox::Build;
    if cfg!(feature = "bench") {
        Build::Bench
    } else if cfg!(debug_assertions) {
        Build::Debug
    } else {
        Build::Release
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_outside_a_sandbox_is_refused() {
        assert!(port_refusal(false).unwrap().contains("only in a sandbox"));
        assert_eq!(port_refusal(true), None);
    }

    /// The updater is told the app's version, which is the Slint app's until this crate takes its name.
    #[test]
    fn the_version_is_the_slint_apps() {
        let toml = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../notrino/Cargo.toml")).unwrap();
        assert!(toml.lines().any(|l| l == format!("version = \"{VERSION}\"")), "{VERSION}");
        assert_ne!(VERSION, "0.0.0");
    }

    /// `cargo test -p notrino-gpui` builds the shared crate with `test-support` on, so `main` refuses to run that binary.
    #[test]
    fn a_cargo_test_build_has_test_support_on() {
        const { assert!(notrino_app::TEST_SUPPORT) };
    }

    /// Nothing may be read between the sandbox guard and the port guard, and the log starts after both.
    #[test]
    fn main_asks_the_port_guard_right_after_the_sandbox_guard() {
        let main = include_str!("main.rs");
        let at = |s: &str| main.find(s).unwrap_or_else(|| panic!("main.rs has no {s}"));
        let (guard, port, log) = (at("sandbox::enforce(notrino_gpui::build())"), at("port_refusal("), at("logfile::init("));
        assert!(guard < port && port < log);
        assert!(!main[guard..port].contains("config::") && !main[guard..port].contains("instance::"));
    }

    #[test]
    fn the_build_kind_follows_the_bench_feature() {
        let want = if cfg!(feature = "bench") { notrino_app::sandbox::Build::Bench } else { notrino_app::sandbox::Build::Debug };
        assert_eq!(build(), want);
    }
}
