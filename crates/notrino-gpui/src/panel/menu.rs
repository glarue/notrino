//! A menu as data, so that tests can read it. The system draws it (`NativeMenu`).
use gpui::{Action, SharedString};
use gpui_component::native_menu::NativeMenu;

pub enum Item {
    Row {
        label: SharedString,
        action: Box<dyn Action>,
        enabled: bool,
        /// For a row that is on or off: whether it has its check mark.
        checked: Option<bool>,
    },
    Separator,
}

impl Item {
    /// A row that can be picked.
    pub fn row(label: impl Into<SharedString>, action: impl Action) -> Item {
        Item::Row { label: label.into(), action: Box::new(action), enabled: true, checked: None }
    }

    /// The same row, grayed unless `enabled`.
    pub fn enabled(mut self, on: bool) -> Item {
        if let Item::Row { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }

    /// The same row, on or off.
    pub fn checked(mut self, on: bool) -> Item {
        if let Item::Row { checked, .. } = &mut self {
            *checked = Some(on);
        }
        self
    }
}

/// Adds `items` to `menu`. A grayed row loses its check mark: the library draws one or the other.
pub fn build(items: Vec<Item>, menu: NativeMenu) -> NativeMenu {
    items.into_iter().fold(menu, |menu, item| match item {
        Item::Separator => menu.separator(),
        Item::Row { label, action, enabled: false, .. } => menu.menu_with_disabled(label, true, action),
        Item::Row { label, action, checked: Some(on), .. } => menu.menu_with_check(label, on, action),
        Item::Row { label, action, .. } => menu.menu(label, action),
    })
}

/// The rows' labels; `None` for a separator.
pub fn labels(items: &[Item]) -> Vec<Option<String>> {
    let label = |item: &Item| match item {
        Item::Row { label, .. } => Some(label.to_string()),
        Item::Separator => None,
    };
    items.iter().map(label).collect()
}
