//! The panel's actions and the keys bound to them, and how a key is written in the app.
use gpui::{actions, App, KeyBinding, Keystroke, NoAction, OperatingSystem};

actions!(
    panel,
    [
        QuitApp, Save, RowStart, RowEnd, SelectRowStart, SelectRowEnd, DeleteToRowStart, ItemIndent, ItemOutdent, Bold,
        Italic, NoKey, IgnoreSpelling, ToggleSpelling, AttachPicture, NewNote, OpenSettings, OpenBrowse, OpenSearch,
        OpenRecent, SwitchMode, RestoreDraft, ToggleFormatBar, OpenMenu, LineButton, ToggleAutoShot, Screenshot, PopupUp,
        PopupDown, PopupAccept, PopupClose, Discard, ConfirmNo
    ]
);

/// The key context of the panel's card.
pub const PANEL: &str = "NotrinoPanel";

/// The key context the card adds while the `#` or `[[` popup is open and nothing is composing: then it has these keys.
pub const POPUP: &str = "NotrinoPopup";

/// The key context of the prompt a discard asks first, while it has the keyboard: then only its keys act. Its Return
/// is no binding: the prompt hears it as a key (`PanelView::confirm_key`), which tells a held key from a new press.
pub const CONFIRM: &str = "NotrinoConfirm";

/// The key context of gpui-component's fields.
const FIELD: &str = "Input";

/// The panel's keys, its editor's, its popup's and its prompt's, bound once, after `gpui_component::init`. The field's
/// own ⌘↩ inserts nothing and lets the key go on: then this one saves. Esc is no binding of the card's: the card hears
/// it as a key (`PanelView::key_down`), which tells a held key from a new press. The field's own Escape goes first, and
/// lets the key go on when it has nothing to do. ⌘F is the field's search too: bound in the field's context as well,
/// after the library's, so the panel's wins.
pub fn bind_panel(cx: &mut App) {
    // GPUI's bindings take no "secondary".
    let k = |mac: &'static str, other: &'static str| if cfg!(target_os = "macos") { mac } else { other };
    cx.bind_keys([
        KeyBinding::new(k("cmd-q", "ctrl-q"), QuitApp, Some(PANEL)),
        KeyBinding::new(k("cmd-enter", "ctrl-enter"), Save, Some(PANEL)),
        KeyBinding::new(k("cmd-n", "ctrl-n"), NewNote, Some(PANEL)),
        KeyBinding::new(k("cmd-,", "ctrl-,"), OpenSettings, Some(PANEL)),
        KeyBinding::new(k("shift-cmd-b", "ctrl-shift-b"), OpenBrowse, Some(PANEL)),
        KeyBinding::new(k("cmd-f", "ctrl-f"), OpenSearch, Some(PANEL)),
        KeyBinding::new("alt-up", OpenRecent, Some(PANEL)),
        KeyBinding::new(k("cmd-e", "ctrl-e"), SwitchMode, Some(PANEL)),
        KeyBinding::new(k("alt-cmd-z", "ctrl-alt-z"), RestoreDraft, Some(PANEL)),
        KeyBinding::new(k("shift-cmd-backspace", "ctrl-shift-backspace"), Discard, Some(PANEL)),
        KeyBinding::new(k("shift-cmd-a", "ctrl-shift-a"), AttachPicture, Some(PANEL)),
    ]);
    // Screenshots are the Mac's alone.
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("shift-cmd-s", Screenshot, Some(PANEL))]);
    }
    bind_editor(cx);
    cx.bind_keys([KeyBinding::new(k("cmd-f", "ctrl-f"), OpenSearch, Some(FIELD))]);
    bind_popup(cx);
    // The prompt's, as the Slint app's: Esc says no, and ⌘Q still quits. No other key does anything: Tab would hand
    // the keyboard to the editor (the window's root binds it).
    cx.bind_keys([
        KeyBinding::new("escape", ConfirmNo, Some(CONFIRM)),
        KeyBinding::new(k("cmd-q", "ctrl-q"), QuitApp, Some(CONFIRM)),
        KeyBinding::new("tab", NoAction, Some(CONFIRM)),
        KeyBinding::new("shift-tab", NoAction, Some(CONFIRM)),
    ]);
}

/// The popup's keys, as the Slint app's: ↑ and ↓ move its selection and ↩ picks, also with ⌥ or ⇧ held; ⇥ picks, and
/// Esc closes it. In the field's context, after the library's and the editor's, so these win while the popup has the
/// keys. One the popup doesn't take goes on to theirs.
fn bind_popup(cx: &mut App) {
    let at = format!("{POPUP} > {FIELD}");
    let at = Some(at.as_str());
    cx.bind_keys([
        KeyBinding::new("up", PopupUp, at),
        KeyBinding::new("alt-up", PopupUp, at),
        KeyBinding::new("shift-up", PopupUp, at),
        KeyBinding::new("down", PopupDown, at),
        KeyBinding::new("alt-down", PopupDown, at),
        KeyBinding::new("shift-down", PopupDown, at),
        KeyBinding::new("enter", PopupAccept, at),
        KeyBinding::new("alt-enter", PopupAccept, at),
        KeyBinding::new("shift-enter", PopupAccept, at),
        KeyBinding::new("tab", PopupAccept, at),
        KeyBinding::new("escape", PopupClose, at),
    ]);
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
}

/// How the app writes a key: "⌘↩" on the Mac, "Ctrl+Enter" elsewhere. `spec` is in GPUI's form ("cmd-enter"); "cmd"
/// means Ctrl off the Mac.
pub fn label(spec: &str) -> String {
    label_for(spec, cfg!(target_os = "macos"))
}

/// `label` as the Mac (`mac`) or the other systems write it.
pub fn label_for(spec: &str, mac: bool) -> String {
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
            ("ctrl-alt-cmd-j", "⌃⌥⌘J", "Ctrl+Alt+J"),
            ("escape", "Esc", "Esc"),
            ("shift-tab", "⇧⇥", "Shift+Tab"),
            ("cmd-backspace", "⌘⌫", "Ctrl+Backspace"),
        ] {
            assert_eq!(label_for(spec, true), mac);
            assert_eq!(label_for(spec, false), other);
        }
        assert_eq!(label("cmd-enter"), if cfg!(target_os = "macos") { "⌘↩" } else { "Ctrl+Enter" });
    }

    #[test]
    fn key_labels_follow_the_system() {
        let mac = cfg!(target_os = "macos");
        assert_eq!(label("cmd-enter"), if mac { "⌘↩" } else { "Ctrl+Enter" });
        assert_eq!(label("alt-up"), if mac { "⌥↑" } else { "Alt+↑" });
    }
}
