//! The settings both views read: the registry (what exists, how it is labeled and where it shows), the value codec
//! (the strings the UI passes, to and from `Settings`), and a color row's contrast warning.

pub mod registry;
pub mod value;
pub mod warn;

pub use registry::{def, groups, registry, visible, Chip, Choice, Group, GroupMeta, Kind, SettingDef, Spot, Zone};
pub use value::{clear, parse_color, read, write, SetError};
