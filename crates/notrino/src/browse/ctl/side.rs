//! The browse window's sidebar and month heat map, on `BrowseCtl`: the rows beside the page, the month's cells and
//! header, the keyboard's cursor day, and the rail; and the six-month strip under a long page's header, from the same
//! answer. Asked of the loader like a page (`Request::Sidebar`), each answer carrying its `gen`.

use chrono::{Datelike, Months, NaiveDate};
use notrino_core::index::Seek;
use slint::{Model, ModelRc, VecModel};

use super::{BrowseCtl, Load};
use crate::browse::heat;
use crate::browse::loader::{Request, SidebarData};
use crate::browse::model::STRIP_MIN_NOTES;
use crate::browse::nav::Page;
use crate::browse::sidebar::{self, label_parts, rail, side_rows, SideKind, SideRow};
use crate::error::AppError;
use crate::service::TagCountDto;
use crate::theme::tags::tag_hue;
use crate::{BHeat, BSideRow};

/// The sidebar as the window shows it: its rows, and the month heat map's.
#[derive(Default)]
pub(super) struct Side {
    /// What the loader sent for the newest request.
    data: SidebarData,
    /// The newest sidebar request: a reply to an older one is dropped.
    gen: u64,
    /// The first day of the month the heat map shows.
    month: NaiveDate,
    /// The day the month's header names, with its count: the hovered day, or the cursor's after an arrow.
    named: Option<NaiveDate>,
    /// Where the arrows left the keyboard's cursor (`cursor_day`).
    cursor: Option<NaiveDate>,
    /// "Show all" was picked for the tags, or the apps; "+N more" for the suggestions.
    all_tags: bool,
    all_apps: bool,
    all_suggestions: bool,
    rows: Vec<SideRow>,
    cells: Vec<heat::Cell>,
    /// The day the month's cells outline (`put_heat`).
    outlined: Option<NaiveDate>,
    /// The six-month strip's cells (empty while it doesn't show), and the weeks they outline (`put_strip`).
    strip: Vec<heat::Cell>,
    strip_weeks: Option<(NaiveDate, NaiveDate)>,
}

impl Side {
    /// The day in view the heat map outlines.
    pub(super) fn outlined(&self) -> Option<NaiveDate> {
        self.outlined
    }

    /// The tags the sidebar last listed: what the `#` popup offers.
    pub(super) fn tags(&self) -> &[TagCountDto] {
        &self.data.tags
    }

    /// Row `i` as the window shows it (`side-rows`).
    pub(super) fn row(&self, i: usize) -> Option<&SideRow> {
        self.rows.get(i)
    }
}

impl BrowseCtl {
    /// A fresh show: the sidebar or the rail as the state file has it, the heat map on this month, nothing asked yet.
    pub(super) fn side_opened(&self, rail: bool) {
        if let Some(w) = self.win.upgrade() {
            w.set_rail(rail);
        }
        let gen = self.side.borrow().gen;
        *self.side.borrow_mut() = Side { gen, month: first_of(self.today()), ..Side::default() };
        self.put_heat();
        self.put_strip();
    }

    /// The window hid: a sidebar still on its way is dropped.
    pub(super) fn side_closed(&self) {
        self.side.borrow_mut().gen += 1;
    }

    /// A sidebar from the loader. One older than the newest asked for is dropped; one that failed keeps what the
    /// sidebar shows (the loader logged it).
    pub(super) fn on_sidebar(&self, gen: u64, data: Result<SidebarData, AppError>) {
        if gen != self.side.borrow().gen {
            return;
        }
        if let Ok(data) = data {
            self.side.borrow_mut().data = data;
            self.put_side();
            self.put_heat();
            self.put_strip();
        }
    }

    /// Asks for the sidebar beside the current page, its heat map on the month shown.
    pub(super) fn request_side(&self) {
        let (gen, month) = {
            let mut s = self.side.borrow_mut();
            s.gen += 1;
            (s.gen, s.month)
        };
        let page = self.history.borrow().current().page.clone();
        self.loader.request(Request::Sidebar { gen, page, month, today: self.today(), tag_on: self.banner_tag_on.get() });
    }

    /// A new page on show: the heat map goes to the month of its day in view, its cursor starts afresh, and the last
    /// page's counts go (they are not this page's): until its own arrive, the month is blank.
    pub(super) fn follow_page(&self) {
        let day = self.day_in_view();
        let mut s = self.side.borrow_mut();
        (s.cursor, s.named) = (None, None);
        s.data.month.clear();
        s.data.ninety.clear();
        s.data.strip.clear();
        if let Some(d) = day {
            s.month = first_of(d);
        }
    }

