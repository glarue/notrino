//! Background work's health (policy 4): the index, OCR and the state file each count their failures in a row. Each
//! failure is logged where it happens and retried (at the next launch, wake or volume mount, or by the next save); after
//! `STREAK` in a row, one line says so in Settings (under the Log row) until that area works again.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::error::{AppError, Cause, Op};

/// Background work that can fail without anyone waiting on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    Index,
    Ocr,
    StateFile,
}

impl Area {
    /// Every area, in the order `Health::line` looks at them.
    const ALL: [Area; 3] = [Area::Index, Area::Ocr, Area::StateFile];

    fn op(self) -> Op {
        match self {
            Area::Index => Op::Index,
            Area::Ocr => Op::Ocr,
            Area::StateFile => Op::StateFile,
        }
    }
}

/// How many failures in a row raise an area's line.
pub const STREAK: u32 = 3;

/// The failures in a row of each `Area`. Any thread may record one.
#[derive(Debug, Default)]
pub struct Health {
    runs: [AtomicU32; Area::ALL.len()],
}

impl Health {
    /// `a` failed once more.
    pub fn failed(&self, a: Area) {
        let _ = self.runs[a as usize].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_add(1)));
    }

    /// `a` worked: its count starts again.
    pub fn ok(&self, a: Area) {
        self.runs[a as usize].store(0, Ordering::Relaxed);
    }

    /// The line for the first area, in the order Index, Ocr, StateFile, that failed `STREAK` times or more in a row:
    /// the policy's wording for it (`AppError::message`).
    pub fn line(&self) -> Option<String> {
        let a = Area::ALL.into_iter().find(|&a| self.runs[a as usize].load(Ordering::Relaxed) >= STREAK)?;
        Some(AppError::new(a.op(), Cause::Other).message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(op: Op) -> Option<String> {
        Some(AppError::new(op, Cause::Other).message())
    }

    #[test]
    fn three_failures_in_a_row_raise_one_line_and_a_success_clears_it() {
        let h = Health::default();
        h.failed(Area::Index);
        h.failed(Area::Index);
        assert_eq!(h.line(), None);
        h.failed(Area::Ocr);
        assert_eq!(h.line(), None, "each area counts its own");
        h.failed(Area::Index);
        assert_eq!(h.line().as_deref(), Some("Search isn't up to date · Nōtrino keeps retrying"));
        h.failed(Area::Index);
        assert_eq!(h.line().as_deref(), Some("Search isn't up to date · Nōtrino keeps retrying"), "more is the same line");
        h.ok(Area::Index);
        assert_eq!(h.line(), None);
        h.failed(Area::Index);
        h.failed(Area::Index);
        assert_eq!(h.line(), None, "a success starts the count again");
    }

    #[test]
    fn the_line_names_the_first_area_in_order() {
        let h = Health::default();
        let streak = |a| (0..STREAK).for_each(|_| h.failed(a));
        streak(Area::StateFile);
        assert_eq!(h.line(), line(Op::StateFile));
        streak(Area::Ocr);
        assert_eq!(h.line(), line(Op::Ocr));
        streak(Area::Index);
        assert_eq!(h.line(), line(Op::Index));
        h.ok(Area::Index);
        assert_eq!(h.line(), line(Op::Ocr));
        h.ok(Area::Ocr);
        assert_eq!(h.line(), line(Op::StateFile));
        h.ok(Area::StateFile);
        assert_eq!(h.line(), None);
    }
}
