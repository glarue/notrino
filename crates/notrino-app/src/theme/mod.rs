pub mod color;
pub mod gates;
pub mod palette;
pub mod readable;
pub mod tags;
pub mod tokens;

use color::Rgba;
use notrino_core::{Appearance, RoleOverrides, ThemeMode};
use palette::{by_id, derive_light, Mode, Role, DEFAULT_ID};
use readable::Picked;

/// The Text override that asks for a readable color chosen from the background.
pub const AUTO: &str = "auto";

/// A stored opacity percent as a fraction, held to the setting's 50..=100 (a hand-edited file may hold any u8).
pub fn opacity_of(percent: u8) -> f64 {
    f64::from(percent.clamp(50, 100)) / 100.0
}

/// An override that says `auto` (trimmed, ASCII case-insensitive); valid for Text only.
fn is_auto(o: &RoleOverrides, role: Role) -> bool {
    role == Role::Text && override_of(o, role).is_some_and(|r| r.trim().eq_ignore_ascii_case(AUTO))
}

const ROLES: [(Role, &str); 5] = [
    (Role::Bg, "bg"),
    (Role::Text, "text"),
    (Role::Accent, "accent"),
    (Role::Highlight, "highlight"),
    (Role::Tag, "tag"),
];

fn override_of(o: &RoleOverrides, role: Role) -> Option<&String> {
    match role {
        Role::Bg => o.bg.as_ref(),
        Role::Text => o.text.as_ref(),
        Role::Accent => o.accent.as_ref(),
        Role::Highlight => o.highlight.as_ref(),
        Role::Tag => o.tag.as_ref(),
    }
}

/// A valid override: opaque `#rrggbb` (or `#rgb`) with the `#`. None if absent; one stderr line if present but invalid
/// (no `#`, an alpha byte, or another length).
fn valid(o: &RoleOverrides, role: Role, palette: &str, slot: &str, name: &str, warn: bool) -> Option<Rgba> {
    let raw = override_of(o, role)?;
    let c = raw.strip_prefix('#').filter(|h| matches!(h.len(), 3 | 6)).and_then(Rgba::hex);
    if c.is_none() && warn {
        log::warn!("[appearance.overrides.{palette}.{slot}] {name} = {raw:?} is not a #rrggbb color; ignored");
    }
    c
}

/// Resolve the user's appearance settings to the picked roles (and whether Text is auto) and a mode, applying the active
/// palette's overrides. Never fails: unknown palettes and bad hex fall back with one stderr line.
pub fn resolve(a: &Appearance, system_dark: bool) -> (Picked, Mode) {
    resolve_with(a, system_dark, true)
}

