//! Files dragged onto a window from Finder, as the windowing library reports them: they hover (one event per file as
//! they come over the window), they drop (one event per file, all in the same turn), or they leave. `FileDrop` gathers
//! the files dropped in a turn into one batch, and knows whether files hover. It owns no timers: the app reads the
//! pointer while they hover and takes the batch once the turn is over (`app::FileDrops`).
use std::path::PathBuf;

/// Files hovering over a window or dropped on it.
#[derive(Debug, Default)]
pub struct FileDrop {
    hovering: bool,
    /// The files dropped since the last batch was taken, in order.
    batch: Vec<PathBuf>,
}

impl FileDrop {
    /// Files came over the window: they hover until they leave (`canceled`) or their batch is taken (`take`).
    pub fn hovered(&mut self) {
        self.hovering = true;
    }

    /// File `p` was dropped: it joins the batch, after those dropped before it.
    pub fn dropped(&mut self, p: PathBuf) {
        self.batch.push(p);
    }

    /// The files left the window without dropping: the hover ends. A file dropped before it, in the same turn, stays in
    /// the batch.
    pub fn canceled(&mut self) {
        self.hovering = false;
    }

    /// The files dropped, in the order they were, as one batch (`None` when none were); the hover ends.
    pub fn take(&mut self) -> Option<Vec<PathBuf>> {
        self.hovering = false;
        Some(std::mem::take(&mut self.batch)).filter(|b| !b.is_empty())
    }

    /// Files hover over the window.
    pub fn hovering(&self) -> bool {
        self.hovering
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn dropped_files_in_one_turn_are_one_batch_in_order() {
        let mut d = FileDrop::default();
        // One hover event per file.
        d.hovered();
        d.hovered();
        assert!(d.hovering());
        d.dropped(p("/a/IMG_2.heic"));
        d.dropped(p("/a/IMG_1.heic"));
        d.dropped(p("/b/notes.pdf"));
        assert!(d.hovering(), "dropping isn't the end of the hover: taking the batch is");
        assert_eq!(d.take(), Some(vec![p("/a/IMG_2.heic"), p("/a/IMG_1.heic"), p("/b/notes.pdf")]), "in the order dropped");
        assert_eq!(d.take(), None, "taken once");
        // The next drag is a batch of its own.
        d.hovered();
        d.dropped(p("/c/shot.png"));
        assert_eq!(d.take(), Some(vec![p("/c/shot.png")]));
    }

    #[test]
    fn a_cancel_drops_nothing() {
        let mut d = FileDrop::default();
        d.hovered();
        d.canceled();
        assert!(!d.hovering(), "the files left");
        assert_eq!(d.take(), None, "nothing dropped");
        // Hovering again after they left, then dropping: only that drop.
        d.hovered();
        assert!(d.hovering());
        d.dropped(p("/a/one.png"));
        assert_eq!(d.take(), Some(vec![p("/a/one.png")]));
        // A cancel in the turn of a drop takes back nothing already dropped.
        d.hovered();
        d.dropped(p("/a/two.png"));
        d.canceled();
        assert_eq!(d.take(), Some(vec![p("/a/two.png")]));
    }

    #[test]
    fn take_ends_the_hover() {
        let mut d = FileDrop::default();
        assert!(!d.hovering(), "nothing hovers at first");
        d.hovered();
        d.dropped(p("/a/one.png"));
        assert!(d.take().is_some());
        assert!(!d.hovering(), "the batch taken, the hover is over");
        // Even with nothing dropped.
        d.hovered();
        assert_eq!(d.take(), None);
        assert!(!d.hovering());
    }
}
