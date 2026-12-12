//! Global shortcuts as chords: parsing an accelerator, its one canonical form, how it reads on screen, and the chords
//! the recorder refuses. `ctl` keeps the two shortcuts registered with the OS.

pub mod ctl;

use std::str::FromStr;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// The modifiers of a chord. `cmd` is ⌘ on macOS and the Windows key elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
}

/// A global shortcut: modifiers plus one key, `key` being a keyboard-types `Code` name (`KeyK`, `Digit1`, `Space`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: Mods,
    pub key: String,
}

impl Chord {
    /// Anything global-hotkey parses (`shift+cmd+j`, `CmdOrCtrl+Shift+Space`); `None` otherwise.
    pub fn parse(accel: &str) -> Option<Chord> {
        HotKey::from_str(accel).ok().map(|hk| Chord::from_hotkey(&hk))
    }

    pub fn from_hotkey(hk: &HotKey) -> Chord {
        let m = hk.mods;
        let mods = Mods { ctrl: m.contains(Modifiers::CONTROL), alt: m.contains(Modifiers::ALT), shift: m.contains(Modifiers::SHIFT), cmd: m.contains(Modifiers::META) };
        Chord { mods, key: hk.key.to_string() }
    }

    pub fn hotkey(&self) -> HotKey {
        let mut m = Modifiers::empty();
        for (on, bit) in [(self.mods.ctrl, Modifiers::CONTROL), (self.mods.alt, Modifiers::ALT), (self.mods.shift, Modifiers::SHIFT), (self.mods.cmd, Modifiers::META)] {
            m.set(bit, on);
        }
        HotKey::new(Some(m), Code::from_str(&self.key).unwrap_or(Code::Unidentified))
    }

    /// The one stored form: the modifier tokens in the platform's fixed order, then the key's `Code` name.
    pub fn canonical(&self) -> String {
        let mut s = String::new();
        for (on, t) in canonical_mods(self.mods) {
            if on {
                s.push_str(t);
                s.push('+');
            }
        }
        s + &self.key
    }

    /// How the chord reads on screen: `⌃⌥⇧⌘K` on macOS, `Ctrl+Alt+Shift+Win+K` elsewhere.
    pub fn display(&self) -> String {
        let mut s = String::new();
        for (on, t) in display_mods(self.mods) {
            if on {
                s.push_str(t);
            }
        }
        s + label(&self.key)
    }
}

