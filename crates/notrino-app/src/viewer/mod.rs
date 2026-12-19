//! The in-app picture viewer's model: where the picture sits and how it zooms and pans (`geometry`), the zoom's motion
//! (`zoom`), and the pictures it steps through.
use std::path::PathBuf;

pub mod geometry;
pub mod zoom;

/// One of a note's pictures, as the viewer steps through them: its file and its accessible label.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewPicture {
    pub path: PathBuf,
    pub label: String,
}
