//! The settings both views read: the registry (what exists, how it is labeled and where it shows), the value codec
//! (the strings the UI passes, to and from `Settings`), and the store that owns the live `Settings`.

pub mod about;
pub mod ctl;
pub mod ledger;
pub mod registry;
pub mod rows;
pub mod store;
pub mod value;
pub mod warn;

pub use registry::{def, groups, registry, visible, Chip, Choice, Group, GroupMeta, Kind, SettingDef, Spot, Zone};
pub use store::{Apply, SettingsStore};
pub use value::{clear, parse_color, read, write, SetError};
