//! The theme: [`notrino_app::theme`], and the live theme (`ctl`), a tag's Slint rows (`tags`) and a color as Slint
//! draws it (`ToSlint`), which stay here.
pub use notrino_app::theme::*;

pub mod ctl;
pub mod tags;

pub use ctl::{apply, apply_preview, ThemeCtl};

/// A color as Slint draws it.
pub trait ToSlint {
    fn to_slint(self) -> slint::Color;
}

impl ToSlint for color::Rgba {
    fn to_slint(self) -> slint::Color {
        let [r, g, b, a] = self.to_rgba8();
        slint::Color::from_argb_u8(a, r, g, b)
    }
}
