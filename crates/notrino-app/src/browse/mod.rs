//! The browse window's model: its pages as queries on the index (`loader`), the rows and sidebar they show, its history
//! and key map (`nav`), and a note edited on a page (`edit`). The UI draws them.

pub mod conflicts;
pub mod deleted;
pub mod edit;
pub mod heat;
pub mod loader;
pub mod model;
pub mod nav;
pub mod sidebar;
