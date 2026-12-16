//! The in-app picture viewer: its pure geometry and zoom model, the worker that decodes its pictures, and the controller
//! that drives its window.
use std::path::PathBuf;

pub mod ctl;
pub mod decode;
pub mod geometry;
pub mod gpu;
pub mod zoom;

/// One of a note's pictures, as the viewer steps through them: its file and its accessible label.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewPicture {
    pub path: PathBuf,
    pub label: String,
}