#[cfg(target_os = "macos")]
fn canonical_mods(m: Mods) -> [(bool, &'static str); 4] {
    [(m.cmd, "CmdOrCtrl"), (m.ctrl, "Ctrl"), (m.alt, "Alt"), (m.shift, "Shift")]
}

#[cfg(not(target_os = "macos"))]
fn canonical_mods(m: Mods) -> [(bool, &'static str); 4] {
    [(m.ctrl, "CmdOrCtrl"), (m.alt, "Alt"), (m.shift, "Shift"), (m.cmd, "Super")]
}

/// Apple's order, without separators.
#[cfg(target_os = "macos")]
fn display_mods(m: Mods) -> [(bool, &'static str); 4] {
    [(m.ctrl, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.cmd, "⌘")]
}

#[cfg(not(target_os = "macos"))]
fn display_mods(m: Mods) -> [(bool, &'static str); 4] {
    [(m.ctrl, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+"), (m.cmd, "Win+")]
}

/// A key's label: its letter, digit or punctuation character, a glyph (macOS) or short name, else its `Code` name.
fn label(key: &str) -> &str {
    if let Some(c) = key.strip_prefix("Key").or_else(|| key.strip_prefix("Digit")).filter(|r| r.len() == 1) {
        return c;
    }
    match key {
        "Backquote" => "`",
        "Minus" => "-",
        "Equal" => "=",
        "BracketLeft" => "[",
        "BracketRight" => "]",
        "Backslash" => "\\",
        "Semicolon" => ";",
        "Quote" => "'",
        "Comma" => ",",
        "Period" => ".",
        "Slash" => "/",
        #[cfg(target_os = "macos")]
        "Enter" => "↩",
        #[cfg(target_os = "macos")]
        "Tab" => "⇥",
        #[cfg(target_os = "macos")]
        "Backspace" => "⌫",
        #[cfg(target_os = "macos")]
        "Delete" => "⌦",
        #[cfg(target_os = "macos")]
        "Escape" => "⎋",
        #[cfg(target_os = "macos")]
        "ArrowLeft" => "←",
        #[cfg(target_os = "macos")]
        "ArrowRight" => "→",
        #[cfg(target_os = "macos")]
        "ArrowUp" => "↑",
        #[cfg(target_os = "macos")]
        "ArrowDown" => "↓",
        #[cfg(target_os = "macos")]
        "Home" => "↖",
        #[cfg(target_os = "macos")]
        "End" => "↘",
        #[cfg(target_os = "macos")]
        "PageUp" => "⇞",
        #[cfg(target_os = "macos")]
        "PageDown" => "⇟",
        #[cfg(not(target_os = "macos"))]
        "Escape" => "Esc",
        #[cfg(not(target_os = "macos"))]
        "ArrowLeft" => "Left",
        #[cfg(not(target_os = "macos"))]
        "ArrowRight" => "Right",
        #[cfg(not(target_os = "macos"))]
        "ArrowUp" => "Up",
        #[cfg(not(target_os = "macos"))]
        "ArrowDown" => "Down",
        k => k,
    }
}

/// A stored accelerator as it reads on screen: `None` when empty, as written when it does not parse.
pub fn display(accel: &str) -> String {
    if accel.is_empty() {
        return "None".into();
    }
    Chord::parse(accel).map_or_else(|| accel.into(), |c| c.display())
}

#[cfg(target_os = "macos")]
const NEED_MOD: &str = "Add ⌘, ⌃ or ⌥ to the shortcut";
#[cfg(not(target_os = "macos"))]
const NEED_MOD: &str = "Add Ctrl, Alt or Win to the shortcut";

/// Chords the system keeps for itself (canonical form, what for).
#[cfg(target_os = "macos")]
const RESERVED: &[(&str, &str)] = &[
    ("CmdOrCtrl+Space", "Spotlight"),
    ("CmdOrCtrl+Alt+Space", "Finder search"),
    ("Ctrl+Space", "input sources"),
    ("CmdOrCtrl+Ctrl+Space", "the Character Viewer"),
    ("CmdOrCtrl+Tab", "the app switcher"),
    ("CmdOrCtrl+Shift+Tab", "the app switcher"),
    ("CmdOrCtrl+Backquote", "window switching"),
    ("CmdOrCtrl+KeyQ", "Quit"),
    ("CmdOrCtrl+KeyW", "Close"),
    ("CmdOrCtrl+KeyH", "Hide"),
    ("CmdOrCtrl+KeyM", "Minimize"),
    ("CmdOrCtrl+Alt+Escape", "Force Quit"),
    ("CmdOrCtrl+Ctrl+KeyQ", "Lock Screen"),
    ("CmdOrCtrl+Shift+Digit3", "screenshots"),
    ("CmdOrCtrl+Shift+Digit4", "screenshots"),
    ("CmdOrCtrl+Shift+Digit5", "screenshots"),
];

#[cfg(not(target_os = "macos"))]
const RESERVED: &[(&str, &str)] = &[
    ("Alt+Tab", "the app switcher"),
    ("Alt+F4", "Close"),
    ("CmdOrCtrl+Escape", "the Start menu"),
    ("CmdOrCtrl+Alt+Delete", "the security screen"),
    ("Super+KeyL", "Lock"),
    ("Super+KeyD", "the desktop"),
    ("Super+Tab", "Task View"),
    ("Super+Space", "input sources"),
];

/// Whether the recorder may keep `c`: it needs a modifier other than Shift, and must not be one the system keeps.
pub fn check(c: &Chord) -> Result<(), String> {
    if !(c.mods.ctrl || c.mods.alt || c.mods.cmd) {
        return Err(NEED_MOD.into());
    }
    let canon = c.canonical();
    match RESERVED.iter().find(|(k, _)| *k == canon) {
        Some((_, what)) => Err(format!("{} is reserved for {what}", c.display())),
        None => Ok(()),
    }
}

/// The keys a shortcut can end in, as `Code` names.
pub const TOKENS: [&str; 81] = [
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM",
    "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
    "Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10",
    "F11", "F12", "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20",
    "Space", "Enter", "Tab", "Backspace", "Delete", "Escape",
    "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End", "PageUp", "PageDown",
    "Backquote", "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash", "Semicolon", "Quote", "Comma", "Period", "Slash",
];

/// The recordable key a winit key code names (winit's variants carry the `Code` names), else `None`.
pub fn token(k: slint::winit_030::winit::keyboard::KeyCode) -> Option<&'static str> {
    let name = format!("{k:?}");
    TOKENS.into_iter().find(|t| *t == name)
}

/// A key pressed while a shortcut is being recorded: its `TOKENS` entry (`None` for a modifier or a key outside the
/// list) and the modifiers held with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecKey {
    pub key: Option<&'static str>,
    pub mods: Mods,
}

/// winit's modifiers as a chord's: Super is ⌘ on macOS and the Windows key elsewhere, as `Mods::cmd` is.
pub fn mods_of(m: slint::winit_030::winit::keyboard::ModifiersState) -> Mods {
    Mods { ctrl: m.control_key(), alt: m.alt_key(), shift: m.shift_key(), cmd: m.super_key() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accelerators_parse_to_one_canonical_form() {
        let c = |s: &str| Chord::parse(s).map(|c| c.canonical());
        assert_eq!(c("CmdOrCtrl+Shift+Space").as_deref(), Some("CmdOrCtrl+Shift+Space"));
        assert_eq!(c("shift + CmdOrCtrl + space").as_deref(), Some("CmdOrCtrl+Shift+Space"));
        assert_eq!(c("Alt+K").as_deref(), Some("Alt+KeyK"));
        assert_eq!(Chord::parse("shift+cmdorctrl+space").unwrap().hotkey().id(), Chord::parse("CmdOrCtrl+Shift+Space").unwrap().hotkey().id());
        for bad in ["", "Cmd+", "nonsense+", "Cmd+Shift+K+J", "K+Cmd", "Hyper+K"] {
            assert!(Chord::parse(bad).is_none(), "{bad}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn display_uses_apple_glyphs_in_apple_order() {
        assert_eq!(display("CmdOrCtrl+Shift+Space"), "⇧⌘Space");
        assert_eq!(display("Ctrl+Alt+Shift+CmdOrCtrl+KeyK"), "⌃⌥⇧⌘K");
        assert_eq!((Chord::parse("ctrl+alt+j").unwrap().canonical(), Chord::parse("Cmd+Ctrl+Q").unwrap().canonical()), ("Ctrl+Alt+KeyJ".into(), "CmdOrCtrl+Ctrl+KeyQ".into()));
        assert_eq!((display("Alt+ArrowUp"), display("CmdOrCtrl+Digit1"), display("CmdOrCtrl+Comma")), ("⌥↑".into(), "⌘1".into(), "⌘,".into()));
        assert_eq!((display(""), display("Hyper+K")), ("None".into(), "Hyper+K".into()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn check_wants_a_real_modifier_and_refuses_system_chords() {
        let chk = |s: &str| check(&Chord::parse(s).unwrap());
        assert!(chk("CmdOrCtrl+Shift+Space").is_ok() && chk("Ctrl+Alt+KeyJ").is_ok() && chk("Alt+F5").is_ok());
        for s in ["KeyK", "Shift+KeyK"] {
            assert_eq!(chk(s), Err("Add ⌘, ⌃ or ⌥ to the shortcut".into()));
        }
        assert_eq!(chk("Cmd+Space"), Err("⌘Space is reserved for Spotlight".into()));
        assert_eq!(chk("Shift+CmdOrCtrl+Digit4"), Err("⇧⌘4 is reserved for screenshots".into()));
        assert_eq!(chk("Cmd+Tab"), Err("⌘⇥ is reserved for the app switcher".into()));
    }

    #[test]
    fn every_recordable_key_is_one_global_hotkey_accepts() {
        use slint::winit_030::winit::keyboard::KeyCode;
        for t in TOKENS {
            let c = Chord::parse(&format!("Alt+{t}")).unwrap_or_else(|| panic!("{t}"));
            assert_eq!(c.key, t);
            assert_eq!(Chord::parse(&c.canonical()), Some(c.clone()));
        }
        assert_eq!((token(KeyCode::KeyK), token(KeyCode::Digit0), token(KeyCode::BracketLeft)), (Some("KeyK"), Some("Digit0"), Some("BracketLeft")));
        assert_eq!((token(KeyCode::ShiftLeft), token(KeyCode::SuperLeft), token(KeyCode::Fn)), (None, None, None));
    }

    #[test]
    fn winit_modifiers_map_to_mods() {
        use slint::winit_030::winit::keyboard::ModifiersState as M;
        assert_eq!(mods_of(M::SUPER | M::SHIFT), Mods { cmd: true, shift: true, ..Default::default() });
        assert_eq!(mods_of(M::CONTROL | M::ALT), Mods { ctrl: true, alt: true, ..Default::default() });
    }
}