    /// The day in view: that of the block on top of the view (the page's first before its rows are laid out), else the
    /// day a Day page (or Today) is of.
    pub(super) fn day_in_view(&self) -> Option<NaiveDate> {
        self.top_day().or_else(|| match self.shown.borrow().as_ref()? {
            Page::Today => Some(self.today()),
            Page::Day(d) => Some(*d),
            Page::Tag(_) | Page::App(_) | Page::Project(_) | Page::Untagged | Page::Suggested(_) => None,
            Page::Search(_) | Page::Conflicts | Page::Deleted => None,
        })
    }

    /// The day numbers' ink for the colors `k` the window now wears (`heat::card_ink`).
    pub(super) fn put_ink(&self, k: &crate::theme::tokens::Tokens) {
        if let Some(w) = self.win.upgrade() {
            w.set_card_ink(ModelRc::new(VecModel::from(heat::card_ink(k).to_vec())));
        }
    }

    /// The rows, the page on show marked, onto the window, and where Projects' note is among them (it wraps: the rail
    /// scrolls past it by its height).
    pub(super) fn put_side(&self) {
        let current = self.history.borrow().current().page.clone();
        let (rows, note) = {
            let mut s = self.side.borrow_mut();
            let rows = side_rows(&s.data, &current, s.all_tags, s.all_apps, s.all_suggestions);
            s.rows = rows;
            let note = s.rows.iter().position(|r| r.kind == SideKind::Note);
            let note = note.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1);
            let rows = s.rows
                .iter()
                .map(|r| {
                    let (label, tail) = label_parts(r);
                    BSideRow { kind: r.kind as i32, label: label.into(), tail: tail.into(), count: r.count.as_str().into(), current: r.current, hue: if r.kind == SideKind::Tag { tag_hue(&r.label) as i32 } else { -1 } }
                })
                .collect::<Vec<_>>();
            (rows, note)
        };
        if let Some(w) = self.win.upgrade() {
            w.set_side_rows(ModelRc::new(VecModel::from(rows)));
            w.set_side_note_row(note);
        }
    }

    /// The month's cells (shaded by the quantiles of the last 90 days, P5), the day in view outlined and the cursor
    /// day marked, onto the window, and its header.
    pub(super) fn put_heat(&self) {
        let today = self.today();
        let in_view = self.day_in_view();
        let cells = {
            let mut s = self.side.borrow_mut();
            let t = heat::thresholds(&s.data.ninety, today);
            let cells = heat::month_grid(s.month, &s.data.month, &t, today, in_view);
            s.cells = cells;
            s.outlined = in_view;
            let cursor = cursor_day(&s, in_view, today);
            s.cells.iter().map(|c| bheat(c, c.day == Some(cursor))).collect::<Vec<_>>()
        };
        if let Some(w) = self.win.upgrade() {
            w.set_month_cells(ModelRc::new(VecModel::from(cells)));
            w.set_can_next_month(self.side.borrow().month < first_of(today));
        }
        self.put_label();
    }

    /// The six-month strip under the header of a Tag, App or Project page (or a preview) of more than `STRIP_MIN_NOTES`
    /// notes (P11): the page's counts by day (`SidebarData::strip`), shaded by the quantiles of the last 90 days as the
    /// month is (P5), the weeks of the notes on screen outlined. Hidden on any other page.
    pub(super) fn put_strip(&self) {
        let Some(w) = self.win.upgrade() else { return };
        let paged = matches!(self.shown.borrow().as_ref(), Some(Page::Tag(_) | Page::App(_) | Page::Project(_) | Page::Untagged | Page::Suggested(_)));
        let long = paged && self.model.borrow().stats().count > STRIP_MIN_NOTES;
        let weeks = if long { self.weeks_on_screen() } else { None };
        let today = self.today();
        let cells = {
            let mut s = self.side.borrow_mut();
            s.strip = match long {
                true => heat::strip(&s.data.strip, &heat::thresholds(&s.data.ninety, today), today, weeks),
                false => Vec::new(),
            };
            s.strip_weeks = weeks;
            s.strip.iter().map(|c| bheat(c, false)).collect::<Vec<_>>()
        };
        w.set_strip_shown(long);
        // Only the cells that changed are set again (scrolling moves the outline): no cell is drawn anew.
        if self.strip_cells.row_count() != cells.len() {
            self.strip_cells.set_vec(cells);
        } else {
            for (i, c) in cells.into_iter().enumerate() {
                if self.strip_cells.row_data(i).as_ref() != Some(&c) {
                    self.strip_cells.set_row_data(i, c);
                }
            }
        }
    }

    /// The strip's outline follows the weeks on screen as the page scrolls and its rows are laid out.
    pub(super) fn follow_strip(&self) {
        let (shown, outlined) = {
            let s = self.side.borrow();
            (!s.strip.is_empty(), s.strip_weeks)
        };
        if shown && self.weeks_on_screen() != outlined {
            self.put_strip();
        }
    }

    /// A strip cell clicked: a date jump to its day within the page (`Seek::From`, no history entry). An inert one (a
    /// future day) does nothing.
    pub(super) fn strip_clicked(&self, i: i32) {
        let day = {
            let s = self.side.borrow();
            usize::try_from(i).ok().and_then(|i| s.strip.get(i)).filter(|c| !c.inert).and_then(|c| c.day)
        };
        if let Some(d) = day {
            self.pick_day(d);
        }
    }

    /// The month's header: its name, or the named day's count (spec §6: Slint has no tooltips).
    fn put_label(&self) {
        let label = {
            let s = self.side.borrow();
            let count = |d: NaiveDate| s.cells.iter().find(|c| c.day == Some(d)).map_or(0, |c| c.count);
            heat::month_label(s.month, s.named.map(|d| (d, count(d))))
        };
        if let Some(w) = self.win.upgrade() {
            w.set_month_label(label.into());
        }
    }

    /// A row: Today, a project, a suggestion (its preview), a tag or an app opens its page; "Show all" ("+N more")
    /// lists the rest of its section; Projects' note opens the Screen Recording setting.
    pub(super) fn side_clicked(&self, i: i32) {
        let Ok(i) = usize::try_from(i) else { return };
        let (row, above) = {
            let s = self.side.borrow();
            (s.rows.get(i).cloned(), i.checked_sub(1).and_then(|j| s.rows.get(j)).map(|r| r.kind))
        };
        let Some(row) = row else { return };
        if row.kind == SideKind::ShowAll {
            {
                let mut s = self.side.borrow_mut();
                match above {
                    Some(SideKind::Tag) => s.all_tags = true,
                    Some(SideKind::App) => s.all_apps = true,
                    Some(SideKind::Suggestion) => s.all_suggestions = true,
                    _ => return,
                }
            }
            self.put_side();
        } else if row.kind == SideKind::Note {
            let open = self.permission_hook.borrow().clone();
            open();
        } else if let Some(page) = row.page {
            self.open_page(page);
        }
    }

    /// ‹ or ›: another month, its counts asked for; never past this month (the months after it are all inert). Not a
    /// history entry.
    pub(super) fn month_step(&self, delta: i32) {
        {
            let mut s = self.side.borrow_mut();
            let months = Months::new(delta.unsigned_abs());
            let month = if delta < 0 { s.month.checked_sub_months(months) } else { s.month.checked_add_months(months) };
            let Some(month) = month.filter(|m| *m <= first_of(self.today())) else { return };
            (s.month, s.named) = (month, None);
        }
        self.put_heat();
        self.request_side();
    }

    /// The cell `i` (an index in `month-cells`), unless it is inert.
    fn live_day(&self, i: i32) -> Option<NaiveDate> {
        let s = self.side.borrow();
        usize::try_from(i).ok().and_then(|i| s.cells.get(i)).filter(|c| !c.inert).and_then(|c| c.day)
    }

    pub(super) fn day_clicked(&self, i: i32) {
        if let Some(d) = self.live_day(i) {
            self.pick_day(d);
        }
    }

    /// The hovered day's count goes in the header; -1 (left) or an inert cell, the month's name.
    pub(super) fn day_hovered(&self, i: i32) {
        let d = self.live_day(i);
        self.side.borrow_mut().named = d;
        self.put_label();
    }

    /// A day picked on the heat map jumps within a Tag, App or Project page or a preview (`Seek::From`, no history
    /// entry); on Today, a Day page, a Search page, the Conflicts page or Recently Deleted (no dates to jump to, P9) it
    /// opens that Day page. The block being edited is finished first (`commit_then`); until it is, nothing changes.
    fn pick_day(&self, d: NaiveDate) {
        if !self.commit_then(move |b| b.pick_day(d)) {
            return;
        }
        let page = self.history.borrow().current().page.clone();
        match page {
            Page::Tag(_) | Page::App(_) | Page::Project(_) | Page::Untagged | Page::Suggested(_) => {
                self.request_page(page, Seek::From(d), Load::Jump, true)
            }
            Page::Today | Page::Day(_) | Page::Search(_) | Page::Conflicts | Page::Deleted => self.open_page(self.day_page(d)),
        }
    }

    /// The month's title opens the Day page of the day in view, or Today when there is none.
    pub(super) fn month_title_clicked(&self) {
        let d = self.day_in_view().unwrap_or_else(|| self.today());
        self.open_page(self.day_page(d));
    }

    /// An arrow on the focused heat map: the cursor moves a day or a week (never past today), the month following it,
    /// and the header names its day.
    pub(super) fn heat_move(&self, dx: i32, dy: i32) {
        let today = self.today();
        let from = cursor_day(&self.side.borrow(), self.day_in_view(), today);
        let Some(to) = from.checked_add_signed(chrono::Duration::days(i64::from(dx) + 7 * i64::from(dy))) else { return };
        if to > today {
            return;
        }
        let moved = {
            let mut s = self.side.borrow_mut();
            (s.cursor, s.named) = (Some(to), Some(to));
            let month = first_of(to);
            std::mem::replace(&mut s.month, month) != month
        };
        self.put_heat();
        if moved {
            self.request_side();
        }
    }

    /// Enter on the focused heat map: a click on the cursor's day, when it is drawn in this month.
    pub(super) fn heat_enter(&self) {
        let today = self.today();
        let (d, month) = {
            let s = self.side.borrow();
            (cursor_day(&s, self.day_in_view(), today), s.month)
        };
        if first_of(d) == month {
            self.pick_day(d);
        }
    }

    /// A rail button: Today goes there; Calendar, Projects, Tags and Apps expand the sidebar, scrolled to their
    /// section.
    pub(super) fn rail_clicked(&self, code: i32) {
        let section: Option<&[SideKind]> = match code {
            rail::TODAY => return self.open_page(Page::Today),
            rail::CALENDAR => None,
            rail::PROJECTS => Some(&[SideKind::Project, SideKind::Suggestion, SideKind::Note]),
            rail::TAGS => Some(&[SideKind::Untagged, SideKind::Tag]),
            rail::APPS => Some(&[SideKind::App]),
            _ => return,
        };
        self.set_rail(false);
        let head = section.and_then(|k| sidebar::section_head(&self.side.borrow().rows, k));
        if let (Some(i), Some(w)) = (head, self.win.upgrade()) {
            w.invoke_show_side_row(i32::try_from(i).unwrap_or(i32::MAX));
        }
    }

    /// Collapses the sidebar to its rail, or expands it, and keeps the choice in the state file. A heat map that hides
    /// gives the keyboard back to the window.
    pub(super) fn set_rail(&self, on: bool) {
        let Some(w) = self.win.upgrade() else { return };
        if on && w.get_heat_focused() {
            w.invoke_focus_root();
        }
        w.set_rail(on);
        self.st.update_state(|s| s.browse.get_or_insert_with(Default::default).rail = on);
    }

    /// Today's Day page is Today.
    pub(super) fn day_page(&self, d: NaiveDate) -> Page {
        if d == self.today() {
            Page::Today
        } else {
            Page::Day(d)
        }
    }
}

/// The first day of `d`'s month.
fn first_of(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

/// A heat cell as the window draws it, `cursor` marking the keyboard's cursor day.
fn bheat(c: &heat::Cell, cursor: bool) -> BHeat {
    BHeat {
        day: c.day.map(|d| d.day().to_string()).unwrap_or_default().into(),
        level: i32::from(c.level),
        today: c.today,
        in_view: c.in_view,
        inert: c.inert,
        cursor,
    }
}

/// The heat map's cursor day: where the arrows left it in the month shown, else the day in view, else today, else
/// the month's first; never after today.
fn cursor_day(s: &Side, in_view: Option<NaiveDate>, today: NaiveDate) -> NaiveDate {
    let here = |d: &NaiveDate| first_of(*d) == s.month;
    s.cursor.filter(here).or(in_view.filter(here)).or(Some(today).filter(here)).unwrap_or(s.month).min(today)
}
