// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What the TUI keeps between frames, and what a key does to it: which
projects are listed and in what order, where the cursor is, what is
toggled. Nothing here draws or touches a repository.
*/

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use minitui::{Column, Filter, FilterOutcome, GridState, Scroll, Sort, Toast, Width, is_ctrl_c};
use std::{
    cmp::{Ordering, Reverse},
    time::Duration,
};

use super::query;
use crate::{
    config::Config,
    inventory::Place,
    report::{Report, Survey, against},
    status::{Against, Standing},
};

/// The columns before the hosts' and after them.
const LEADING: [&str; 3] = ["project", "branch", "local"];
const TRAILING: [&str; 2] = ["fetched", "commit"];
/// How long a word about the last key stays in the status line.
const TOAST_TTL: Duration = Duration::from_secs(4);

/// What a column of the table is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Col {
    Project,
    Branch,
    Local,
    /// The remotes on a host: the index of its [Place] in the survey's.
    Place(usize),
    Fetched,
    Commit,
}

/// A line of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// The heading of a group.
    Group(String),
    /// A project: the index of its report in the survey's.
    Project(usize),
}

/// What a key asks of the loop that the state cannot do itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Quit,
    /// Look at the repositories again.
    Reread,
}

/// The state of the main view.
pub struct App<'a> {
    pub config: &'a Config,
    pub survey: Survey<'a>,
    /// What the table lists, top to bottom.
    pub rows: Vec<Row>,
    /// The cursor: a row and a column.
    pub grid: GridState,
    pub filter: Filter,
    /// The column sorted by; none for the order of the configuration.
    pub sort: Option<Sort>,
    /// Whether the projects are listed under their groups.
    pub grouped: bool,
    /// Whether hidden and skipped projects are listed too.
    pub hidden: bool,
    /// Whether only the projects that need attention are listed.
    pub attention: bool,
    /// Whether the pane of the selected project is open.
    pub detail: bool,
    /// The help, when it is up.
    pub help: Option<Scroll>,
    pub toast: Toast,
    /// Whether the repositories are being looked at again.
    pub reading: bool,
}

impl Col {
    /// The column at `index` of a table with `places` hosts' columns.
    pub fn at(index: usize, places: usize) -> Option<Self> {
        match index.checked_sub(LEADING.len()) {
            None => [Self::Project, Self::Branch, Self::Local].get(index).copied(),
            Some(i) if i < places => Some(Self::Place(i)),
            Some(i) => [Self::Fetched, Self::Commit].get(i - places).copied(),
        }
    }
}

/// The table's columns, the hosts' between the fixed ones.
pub fn columns(places: &[Place]) -> Vec<Column<'_>> {
    let [project, branch, local] = LEADING;
    let [fetched, commit] = TRAILING;
    let mut columns: Vec<Column> = vec![
        Column::new(project, Width::CONTENT).priority(9),
        Column::new(branch, Width::Fit { min: 0, max: 24 }).priority(3),
        Column::new(local, Width::CONTENT).priority(8).descending_first(),
    ];
    columns.extend(places.iter().map(|place| Column::new(place.label(), Width::CONTENT).priority(7).descending_first()));
    columns.push(Column::new(fetched, Width::CONTENT).priority(2).descending_first());
    columns.push(Column::new(commit, Width::CONTENT).priority(1).descending_first());
    columns
}

/// How far from in sync a standing is, the worst highest, and by how many commits.
fn severity(standing: Standing) -> (u8, u32) {
    match standing {
        Standing::InSync => (0, 0),
        Standing::Absent => (1, 0),
        Standing::Ahead(n) => (2, n),
        Standing::Behind(n) => (3, n),
        Standing::Diverged { ahead, behind } => (4, ahead + behind),
    }
}

impl<'a> App<'a> {
    pub fn new(config: &'a Config, survey: Survey<'a>) -> Self {
        let mut app = Self {
            config,
            survey,
            rows: Vec::new(),
            grid: GridState::new(),
            filter: Filter::new(),
            sort: None,
            grouped: true,
            hidden: false,
            attention: false,
            detail: true,
            help: None,
            toast: Toast::new().ttl(TOAST_TTL),
            reading: false,
        };
        app.arrange();
        app
    }

    /* ===== what is listed ================================================== */

