//! The panel's actions and the keys bound to them, and how a key is written in the app.
use gpui::{actions, App, KeyBinding, Keystroke, OperatingSystem};

actions!(
    panel,
    [
        Dismiss, QuitApp, RowStart, RowEnd, SelectRowStart, SelectRowEnd, DeleteToRowStart, ItemIndent, ItemOutdent,
        Bold, Italic, NoKey, IgnoreSpelling, ToggleSpelling, AttachPicture, ToggleLook
    ]
);

/// The key context of the panel's card.
pub const PANEL: &str = "NotrinoPanel";

/// The key context of gpui-component's fields.
const FIELD: &str = "Input";

/// The panel's keys and its editor's, bound once, after `gpui_component::init`. The field's own Escape (context "Input",
/// deeper) goes first, and lets the key go on when it has nothing to do; then this one dismisses the panel.
pub fn bind_panel(cx: &mut App) {
    let quit = if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" };
    cx.bind_keys([KeyBinding::new("escape", Dismiss, Some(PANEL)), KeyBinding::new(quit, QuitApp, Some(PANEL))]);
    bind_editor(cx);
}

/// The editor's keys, bound once, after `gpui_component::init`: a later binding wins, so in a field these take the
/// library's own. `NoKey` holds the keys that would add a cursor there.
pub fn bind_editor(cx: &mut App) {
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-left", RowStart, Some(FIELD)),
        KeyBinding::new("cmd-right", RowEnd, Some(FIELD)),
        KeyBinding::new("shift-cmd-left", SelectRowStart, Some(FIELD)),
        KeyBinding::new("shift-cmd-right", SelectRowEnd, Some(FIELD)),
        KeyBinding::new("cmd-backspace", DeleteToRowStart, Some(FIELD)),
        KeyBinding::new("cmd-b", Bold, Some(FIELD)),
        KeyBinding::new("cmd-i", Italic, Some(FIELD)),
        KeyBinding::new("alt-cmd-up", NoKey, Some(FIELD)),
        KeyBinding::new("alt-cmd-down", NoKey, Some(FIELD)),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        KeyBinding::new("home", RowStart, Some(FIELD)),
        KeyBinding::new("end", RowEnd, Some(FIELD)),
        KeyBinding::new("shift-home", SelectRowStart, Some(FIELD)),
        KeyBinding::new("shift-end", SelectRowEnd, Some(FIELD)),
        KeyBinding::new("ctrl-b", Bold, Some(FIELD)),
        KeyBinding::new("ctrl-i", Italic, Some(FIELD)),
        KeyBinding::new("ctrl-alt-up", NoKey, Some(FIELD)),
        KeyBinding::new("ctrl-alt-down", NoKey, Some(FIELD)),
    ]);
    // On Linux the library adds cursors with these.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    cx.bind_keys([
        KeyBinding::new("shift-alt-up", NoKey, Some(FIELD)),
        KeyBinding::new("shift-alt-down", NoKey, Some(FIELD)),
    ]);
    cx.bind_keys([
        KeyBinding::new("tab", ItemIndent, Some(FIELD)),
        KeyBinding::new("shift-tab", ItemOutdent, Some(FIELD)),
    ]);
    // Markdown styled or plain, for the hand check: ⌃⌥⌘M, Ctrl+Alt+Shift+M off the Mac.
    #[cfg(any(debug_assertions, feature = "bench"))]
    {
        let look = if cfg!(target_os = "macos") { "ctrl-alt-cmd-m" } else { "ctrl-alt-shift-m" };
        cx.bind_keys([KeyBinding::new(look, ToggleLook, Some(FIELD))]);
    }
}

/// How the app writes a key: "⌘↩" on the Mac, "Ctrl+Enter" elsewhere. `spec` is in GPUI's form ("cmd-enter"); "cmd"
/// means Ctrl off the Mac.
pub fn label(spec: &str) -> String {
    label_for(spec, cfg!(target_os = "macos"))
}

fn label_for(spec: &str, mac: bool) -> String {
    // "cmd" stays the platform key here; what it is called off the Mac is this function's own rule.
    let Ok(stroke) = Keystroke::parse_with_os(spec, OperatingSystem::Mac) else {
        debug_assert!(false, "{spec:?} is no key");
        return spec.to_string();
    };
    let m = stroke.modifiers;
    let held = if mac {
        [(m.control, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.platform, "⌘")]
    } else {
        [(m.control || m.platform, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+"), (false, "")]
    };
    let mut label: String = held.iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect();
    label.push_str(match (stroke.key.as_str(), mac) {
        ("enter", true) => "↩",
        ("enter", false) => "Enter",
        ("tab", true) => "⇥",
        ("tab", false) => "Tab",
        ("backspace", true) => "⌫",
        ("backspace", false) => "Backspace",
        ("escape", _) => "Esc",
        ("up", _) => "↑",
        ("down", _) => "↓",
        ("left", _) => "←",
        ("right", _) => "→",
        (key, _) => return label + &key.to_uppercase(),
    });
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_is_written_as_the_system_writes_keys() {
        for (spec, mac, other) in [
            ("cmd-enter", "⌘↩", "Ctrl+Enter"),
            ("alt-up", "⌥↑", "Alt+↑"),
            ("alt-cmd-z", "⌥⌘Z", "Ctrl+Alt+Z"),
            ("cmd-shift-b", "⇧⌘B", "Ctrl+Shift+B"),
            ("cmd-,", "⌘,", "Ctrl+,"),
            ("ctrl-alt-cmd-m", "⌃⌥⌘M", "Ctrl+Alt+M"),
            ("escape", "Esc", "Esc"),
            ("shift-tab", "⇧⇥", "Shift+Tab"),
            ("cmd-backspace", "⌘⌫", "Ctrl+Backspace"),
        ] {
            assert_eq!(label_for(spec, true), mac);
            assert_eq!(label_for(spec, false), other);
        }
        assert_eq!(label("cmd-enter"), if cfg!(target_os = "macos") { "⌘↩" } else { "Ctrl+Enter" });
    }
}