/// `resolve`, printing nothing when `warn` is false (for callers that resolve often, like the settings window).
pub fn resolve_with(a: &Appearance, system_dark: bool, warn: bool) -> (Picked, Mode) {
    let mode = match a.mode {
        ThemeMode::System if system_dark => Mode::Dark,
        ThemeMode::System | ThemeMode::Light => Mode::Light,
        ThemeMode::Dark => Mode::Dark,
    };
    let pal = by_id(&a.palette).unwrap_or_else(|| {
        if warn {
            log::warn!("unknown palette {:?}; using {DEFAULT_ID}", a.palette);
        }
        by_id(DEFAULT_ID).expect("default palette exists")
    });
    let mut roles = match mode {
        Mode::Dark => pal.dark,
        Mode::Light => pal.light,
    };
    let o = a.active();
    let p = a.palette.as_str();
    let mut auto_text = false;
    for (role, name) in ROLES {
        match mode {
            Mode::Dark => {
                if is_auto(&o.dark, role) {
                    auto_text = true;
                } else if let Some(c) = valid(&o.dark, role, p, "dark", name, warn) {
                    roles.set(role, c);
                }
            }
            Mode::Light => {
                if is_auto(&o.light, role) {
                    auto_text = true;
                } else if let Some(c) = valid(&o.light, role, p, "light", name, warn) {
                    roles.set(role, c);
                } else if is_auto(&o.dark, role) {
                    auto_text = true;
                } else if let Some(d) = valid(&o.dark, role, p, "dark", name, warn) {
                    roles.set(role, derive_light(role, d));
                }
            }
        }
    }
    (Picked { roles, auto_text }, mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notrino_core::{Appearance, ThemeMode};
    use palette::{by_id, derive_light, Mode, Role};
    use color::Rgba;

    fn a(p: &str, m: ThemeMode) -> Appearance {
        Appearance { palette: p.into(), mode: m, ..Default::default() }
    }
    #[test]
    fn quiet_resolve_matches_resolve() {
        let mut x = a("neon", ThemeMode::Light);
        x.active_mut().dark.accent = Some("blue".into());
        x.active_mut().light.tag = Some("#123456".into());
        assert_eq!(resolve_with(&x, true, false), resolve(&x, true));
    }
    #[test]
    fn text_auto_resolves_and_carries_to_light() {
        let mut x = a("graphite", ThemeMode::Dark);
        x.active_mut().dark.text = Some(" Auto".into());
        assert!(resolve(&x, true).0.auto_text);
        x.mode = ThemeMode::Light;
        assert!(resolve(&x, false).0.auto_text, "a dark auto with no light text: light is auto too");
        x.active_mut().light.text = Some("#123456".into());
        let p = resolve(&x, false).0;
        assert!(!p.auto_text && p.roles.text == Rgba::hex("#123456").unwrap());
        x.active_mut().dark.accent = Some("auto".into());
        assert_eq!(resolve(&x, false).0.roles.accent, by_id("graphite").unwrap().light.accent, "auto is Text's only");
    }

    #[test]
    fn auto_on_another_role_does_not_set_auto_text() {
        let mut x = a("graphite", ThemeMode::Dark);
        x.active_mut().dark.accent = Some("auto".into());
        assert!(!resolve(&x, true).0.auto_text, "dark");
        x.mode = ThemeMode::Light;
        assert!(!resolve(&x, false).0.auto_text, "light");
    }
    #[test]
    fn system_mode_follows_flag() {
        assert_eq!(resolve(&a("clay", ThemeMode::System), true).1, Mode::Dark);
        assert_eq!(resolve(&a("clay", ThemeMode::System), false).1, Mode::Light);
        assert_eq!(resolve(&a("clay", ThemeMode::Dark), false).1, Mode::Dark);
    }
    #[test]
    fn unknown_palette_falls_back_to_graphite() {
        assert_eq!(resolve(&a("neon", ThemeMode::Dark), true).0.roles, by_id("graphite").unwrap().dark);
    }
    #[test]
    fn bad_hex_override_is_ignored() {
        let mut x = a("graphite", ThemeMode::Dark);
        x.active_mut().dark.accent = Some("blue".into());
        assert_eq!(resolve(&x, true).0.roles.accent, by_id("graphite").unwrap().dark.accent);
    }
    #[test]
    fn overrides_must_be_opaque_hash_hex() {
        for bad in ["#1a1b1b80", "fed", "1a1b1b", "#1a1b", "#"] {
            let mut x = a("graphite", ThemeMode::Dark);
            x.active_mut().dark.accent = Some(bad.into());
            assert_eq!(resolve(&x, true).0.roles.accent, by_id("graphite").unwrap().dark.accent, "{bad}");
        }
        for (good, want) in [("#fed", "#ffeedd"), ("#1A1B1C", "#1a1b1c")] {
            let mut x = a("graphite", ThemeMode::Dark);
            x.active_mut().dark.accent = Some(good.into());
            assert_eq!(resolve(&x, true).0.roles.accent, Rgba::hex(want).unwrap(), "{good}");
        }
    }
    #[test]
    fn light_derives_from_a_dark_override_unless_pinned() {
        let mut x = a("graphite", ThemeMode::Light);
        x.active_mut().dark.accent = Some("#c58799".into());
        let want = derive_light(Role::Accent, Rgba::hex("#c58799").unwrap());
        assert_eq!(resolve(&x, false).0.roles.accent, want);
        x.active_mut().light.accent = Some("#123456".into());
        assert_eq!(resolve(&x, false).0.roles.accent, Rgba::hex("#123456").unwrap());
    }
    #[test]
    fn each_palette_keeps_its_own_overrides() {
        let mut x = a("graphite", ThemeMode::Dark);
        x.active_mut().dark.accent = Some("#112233".into());
        x.palette = "clay".into();
        assert_eq!(resolve(&x, true).0.roles.accent, by_id("clay").unwrap().dark.accent);
        x.palette = "graphite".into();
        assert_eq!(resolve(&x, true).0.roles.accent, Rgba::hex("#112233").unwrap());
    }
}