    /// The report of the project in `row`.
    pub fn report(&self, row: &Row) -> Option<&Report<'a>> {
        match row {
            Row::Project(i) => self.survey.reports.get(*i),
            Row::Group(_) => None,
        }
    }

    /// The project the cursor is on.
    pub fn selected(&self) -> Option<&Report<'a>> {
        self.grid.cursor.selected().and_then(|i| self.rows.get(i)).and_then(|row| self.report(row))
    }

    /// The column the cursor is on.
    pub fn column(&self) -> Option<Col> {
        self.grid.column().and_then(|index| Col::at(index, self.survey.places.len()))
    }

    /// How many columns the table has.
    pub fn width(&self) -> usize {
        LEADING.len() + self.survey.places.len() + TRAILING.len()
    }

    /// Whether hidden and skipped projects being off the list keeps `report` off it.
    fn off_list(&self, report: &Report) -> bool {
        !self.hidden && (report.project().hidden || report.project().skip)
    }

    /// How many projects are listed, of how many there are to list, and how many of those need attention.
    pub fn counts(&self) -> (usize, usize, usize) {
        let listed: usize = self.rows.iter().filter(|row| matches!(row, Row::Project(_))).count();
        let on_list = || self.survey.reports.iter().filter(|report| !self.off_list(report));
        (listed, on_list().count(), on_list().filter(|report| report.needs_attention()).count())
    }

    /// How many projects are hidden or skipped.
    pub fn unlisted(&self) -> usize {
        self.survey.reports.iter().filter(|report| report.project().hidden || report.project().skip).count()
    }

    /// The repositories were looked at again: the same view of what they are now.
    pub fn replace(&mut self, survey: Survey<'a>) {
        let column: Option<Place> = match self.column() {
            Some(Col::Place(i)) => self.survey.places.get(i).cloned(),
            _ => None,
        };
        let name: Option<String> = self.selected().map(|report| report.project().name.clone());
        self.survey = survey;
        self.reading = false;
        // a host's column may be elsewhere now, or gone
        if let Some(place) = column {
            let at: Option<usize> = self.survey.places.iter().position(|p| *p == place);
            self.grid.select_column(at.map(|i| LEADING.len() + i));
        }
        self.arrange_around(name);
    }

    /// List the projects anew, the cursor staying on its project.
    pub fn arrange(&mut self) {
        let name: Option<String> = self.selected().map(|report| report.project().name.clone());
        self.arrange_around(name);
    }

    fn arrange_around(&mut self, name: Option<String>) {
        let filter: String = self.filter.text().to_lowercase();
        let mut listed: Vec<usize> = (0..self.survey.reports.len())
            .filter(|&i| {
                let report: &Report = &self.survey.reports[i];
                !self.off_list(report)
                    && (!self.attention || report.needs_attention())
                    && query::matches(report, &filter)
            })
            .collect();
        if let Some(sort) = self.sort {
            listed.sort_by(|&a, &b| self.compare(sort, a, b));
        }

        let group = |i: usize| self.survey.reports[i].project().group.as_deref();
        let mut rows: Vec<Row> = Vec::with_capacity(listed.len());
        if self.grouped && listed.iter().any(|&i| group(i).is_some()) {
            // the ungrouped first, then each group where its first project is in the configuration
            rows.extend(listed.iter().filter(|&&i| group(i).is_none()).map(|&i| Row::Project(i)));
            let mut groups: Vec<(usize, &str)> = Vec::new();
            for &i in &listed {
                if let Some(name) = group(i)
                    && !groups.iter().any(|(_, known)| *known == name)
                {
                    let first: usize = (0..=i).find(|&k| group(k) == Some(name)).unwrap_or(i);
                    groups.push((first, name));
                }
            }
            groups.sort_by_key(|(first, _)| *first);
            for (_, name) in groups {
                rows.push(Row::Group(name.to_string()));
                rows.extend(listed.iter().filter(|&&i| group(i) == Some(name)).map(|&i| Row::Project(i)));
            }
        } else {
            rows.extend(listed.into_iter().map(Row::Project));
        }
        self.rows = rows;

        let found: Option<usize> = name.and_then(|name| {
            self.rows.iter().position(|row| self.report(row).is_some_and(|report| report.project().name == name))
        });
        if !self.grid.cursor.reselect(found, self.rows.len()) {
            self.settle();
        }
    }

    /// The cursor onto a project: off a heading, or from nowhere to the first.
    fn settle(&mut self) {
        let is_project = |i: usize| matches!(self.rows.get(i), Some(Row::Project(_)));
        let at: usize = self.grid.cursor.selected().unwrap_or(0);
        let onto: Option<usize> = (at..self.rows.len()).find(|&i| is_project(i)).or((0..at).rev().find(|&i| is_project(i)));
        self.grid.cursor.select(onto);
    }

    /* ===== the order ======================================================= */

    /// The reports at `a` and `b` in the order of `sort`; a project with nothing to compare last.
    fn compare(&self, sort: Sort, a: usize, b: usize) -> Ordering {
        let (a, b): (&Report, &Report) = (&self.survey.reports[a], &self.survey.reports[b]);
        match Col::at(sort.column, self.survey.places.len()) {
            Some(Col::Project) | None => sort.apply(a.project().name.to_lowercase().cmp(&b.project().name.to_lowercase())),
            Some(Col::Branch) => sort.apply(a.branch_label().cmp(&b.branch_label())),
            Some(Col::Local) => {
                let weight = |report: &Report| {
                    report.standing().map(|status| {
                        (status.local.busy.is_some(), status.local.dirty + status.local.stashes, report.needs_attention())
                    })
                };
                sort.cmp_opt(weight(a), weight(b))
            }
            Some(Col::Place(i)) => {
                let place: &Place = &self.survey.places[i];
                let worst = |report: &Report| self.against_in(report, place).map(|against| severity(against.standing)).max();
                sort.cmp_opt(worst(a), worst(b))
            }
            Some(Col::Fetched) => {
                // by age: the oldest fetch is the largest
                let fetched = |report: &Report| report.standing().and_then(|status| status.fetched).map(Reverse);
                sort.cmp_opt(fetched(a), fetched(b))
            }
            Some(Col::Commit) => {
                let committed = |report: &Report| report.head().map(|head| head.committed);
                sort.cmp_opt(committed(a), committed(b))
            }
        }
    }

    /// How the branch checked out stands against each remote of the project in `place`.
    pub fn against_in<'r>(&self, report: &'r Report, place: &'r Place) -> impl Iterator<Item = &'r Against> {
        let head = report.head();
        report.remotes_in(place).filter_map(move |remote| against(head?, &remote.name))
    }

    /// Sort by the column the cursor is on (the first without one); again turns it round.
    fn sort_by_column(&mut self) {
        let column: usize = self.grid.column().unwrap_or(0);
        let columns: Vec<Column> = columns(&self.survey.places);
        let sort: Sort = match self.sort {
            Some(mut sort) if sort.column == column => {
                sort.reverse();
                sort
            }
            _ => Sort::by(&columns, column),
        };
        let title: &str = columns.get(column).map_or("", Column::title);
        let way: &str = if sort.descending { "descending" } else { "ascending" };
        let word: String = format!("sorted by {title}, {way}");
        self.sort = Some(sort);
        self.toast.info(word);
    }

    /* ===== keys ============================================================ */

    /// One key.
    pub fn key(&mut self, key: KeyEvent) -> Action {
        if is_ctrl_c(key) {
            return Action::Quit;
        }
        if let Some(scroll) = &mut self.help {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q' | '?') | KeyCode::F(1) | KeyCode::Enter => self.help = None,
                _ => _ = scroll.key(key),
            }
            return Action::None;
        }
        match self.filter.handle_key(key) {
            FilterOutcome::Changed | FilterOutcome::Cleared => {
                self.arrange();
                return Action::None;
            }
            FilterOutcome::Done | FilterOutcome::Handled => return Action::None,
            // being typed: the keys that move the cursor are still the table's
            FilterOutcome::Ignored if self.filter.is_editing() => {
                self.navigate(key);
                return Action::None;
            }
            FilterOutcome::Ignored => {}
        }
        if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return Action::None;
        }

        match key.code {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('r') => return Action::Reread,
            KeyCode::Char('?') | KeyCode::F(1) => self.help = Some(Scroll::new()),
            KeyCode::Char('/') => self.filter.start(),
            KeyCode::Esc if self.filter.is_active() => {
                self.filter.clear();
                self.arrange();
            }
            KeyCode::Char('s') => {
                self.sort_by_column();
                self.arrange();
            }
            KeyCode::Char('S') => {
                self.sort = None;
                self.toast.info("in the order of the configuration");
                self.arrange();
            }
            KeyCode::Char('g') => {
                self.grouped = !self.grouped;
                self.arrange();
            }
            KeyCode::Char('a') => {
                self.hidden = !self.hidden;
                let unlisted: usize = self.unlisted();
                self.toast.info(match self.hidden {
                    true => format!("{unlisted} hidden or skipped listed too"),
                    false => format!("{unlisted} hidden or skipped off the list"),
                });
                self.arrange();
            }
            KeyCode::Char('!') => {
                self.attention = !self.attention;
                self.toast.info(match self.attention {
                    true => "only what needs attention",
                    false => "every project",
                });
                self.arrange();
            }
            KeyCode::Char('d') | KeyCode::Enter => self.detail = !self.detail,
            KeyCode::Char('j') => self.navigate(KeyCode::Down.into()),
            KeyCode::Char('k') => self.navigate(KeyCode::Up.into()),
            KeyCode::Char('h') => self.navigate(KeyCode::Left.into()),
            KeyCode::Char('l') => self.navigate(KeyCode::Right.into()),
            _ => self.navigate(key),
        }
        Action::None
    }

    /// The keys that move the cursor: ← → the column, the rest the row, past the headings.
    fn navigate(&mut self, key: KeyEvent) {
        if !key.modifiers.is_empty() {
            return;
        }
        let (len, width): (usize, usize) = (self.rows.len(), self.width());
        match key.code {
            KeyCode::Left => self.grid.previous_column(width),
            KeyCode::Right => self.grid.next_column(width),
            _ => {
                let rows: &[Row] = &self.rows;
                _ = self.grid.cursor.nav(len).selectable(|i| matches!(rows.get(i), Some(Row::Project(_)))).key(key);
            }
        }
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::fake;

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            _ = press(app, KeyCode::Char(c));
        }
    }

    /// The table's lines: a project's name, a group's in brackets.
    fn listed(app: &App) -> Vec<String> {
        app.rows
            .iter()
            .map(|row| match row {
                Row::Group(name) => format!("[{name}]"),
                Row::Project(i) => app.survey.reports[*i].project().name.clone(),
            })
            .collect()
    }

    fn on<'s>(app: &'s App) -> &'s str {
        app.selected().map_or("", |report| &report.project().name)
    }

    #[test]
    fn projects_under_their_groups_in_the_order_of_the_configuration() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        assert_eq!(listed(&app), ["gamma", "[tools]", "alpha", "beta", "[libs]", "epsilon"]);
        assert_eq!(on(&app), "gamma", "the cursor starts on the first project");
        assert_eq!(app.counts(), (4, 4, 2));

        _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(listed(&app), ["gamma", "alpha", "beta", "epsilon"]);
        _ = press(&mut app, KeyCode::Char('g'));
        _ = press(&mut app, KeyCode::Char('a'));
        assert_eq!(listed(&app), ["gamma", "[tools]", "alpha", "beta", "[libs]", "delta", "epsilon"]);
        assert_eq!((app.counts(), app.unlisted()), ((5, 5, 2), 1));
    }

    #[test]
    fn the_cursor_steps_over_the_headings() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(on(&app), "alpha");
        _ = press(&mut app, KeyCode::Char('j'));
        _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(on(&app), "epsilon");
        _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(on(&app), "beta");
        _ = press(&mut app, KeyCode::End);
        assert_eq!(on(&app), "epsilon");
        _ = press(&mut app, KeyCode::Home);
        assert_eq!(on(&app), "gamma");
    }

    #[test]
    fn the_columns_are_the_hosts_between_the_fixed_ones() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        assert_eq!((app.width(), app.column()), (7, None));
        let across: Vec<Option<Col>> = (0..8).map(|i| Col::at(i, 2)).collect();
        assert_eq!(
            across,
            [Col::Project, Col::Branch, Col::Local, Col::Place(0), Col::Place(1), Col::Fetched, Col::Commit]
                .map(Some)
                .into_iter()
                .chain([None])
                .collect::<Vec<_>>()
        );
        for _ in 0..4 {
            _ = press(&mut app, KeyCode::Right);
        }
        assert_eq!(app.column(), Some(Col::Place(0)));
        _ = press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.column(), Some(Col::Place(1)));
        _ = press(&mut app, KeyCode::Char('h'));
        assert_eq!(app.column(), Some(Col::Place(0)));
    }

    #[test]
    fn only_what_needs_attention() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        _ = press(&mut app, KeyCode::Down);
        _ = press(&mut app, KeyCode::Char('!'));
        assert_eq!(listed(&app), ["gamma", "[tools]", "beta"]);
        assert_eq!(on(&app), "beta", "alpha is gone: the cursor is on the project that took its place");
        _ = press(&mut app, KeyCode::Char('!'));
        assert_eq!((listed(&app).len(), on(&app)), (6, "beta"));
    }

    #[test]
    fn the_filter_is_typed_kept_and_dropped() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        _ = press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "tools");
        assert_eq!(listed(&app), ["[tools]", "alpha", "beta"]);
        assert_eq!(on(&app), "alpha");
        // the cursor moves while it is typed, and `q` is a letter
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(on(&app), "beta");
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::None);
        assert!(listed(&app).is_empty());
        _ = press(&mut app, KeyCode::Backspace);
        _ = press(&mut app, KeyCode::Enter);
        assert!(app.filter.is_active() && !app.filter.is_editing());
        assert_eq!(listed(&app), ["[tools]", "alpha", "beta"]);
        // kept: the keys are the table's again, and Esc drops it
        _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(listed(&app), ["alpha", "beta"]);
        _ = press(&mut app, KeyCode::Esc);
        assert_eq!(listed(&app).len(), 4);
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Quit);
    }

    #[test]
    fn sorted_by_the_column_the_cursor_is_on() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        _ = press(&mut app, KeyCode::Char('g'));
        // no column: by name
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(listed(&app), ["alpha", "beta", "epsilon", "gamma"]);
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(listed(&app), ["gamma", "epsilon", "beta", "alpha"]);

        // forge: the furthest from in sync first, a project with no remote there last both ways
        for _ in 0..4 {
            _ = press(&mut app, KeyCode::Right);
        }
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.sort, Some(Sort::new(3, true)));
        assert_eq!(listed(&app), ["beta", "alpha", "gamma", "epsilon"]);
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(listed(&app), ["alpha", "beta", "gamma", "epsilon"]);
        // work: behind is further than a mirror ahead
        _ = press(&mut app, KeyCode::Right);
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(listed(&app), ["gamma", "alpha", "beta", "epsilon"]);
        // local: the most changed first
        _ = press(&mut app, KeyCode::Left);
        _ = press(&mut app, KeyCode::Left);
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(listed(&app)[0], "beta");
        // the last commit: the latest first
        for _ in 0..4 {
            _ = press(&mut app, KeyCode::Right);
        }
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(listed(&app), ["beta", "alpha", "gamma", "epsilon"]);

        // under the groups the order holds within each
        _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(listed(&app), ["gamma", "[tools]", "beta", "alpha", "[libs]", "epsilon"]);
        _ = press(&mut app, KeyCode::Char('S'));
        assert_eq!((app.sort, listed(&app)[2].as_str()), (None, "alpha"));
    }

    #[test]
    fn read_again_the_cursor_stays_on_its_project_and_its_host() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        _ = press(&mut app, KeyCode::End);
        for _ in 0..5 {
            _ = press(&mut app, KeyCode::Right);
        }
        assert_eq!((on(&app), app.column()), ("epsilon", Some(Col::Place(1))));
        assert_eq!(press(&mut app, KeyCode::Char('r')), Action::Reread);
        app.reading = true;

        // the hosts the other way round, and a project fewer above the cursor
        let mut survey = fake::survey(&config);
        survey.places.reverse();
        survey.reports.remove(1);
        app.replace(survey);
        assert!(!app.reading);
        assert_eq!((on(&app), app.column()), ("epsilon", Some(Col::Place(0))));
        assert_eq!(listed(&app), ["gamma", "[tools]", "beta", "[libs]", "epsilon"]);
    }

    #[test]
    fn the_help_takes_the_keys_while_it_is_up() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        _ = press(&mut app, KeyCode::Char('?'));
        assert!(app.help.is_some());
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert_eq!(on(&app), "gamma", "the table does not move under it");
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::None);
        assert!(app.help.is_none());
        assert_eq!(app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::Quit);
    }
}
