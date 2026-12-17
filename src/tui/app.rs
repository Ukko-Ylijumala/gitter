// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What the TUI keeps between frames, and what a key does to it: which
projects are listed and in what order, where the cursor is, what is
toggled, what was asked for and is waiting for a go-ahead. Nothing here
draws or touches a repository: what is to be done to one is handed to
the loop as an [Action].
*/

use anyhow::{Error, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use minitui::{
    Column, Field, Filter, FilterOutcome, Form, FormAction, GridState, LineEditor, LogBuffer, LogLevel, LogScroll, Scroll, Sort, Toast, Width,
    is_ctrl_c,
};
use std::{
    cmp::{Ordering, Reverse},
    collections::{HashMap, HashSet},
    mem,
    sync::mpsc::Sender,
    time::{Duration, SystemTime},
};
use strum::{Display, EnumIter, IntoEnumIterator};

use super::query;
use crate::{
    askpass::Question,
    branch::{Listed, Target},
    giturl::RemoteUrl,
    config::{Config, OnDiverged, Project, Role},
    drift::{Drift, Side},
    edit::{Addition, Change, ProjectEdit, RemoteEdit, RemoteEdits},
    paths::abbreviate_home,
    inventory::{self, Checkout, Place, RemoteInfo, role_of},
    look::{Look, Page, What},
    report::{Report, Survey, against},
    state::State,
    status::{Against, Standing},
    sweep::{Event, HostState, Job, JobState, Kind, Op, Skip, clone_of, fetches, fetches_for},
    sync::{Plan, Resolve, Want, Why, plan},
    tag::{self, Standing as TagStanding, There},
};

/// The columns before the hosts' and after them.
const LEADING: [&str; 3] = ["project", "branch", "local"];
const TRAILING: [&str; 2] = ["fetched", "commit"];
/// A project's form is at least this wide: a URL is long.
const FORM_MIN_W: u16 = 76;
static FORM_NOTE: &str = "A remote whose name is taken away is removed. In the repository too, if it is on this machine.";
/// How long a word about the last key stays in the status line.
const TOAST_TTL: Duration = Duration::from_secs(4);
/// The fields of a project's form: its name, its group, whether it is hidden, then a name and a URL for each remote.
const NAME_FIELD: usize = 0;
const GROUP_FIELD: usize = 1;
const HIDDEN_FIELD: usize = 2;
const REMOTE_FIELDS: usize = 3;
/// The fields of the form a project is added with.
const FROM_FIELD: usize = 0;
const NEW_NAME_FIELD: usize = 1;
const NEW_GROUP_FIELD: usize = 2;
const INTO_FIELD: usize = 3;
const NEW_HIDDEN_FIELD: usize = 4;
static HIDDEN_LABEL: &str = "hidden: off the list until asked for";
static ADD_NOTE: &str = "From a directory here that is in a repository, or from the URL of one to clone: that one into the path given.";
/// Said when Enter filled in what was left empty, for it to be looked at before it is taken.
static FILLED_IN: &str = "filled in what was left empty: Enter again if that is right";
/// How many lines of what happened are kept.
const LOG_LINES: usize = 1000;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<'a> {
    None,
    Quit,
    /// Look at the repositories again.
    Reread,
    /// Fetch these remotes.
    Fetch(Vec<Job<'a>>),
    /// Bring these projects and their remotes level: the plan was agreed to.
    Sync(Errand<'a>),
    /// Clone these projects, which are not on this machine: that was agreed to.
    Clone(Vec<&'a Project>),
    /// Call what is under way off.
    Stop,
    /// Something was toggled that the configuration is read with: read it again.
    Reconfigure,
    /// Take a closer look at a project, to be [shown](App::show).
    Look(Look<'a>),
    /// Change the configuration files; how that went is [said](App::edited).
    Edit(Change),
    /// List the branches of a project's repository, to be [put up](App::show_branches).
    Branches(&'a Project),
    /// Check a branch out there; how that went is [said](App::switched).
    Switch(&'a Project, Target),
    /// Delete these branches there, with the commits only they have or not; how that went is [said](App::pruned).
    Prune(&'a Project, Vec<String>, bool),
    /// List the tags of a project's repository, to be [put up](App::show_tags).
    Tags(&'a Project),
}

/// A sync that was asked for: of which projects, and how far it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Errand<'a> {
    pub projects: Vec<&'a Project>,
    pub want: Want,
}

/// What can be done with a branch that has diverged from its remote, the first what is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumIter)]
pub enum Diverged {
    #[strum(serialize = "rebase: its commits onto the remote's")]
    Rebase,
    #[strum(serialize = "merge: the remote's side into it")]
    Merge,
    #[strum(serialize = "leave it as it is")]
    Leave,
}

/// Something put to the user before anything is done.
#[derive(Debug)]
pub enum Dialog<'a> {
    /// The branch checked out has diverged: what is to be done with it.
    Diverged { errand: Errand<'a>, choice: Diverged },
    /// What would be done, project by project: go, or not.
    Plan { errand: Errand<'a>, plans: Vec<Plan<'a>>, scroll: Scroll },
    /// The projects that would be cloned, from where and into where: go, or not.
    Clone { projects: Vec<&'a Project>, scroll: Scroll },
}

/// The groups, up to be renamed, ordered, added to and taken from.
#[derive(Debug, Default)]
pub struct GroupList {
    /// The group the cursor is on, by its name.
    pub on: Option<String>,
    /// A name being typed: of a new group, or of the one named.
    pub naming: Option<(Option<String>, LineEditor)>,
}

/// A project up to be changed: its name, its group, its remotes.
#[derive(Debug)]
pub struct ProjectForm {
    /// The project, by the name it has.
    pub project: String,
    pub form: Form,
    /// Its group, whether it is hidden, and its remotes, each a name and a URL, as they are.
    group: Option<String>,
    hidden: bool,
    remotes: Vec<(String, String)>,
}

/// The branches of a project, up for one to be switched to.
#[derive(Debug)]
pub struct BranchList<'a> {
    pub project: &'a Project,
    pub listed: Vec<Listed>,
    /// The cursor: which of `listed` it is on.
    pub at: usize,
    /// The name of a new one, while it is typed.
    pub naming: Option<LineEditor>,
    /// The branches to be deleted once that is agreed to, and whether with the commits only they have.
    pub removing: Option<(Vec<String>, bool)>,
}

/// The tags of a project, and which of them the remotes that were asked have.
#[derive(Debug)]
pub struct TagList<'a> {
    pub project: &'a Project,
    pub listed: Vec<tag::Listed>,
    /// The remotes a tag may be pushed to, each a name and a URL, in the repository's order.
    pub remotes: Vec<(String, String)>,
    /// What each remote that has answered said it has, by the remote's name.
    pub there: HashMap<String, There>,
    pub scroll: Scroll,
    /// The pushes that wait for a go-ahead.
    pub pushing: Option<Vec<Job<'a>>>,
}

/// What a project's repository and the configuration do not agree on of its remotes, up for one to be given the other's.
#[derive(Debug)]
pub struct DriftList<'a> {
    pub project: &'a Project,
    pub drifts: Vec<Drift>,
}

/// A project to be added, as far as it is typed.
#[derive(Debug)]
pub struct AddForm {
    pub form: Form,
    /// The directory a clone goes under when no path is given: where the cursor's project is.
    under: Option<String>,
}

/// Something ssh asks, and where the answer goes; none declines.
#[derive(Debug)]
pub struct Asked {
    pub question: Question,
    pub reply: Sender<Option<String>>,
}

/// How what is under way, or was last, has gone so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// How many remotes are asked something.
    pub jobs: usize,
    pub fetched: usize,
    pub pushed: usize,
    pub cloned: usize,
    /// How many remotes said which tags they have.
    pub asked: usize,
    pub failed: usize,
    pub skipped: usize,
    /// Steps of a sync that needed no remote: done, and not.
    pub moved: usize,
    pub stuck: usize,
    /// What a sync left as it is, each thing for its reason.
    pub left: usize,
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
    /// The projects marked, by name: what a key for one project is about while any of them is listed.
    pub marked: HashSet<String>,
    /// The help, when it is up.
    pub help: Option<Scroll>,
    /// The list of what has changed in the selected project's work tree, when it is up.
    pub changes: Option<Scroll>,
    /// The cursor's project, when it is up to be changed.
    pub editing: Option<ProjectForm>,
    /// A project that is being added, when its form is up.
    pub adding: Option<AddForm>,
    /// The project the cursor goes to when the repositories are next read: one that was given another name.
    follow: Option<String>,
    /// The groups, when they are up to be changed.
    pub groups: Option<GroupList>,
    /// The branches of the cursor's project, when they are up.
    pub branches: Option<BranchList<'a>>,
    /// The tags of the cursor's project, when they are up.
    pub tags: Option<TagList<'a>>,
    /// Where the remotes of the cursor's project are not the configuration's, when that is up.
    pub drift: Option<DriftList<'a>>,
    /// A closer look at a project, when one is up.
    pub page: Option<(Page, Scroll)>,
    pub toast: Toast,
    /// Whether the repositories are being looked at again.
    pub reading: bool,
    /// When each remote was last fetched by this app.
    pub state: &'a State,
    /// What the last fetch found of each host, by its name in the remotes' URLs.
    pub hosts: HashMap<String, HostState>,
    /// Where the fetch of each remote is, or ended: by project and remote.
    pub jobs: HashMap<(String, String), JobState>,
    /// Whether a fetch, a sync or a clone is under way, and whether it is a sync, or a clone.
    pub sweeping: bool,
    pub syncing: bool,
    pub cloning: bool,
    /// Whether what is under way, or was last, is a fetch and nothing else.
    fetching: bool,
    pub tally: Tally,
    /// The configuration as its files have it, without what was toggled here.
    pub base: &'a Config,
    /// A sync asked for, until the fetch that tells it what there is to do is over.
    pending: Option<Errand<'a>>,
    /// Whether what is under way was called off.
    called_off: bool,
    /// What is put to the user, when something is.
    pub dialog: Option<Dialog<'a>>,
    /// What happened, line by line, and whether its pane is open.
    pub log: LogBuffer,
    pub log_open: bool,
    pub log_scroll: LogScroll,
    /// What ssh is asking, and the answer as far as it is typed.
    pub asked: Option<Asked>,
    pub answer: LineEditor,
    /// Whether that is what ssh asked last, again: the answer was not it.
    pub asked_again: bool,
    last_prompt: Option<String>,
}

impl<'a> TagList<'a> {
    /// The tags here that the remote called `remote` said it has none of; nothing of one that has not answered.
    pub fn lacking(&self, remote: &str) -> Vec<String> {
        let Some(there) = self.there.get(remote) else { return Vec::new() };
        self.listed.iter().filter(|tag| tag.on(there) == TagStanding::Absent).map(|tag| tag.name.clone()).collect()
    }

    /// The remotes by how the tag `tag` stands on each: those that lack it, have another by its name, have not answered.
    pub fn standing(&self, tag: &tag::Listed) -> (Vec<&str>, Vec<&str>, Vec<&str>) {
        let (mut absent, mut differs, mut unasked): (Vec<&str>, Vec<&str>, Vec<&str>) = Default::default();
        for (remote, _) in &self.remotes {
            match self.there.get(remote).map(|there| tag.on(there)) {
                Some(TagStanding::Same) => {}
                Some(TagStanding::Absent) => absent.push(remote),
                Some(TagStanding::Differs) => differs.push(remote),
                None => unasked.push(remote),
            }
        }
        (absent, differs, unasked)
    }

    /// The tags only remotes have, by name, each with the remotes that have it.
    pub fn elsewhere(&self) -> Vec<(&str, Vec<&str>)> {
        let mut only: Vec<(&str, Vec<&str>)> = Vec::new();
        for (remote, _) in &self.remotes {
            let Some(there) = self.there.get(remote) else { continue };
            for name in there.keys().filter(|name| !self.listed.iter().any(|tag| tag.name == **name)) {
                match only.iter_mut().find(|(known, _)| known == name) {
                    Some((_, on)) => on.push(remote),
                    None => only.push((name, vec![remote])),
                }
            }
        }
        only.sort_unstable();
        only
    }

    /// The jobs that ask the remotes which tags they have.
    fn asks(&self) -> Vec<Job<'a>> {
        self.jobs(|_| Some(Op::Tags))
    }

    /// The jobs that push to each remote that has answered the tags it lacks.
    fn pushes(&self) -> Vec<Job<'a>> {
        self.jobs(|remote| Some(self.lacking(remote)).filter(|names| !names.is_empty()).map(Op::PushTags))
    }

    fn jobs(&self, op: impl Fn(&str) -> Option<Op>) -> Vec<Job<'a>> {
        let job = |(remote, url): &(String, String)| Some(Job { project: self.project, remote: remote.clone(), url: url.clone(), op: op(remote)? });
        self.remotes.iter().filter_map(job).collect()
    }
}

impl Tally {
    /// How many of the jobs have ended, one way or another.
    pub fn ended(&self) -> usize {
        self.fetched + self.pushed + self.cloned + self.failed + self.skipped
    }
}

impl Diverged {
    /// The choice `by` places on, round the ends.
    fn step(self, by: isize) -> Self {
        let all: Vec<Self> = Self::iter().collect();
        let at: isize = all.iter().position(|choice| *choice == self).unwrap_or(0) as isize;
        all[(at + by).rem_euclid(all.len() as isize) as usize]
    }

    fn resolve(self) -> Option<Resolve> {
        match self {
            Self::Rebase => Some(Resolve::Rebase),
            Self::Merge => Some(Resolve::Merge),
            Self::Leave => None,
        }
    }
}

impl Dialog<'_> {
    /// How many steps the plan has; none for another dialog.
    pub fn steps(&self) -> usize {
        match self {
            Self::Plan { plans, .. } => plans.iter().map(|plan| plan.steps.len()).sum(),
            Self::Diverged { .. } | Self::Clone { .. } => 0,
        }
    }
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

/// The table's columns, those titled `places` between the fixed ones.
pub fn columns<S: AsRef<str>>(places: &[S]) -> Vec<Column<'_>> {
    let [project, branch, local] = LEADING;
    let [fetched, commit] = TRAILING;
    let mut columns: Vec<Column> = vec![
        Column::new(project, Width::CONTENT).priority(9),
        Column::new(branch, Width::Fit { min: 0, max: 24 }).priority(3),
        Column::new(local, Width::CONTENT).priority(8).descending_first(),
    ];
    columns.extend(places.iter().map(|place| Column::new(place.as_ref(), Width::CONTENT).priority(7).descending_first()));
    columns.push(Column::new(fetched, Width::CONTENT).priority(2).descending_first());
    columns.push(Column::new(commit, Width::CONTENT).priority(1).descending_first());
    columns
}

/// `n remotes`, or the one.
fn remotes(n: usize) -> String {
    if n == 1 { "1 remote".to_string() } else { format!("{n} remotes") }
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
    pub fn new(config: &'a Config, survey: Survey<'a>, state: &'a State) -> Self {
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
            marked: HashSet::new(),
            changes: None,
            editing: None,
            adding: None,
            follow: None,
            groups: None,
            branches: None,
            tags: None,
            drift: None,
            page: None,
            toast: Toast::new().ttl(TOAST_TTL),
            reading: false,
            state,
            hosts: HashMap::new(),
            jobs: HashMap::new(),
            sweeping: false,
            syncing: false,
            cloning: false,
            fetching: false,
            tally: Tally::default(),
            base: config,
            pending: None,
            called_off: false,
            dialog: None,
            log: LogBuffer::new(LOG_LINES),
            log_open: false,
            log_scroll: LogScroll::new(),
            asked: None,
            answer: LineEditor::default(),
            asked_again: false,
            last_prompt: None,
        };
        app.lay_columns();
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

    /// Whether the project of `report` is marked.
    pub fn is_marked(&self, report: &Report) -> bool {
        self.marked.contains(&report.project().name)
    }

    /// How many of the projects listed are marked.
    pub fn marks(&self) -> usize {
        self.rows.iter().filter_map(|row| self.report(row)).filter(|report| self.is_marked(report)).count()
    }

    /// What a key for one project is about: the marked projects on the list, or with none of them the cursor's.
    fn aimed(&self) -> Vec<&Report<'a>> {
        let marked: Vec<&Report<'a>> = self.rows.iter().filter_map(|row| self.report(row)).filter(|report| self.is_marked(report)).collect();
        match marked.is_empty() {
            true => self.selected().into_iter().collect(),
            false => marked,
        }
    }

    /// Mark the cursor's project, or take its mark away, and go on to the next.
    fn toggle_mark(&mut self) {
        let Some(name) = self.selected().map(|report| report.project().name.clone()) else { return };
        if !self.marked.remove(&name) {
            self.marked.insert(name);
        }
        self.navigate(KeyEvent::from(KeyCode::Down));
    }

    /// No project marked and the cursor on no column: a key is about the whole of the cursor's project again.
    fn clear_marks(&mut self) {
        self.marked.clear();
        self.grid.select_column(None);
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
        let name: Option<String> = self.follow.take().or_else(|| self.selected().map(|report| report.project().name.clone()));
        // the columns there were stay until those of what is listed now are laid
        let places: Vec<Place> = mem::replace(&mut self.survey, survey).places;
        self.survey.places = places;
        self.reading = false;
        self.lay_columns();
        self.arrange_around(name);
    }

    /**
    Give the table the columns of what is on the list: the hosts of the
    configuration, and whatever else a listed project has a remote on. A
    host that only hidden projects are on has no column while they are
    off the list. The cursor and the sort stay on their columns, which
    may be elsewhere now; on none, if theirs is gone.
    */
    fn lay_columns(&mut self) {
        let listed = self.survey.reports.iter().filter(|report| !self.off_list(report)).map(|report| &report.item);
        let new: Vec<Place> = inventory::columns(self.config, listed);
        let old: Vec<Place> = mem::replace(&mut self.survey.places, new);
        let new: &[Place] = &self.survey.places;
        let moved = |index: usize| match Col::at(index, old.len())? {
            Col::Place(i) => new.iter().position(|place| *place == old[i]).map(|at| LEADING.len() + at),
            _ if index < LEADING.len() => Some(index),
            _ => Some(index - old.len() + new.len()),
        };
        let column: Option<usize> = self.grid.column().and_then(moved);
        let sort: Option<Sort> = self.sort.and_then(|sort| Some(Sort { column: moved(sort.column)?, ..sort }));
        self.grid.select_column(column);
        self.sort = sort;
    }

    /**
    Every group and how many projects it has, in the order they are
    listed in: those the configuration has tables of, in the order of
    the tables, then each of the others where its first project is.
    */
    pub fn group_names(&self) -> Vec<(String, usize)> {
        let of = |name: &str| self.config.projects.iter().filter(|project| project.group.as_deref() == Some(name)).count();
        let mut names: Vec<&str> = self.config.groups.iter().map(String::as_str).collect();
        for name in self.config.projects.iter().filter_map(|project| project.group.as_deref()) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names.into_iter().map(|name| (name.to_string(), of(name))).collect()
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
        // an empty group is listed when everything is, not when the list is narrowed to what is looked for
        let whole: bool = filter.is_empty() && !self.attention;
        let groups: Vec<(String, usize)> = self.group_names();
        if self.grouped && (listed.iter().any(|&i| group(i).is_some()) || (whole && !groups.is_empty())) {
            rows.extend(listed.iter().filter(|&&i| group(i).is_none()).map(|&i| Row::Project(i)));
            for (name, _) in &groups {
                let of: Vec<Row> = listed.iter().filter(|&&i| group(i) == Some(name)).map(|&i| Row::Project(i)).collect();
                if !of.is_empty() || (whole && self.config.groups.contains(name)) {
                    rows.push(Row::Group(name.clone()));
                    rows.extend(of);
                }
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
                        (status.local.busy.is_some(), status.local.dirty() + status.local.stashes, report.needs_attention())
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
                let fetched = |report: &Report| self.oldest_fetch(report).map(Reverse);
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
        let titles: Vec<&str> = self.survey.places.iter().map(Place::label).collect();
        let columns: Vec<Column> = columns(&titles);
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

    /// Put the list of what has changed in the selected project's work tree up, if anything has.
    fn list_changes(&mut self) {
        let Some(report) = self.selected() else { return };
        let name: &str = &report.project().name;
        match report.standing().map(|status| status.local.dirty()) {
            Some(0) => self.toast.info(format!("{name}: nothing changed in its work tree")),
            Some(_) => self.changes = Some(Scroll::new()),
            None => self.toast.info(format!("{name}: no work tree here to look at")),
        }
    }

    /// The work tree of the cursor's project; on a host's column its branch against the remote there.
    fn look_closer(&mut self) -> Action<'a> {
        let Some(report) = self.selected() else { return Action::None };
        let project: &'a Project = report.project();
        let name: &str = &project.name;
        let Some(status) = report.standing() else {
            self.toast.info(format!("{name}: no work tree here to look at"));
            return Action::None;
        };
        let what: What = match self.remote_at_cursor() {
            None if status.local.dirty() == 0 => {
                self.toast.info(format!("{name}: nothing changed in its work tree"));
                return Action::None;
            }
            None => What::Tree,
            Some(remote) => match status.head().zip(remote).and_then(|(head, remote)| Some((head, against(head, &remote.name)?))) {
                Some((head, there)) if there.standing != Standing::Absent => What::Sides { branch: head.name.clone(), against: there.clone() },
                _ => {
                    self.toast.info(format!("{name}: no branch there to look at this one against"));
                    return Action::None;
                }
            },
        };
        Action::Look(Look { project, what })
    }

    /// What is stashed in the cursor's project.
    fn look_at_stashes(&mut self) -> Action<'a> {
        let Some(report) = self.selected() else { return Action::None };
        let project: &'a Project = report.project();
        match report.standing().map(|status| status.local.stashes) {
            Some(0) => self.toast.info(format!("{}: nothing is stashed", project.name)),
            Some(_) => return Action::Look(Look { project, what: What::Stashes }),
            None => self.toast.info(format!("{}: no work tree here to look at", project.name)),
        }
        Action::None
    }

    /// The branches of the cursor's project are asked for.
    fn list_branches(&mut self) -> Action<'a> {
        let Some(report) = self.selected() else { return Action::None };
        let project: &'a Project = report.project();
        match report.standing() {
            Some(_) => Action::Branches(project),
            None => {
                self.toast.info(format!("{}: no repository here to have branches", project.name));
                Action::None
            }
        }
    }

    /// Put up what the repository of the cursor's project and the configuration do not agree on of its remotes.
    fn compare_remotes(&mut self) {
        let Some(report) = self.selected() else { return };
        let project: &'a Project = report.project();
        let drifts: Vec<Drift> = report.drift();
        match (&report.item.checkout, drifts.is_empty()) {
            (Checkout::Ready { .. }, false) => self.drift = Some(DriftList { project, drifts }),
            (Checkout::Ready { .. }, true) => self.toast.info(format!("{}: its remotes are the ones the configuration has", project.name)),
            _ => self.toast.info(format!("{}: no repository here to have remotes", project.name)),
        }
    }

    /// A key while that is up: one side is given what the other has, or neither.
    fn drift_key(&mut self, key: KeyEvent) -> Action<'a> {
        let Some(list) = self.drift.take() else { return Action::None };
        let project: String = list.project.name.clone();
        match key.code {
            KeyCode::Char('c') => return self.edit(Change::Remotes { project, from: Side::Repository }),
            KeyCode::Char('r') if list.drifts.iter().any(|drift| drift.step().is_some()) => {
                return self.edit(Change::Remotes { project, from: Side::Configuration });
            }
            KeyCode::Char('r') => self.toast.info(format!("{project}: the configuration has nothing its repository lacks, and nothing is removed from that")),
            KeyCode::Esc | KeyCode::Char('q' | 'R') => return Action::None,
            _ => {}
        }
        self.drift = Some(list);
        Action::None
    }

    /// The tags of the cursor's project are asked for.
    fn list_tags(&mut self) -> Action<'a> {
        let Some(report) = self.selected() else { return Action::None };
        let project: &'a Project = report.project();
        match report.standing() {
            Some(_) => Action::Tags(project),
            None => {
                self.toast.info(format!("{}: no repository here to have tags", project.name));
                Action::None
            }
        }
    }

    /**
    Put the tags of `project` up, or say why there are none. The jobs
    that ask its remotes which of them they have are returned, to be
    run: none while something else is under way.
    */
    pub fn show_tags(&mut self, project: &'a Project, listed: Result<Vec<tag::Listed>>) -> Vec<Job<'a>> {
        let listed: Vec<tag::Listed> = match listed {
            Ok(listed) => listed,
            Err(e) => {
                self.toast.error("the tags could not be listed (L: the log says why)");
                self.log.error(format!("{}: {e:#}", project.name));
                return Vec::new();
            }
        };
        let found: &[RemoteInfo] = self.report_of(&project.name).map_or(&[], |report| report.item.checkout.remotes());
        let remotes: Vec<(String, String)> =
            found.iter().filter(|remote| remote.role != Role::Ignore).map(|remote| (remote.name.clone(), remote.url.clone())).collect();
        let list = TagList { project, listed, remotes, there: HashMap::new(), scroll: Scroll::new(), pushing: None };
        let asks: Vec<Job<'a>> = match self.sweeping {
            true => {
                self.toast.info("c asks the remotes which tags they have, once what is under way is over");
                Vec::new()
            }
            false => list.asks(),
        };
        self.tags = Some(list);
        asks
    }

    /// A key while the tags are up.
    fn tags_key(&mut self, key: KeyEvent) -> Action<'a> {
        let Some(mut list) = self.tags.take() else { return Action::None };
        // the list stays up: what the remotes say after a push is shown in it
        if let Some(jobs) = list.pushing.take() {
            self.tags = Some(list);
            return match key.code {
                KeyCode::Enter | KeyCode::Char('y') => self.fetch(jobs),
                _ => Action::None,
            };
        }
        let mut action: Action<'a> = Action::None;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'T') => return Action::None,
            KeyCode::Char('c') => match list.asks() {
                asks if asks.is_empty() => self.toast.info(format!("{}: no remote to ask", list.project.name)),
                asks => action = self.fetch(asks),
            },
            KeyCode::Char('p') => match list.pushes() {
                pushes if !pushes.is_empty() => list.pushing = Some(pushes),
                _ if list.remotes.iter().any(|(remote, _)| !list.there.contains_key(remote)) => {
                    self.toast.info("not every remote has said which tags it has: c asks them")
                }
                _ => self.toast.info(format!("{}: no remote lacks a tag that is here", list.project.name)),
            },
            KeyCode::Char('j') => _ = list.scroll.by(1),
            KeyCode::Char('k') => _ = list.scroll.by(-1),
            _ => _ = list.scroll.key(key),
        }
        self.tags = Some(list);
        action
    }

    /// Put the branches of `project` up, the cursor on the one checked out, or say why there are none.
    pub fn show_branches(&mut self, project: &'a Project, listed: Result<Vec<Listed>>) {
        match listed {
            Ok(listed) => {
                let at: usize = listed.iter().position(|branch| branch.current).unwrap_or(0);
                self.branches = Some(BranchList { project, listed, at, naming: None, removing: None });
            }
            Err(e) => {
                self.toast.error("the branches could not be listed (L: the log says why)");
                self.log.error(format!("{}: {e:#}", project.name));
            }
        }
    }

    /// A key while the branches are up.
    fn branches_key(&mut self, key: KeyEvent) -> Action<'a> {
        let Some(mut list) = self.branches.take() else { return Action::None };
        if let Some(mut editor) = list.naming.take() {
            match key.code {
                KeyCode::Esc => self.branches = Some(list),
                KeyCode::Enter => match editor.take().trim() {
                    "" => self.branches = Some(list),
                    name => return self.switch(list.project, Target::New(name.to_string())),
                },
                _ => {
                    _ = editor.handle_key(key);
                    list.naming = Some(editor);
                    self.branches = Some(list);
                }
            }
            return Action::None;
        }
        // the list stays up, to be read again when they are gone
        if let Some((names, force)) = list.removing.take() {
            let project: &'a Project = list.project;
            self.branches = Some(list);
            return match key.code {
                KeyCode::Enter | KeyCode::Char('y') if !self.busy() => Action::Prune(project, names, force),
                _ => Action::None,
            };
        }
        let last: usize = list.listed.len().saturating_sub(1);
        let name: &str = &list.project.name;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'b') => return Action::None,
            KeyCode::Char('d' | 'D') => match list.listed.get(list.at) {
                Some(branch) if branch.current => self.toast.info(format!("{name}: {} is the one checked out, and stays", branch.name)),
                Some(branch) if branch.only_on.is_some() => self.toast.info(format!("{name}: {} is a remote's, there is none here to delete", branch.name)),
                Some(branch) => list.removing = Some((vec![branch.name.clone()], key.code == KeyCode::Char('D'))),
                None => {}
            },
            KeyCode::Char('x') => match list.listed.iter().filter(|branch| branch.spent()).map(|branch| branch.name.clone()).collect::<Vec<String>>() {
                spent if spent.is_empty() => self.toast.info(format!("{name}: no branch whose remote branch is gone, or that follows nothing and is merged")),
                spent => list.removing = Some((spent, false)),
            },
            KeyCode::Up | KeyCode::Char('k') => list.at = list.at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => list.at = (list.at + 1).min(last),
            KeyCode::Home => list.at = 0,
            KeyCode::End => list.at = last,
            KeyCode::Char('n') => list.naming = Some(LineEditor::default()),
            KeyCode::Enter => match list.listed.get(list.at) {
                Some(branch) if branch.current => {
                    self.toast.info(format!("{}: {} is the one checked out", list.project.name, branch.name));
                    return Action::None;
                }
                Some(branch) => return self.switch(list.project, branch.target()),
                None => {}
            },
            _ => {}
        }
        self.branches = Some(list);
        Action::None
    }

    /// Check `target` out in `project`, unless something is under way that reads its branches.
    fn switch(&mut self, project: &'a Project, target: Target) -> Action<'a> {
        match self.busy() {
            true => Action::None,
            false => Action::Switch(project, target),
        }
    }

    /// A branch was switched to, or git would not: say which.
    pub fn switched(&mut self, project: &Project, target: &Target, done: Result<()>) {
        let (name, branch): (&str, &str) = (&project.name, target.name());
        match done {
            Ok(()) => {
                self.toast.info(format!("{name}: on {branch} now"));
                self.log.info(format!("{name}: switched to {branch}"));
            }
            Err(e) => {
                self.toast.error(format!("{name}: not switched to {branch} (L: the log says why)"));
                self.log.error(format!("{name}: {e:#}"));
            }
        }
    }

    /// Branches of `project` were deleted, or git would not: say which.
    pub fn pruned(&mut self, project: &Project, done: Vec<(String, Result<()>)>) {
        let name: &str = &project.name;
        let (mut gone, mut kept): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        for (branch, done) in done {
            match done {
                Ok(()) => {
                    self.log.info(format!("{name}: branch {branch} deleted"));
                    gone.push(branch);
                }
                Err(e) => {
                    self.log.error(format!("{name}: branch {branch} not deleted: {e:#}"));
                    kept.push(branch);
                }
            }
        }
        match (gone.is_empty(), kept.is_empty()) {
            (_, true) => self.toast.info(format!("{name}: deleted {}", gone.join(", "))),
            (true, false) => self.toast.error(format!("{name}: {} not deleted: D deletes one with commits only it has (L: the log says why)", kept.join(", "))),
            (false, false) => self.toast.warn(format!("{name}: deleted {}; {} left, with commits only they have (L: the log)", gone.join(", "), kept.join(", "))),
        }
    }

    /// Put what a closer look found up, or say why there is nothing.
    pub fn show(&mut self, looked: Result<Page>) {
        match looked {
            Ok(page) => self.page = Some((page, Scroll::new())),
            Err(e) => {
                self.toast.error("that could not be looked at: see the log");
                self.log.error(format!("{e:#}"));
            }
        }
    }

    /* ===== keys ============================================================ */

    /// One key.
    pub fn key(&mut self, key: KeyEvent) -> Action<'a> {
        if is_ctrl_c(key) {
            return Action::Quit;
        }
        if self.asked.is_some() {
            self.answer_key(key);
            return Action::None;
        }
        if let Some(scroll) = &mut self.help {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q' | '?') | KeyCode::F(1) | KeyCode::Enter => self.help = None,
                _ => _ = scroll.key(key),
            }
            return Action::None;
        }
        if let Some(scroll) = &mut self.changes {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q' | 't') | KeyCode::Enter => self.changes = None,
                _ => _ = scroll.key(key),
            }
            return Action::None;
        }
        if let Some((_, scroll)) = &mut self.page {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q' | 'D' | 'z') | KeyCode::Enter => self.page = None,
                KeyCode::Char('j') => _ = scroll.by(1),
                KeyCode::Char('k') => _ = scroll.by(-1),
                KeyCode::Left | KeyCode::Right => _ = scroll.key_sideways(key),
                _ => _ = scroll.key(key),
            }
            return Action::None;
        }
        if self.editing.is_some() {
            return self.editing_key(key);
        }
        if self.adding.is_some() {
            return self.adding_key(key);
        }
        if self.groups.is_some() {
            return self.groups_key(key);
        }
        if self.branches.is_some() {
            return self.branches_key(key);
        }
        if self.tags.is_some() {
            return self.tags_key(key);
        }
        if self.drift.is_some() {
            return self.drift_key(key);
        }
        if self.dialog.is_some() {
            return self.dialog_key(key);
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
        // with Ctrl the project goes where the cursor would
        if key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Up | KeyCode::Down) {
            return self.move_selected(key.code == KeyCode::Up);
        }
        if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return Action::None;
        }

        match key.code {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('r') => return Action::Reread,
            KeyCode::Char('f') => return self.fetch_selected(),
            KeyCode::Char('F') => return self.fetch_listed(),
            KeyCode::Char('y') => return self.sync_selected(Want { held: true, resolve: self.resolve(), ..Want::SYNC }),
            KeyCode::Char('Y') => return self.sync_listed(Want::SYNC),
            KeyCode::Char('u') => return self.sync_selected(Want { resolve: self.resolve(), ..Want::ARRIVE }),
            KeyCode::Char('U') => return self.sync_listed(Want::ARRIVE),
            KeyCode::Char('p') => return self.sync_selected(Want { held: true, ..Want::LEAVE }),
            KeyCode::Char('P') => return self.sync_listed(Want::LEAVE),
            KeyCode::Char('c') => return self.clone_selected(),
            KeyCode::Char('C') => return self.clone_listed(),
            KeyCode::Char('H') => return self.toggle_hold(),
            KeyCode::Char('m') => return self.next_role(),
            KeyCode::Char('X') if self.sweeping => {
                self.called_off = true;
                return Action::Stop;
            }
            KeyCode::Char('L') => {
                self.log_open = !self.log_open;
                self.log_scroll.follow();
            }
            KeyCode::Char('?') | KeyCode::F(1) => self.help = Some(Scroll::new()),
            KeyCode::Char('b') => return self.list_branches(),
            KeyCode::Char('T') => return self.list_tags(),
            KeyCode::Char('R') => self.compare_remotes(),
            KeyCode::Char('e') => self.edit_selected(),
            KeyCode::Char('A') => self.add_project(),
            KeyCode::Char('G') => {
                let on: Option<String> = self.selected().and_then(|report| report.project().group.clone());
                self.groups = Some(GroupList { on, naming: None });
            }
            KeyCode::Char(' ') => self.toggle_mark(),
            KeyCode::Backspace => self.clear_marks(),
            KeyCode::Char('t') => self.list_changes(),
            KeyCode::Char('D') => return self.look_closer(),
            KeyCode::Char('z') => return self.look_at_stashes(),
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
                self.lay_columns();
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

    /// A key while ssh waits for an answer: Enter gives it, Esc declines.
    fn answer_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.reply(true),
            KeyCode::Esc => self.reply(false),
            _ => _ = self.answer.handle_key(key),
        }
    }

    /// Send what was typed to who asked, or that nothing is given.
    fn reply(&mut self, given: bool) {
        let answer: String = self.answer.take();
        if let Some(asked) = self.asked.take() {
            // nobody waiting any more is their loss
            _ = asked.reply.send(given.then_some(answer));
        }
    }

    /// ssh asks something: put it to the user.
    pub fn ask(&mut self, asked: Asked) {
        self.reply(false);
        self.answer = LineEditor::default().secret(asked.question.secret);
        self.asked_again = self.last_prompt.as_deref() == Some(asked.question.prompt.as_str());
        self.last_prompt = Some(asked.question.prompt.clone());
        self.asked = Some(asked);
    }

    /* ===== fetching ======================================================== */

    /// The remotes of the cursor's project to fetch: on a host's column those there, else all.
    fn fetch_selected(&mut self) -> Action<'a> {
        let mut jobs: Vec<Job<'a>> = Vec::new();
        for report in self.aimed() {
            let mut of: Vec<Job<'a>> = fetches([report], None);
            if let Some(Col::Place(i)) = self.column() {
                let place: &Place = &self.survey.places[i];
                of.retain(|job| report.remotes_in(place).any(|remote| remote.name == job.remote));
            }
            jobs.extend(of);
        }
        self.fetch(jobs)
    }

    /// Every remote of every project listed.
    fn fetch_listed(&mut self) -> Action<'a> {
        let listed = self.rows.iter().filter_map(|row| self.report(row));
        self.fetch(fetches(listed, None))
    }

    /// Whether something is under way, said if so: one thing at a time.
    fn busy(&mut self) -> bool {
        if self.sweeping {
            self.toast.warn("something is under way: X calls it off");
        }
        self.sweeping
    }

    fn fetch(&mut self, jobs: Vec<Job<'a>>) -> Action<'a> {
        if self.busy() {
            return Action::None;
        }
        if jobs.is_empty() {
            self.toast.info("no remote to fetch there");
            return Action::None;
        }
        Action::Fetch(jobs)
    }

    /// A fetch of `jobs` begins: what the last one found of them is forgotten.
    pub fn begin_sweep(&mut self, jobs: &[Job]) {
        for job in jobs {
            self.jobs.remove(&(job.project.name.clone(), job.remote.clone()));
        }
        self.begin(false);
        self.tally.jobs = jobs.len();
        let of: String = remotes(jobs.len());
        self.log.info(match jobs.first().map(|job| &job.op) {
            Some(Op::Tags) => format!("asking {of} for the tags there"),
            Some(Op::PushTags(_)) => format!("pushing tags to {of}"),
            _ => format!("fetching {of}"),
        });
        self.fetching = jobs.iter().all(|job| job.op == Op::Fetch);
    }

    /// The sync of `errand` begins.
    pub fn begin_sync(&mut self, errand: &Errand) {
        self.jobs.retain(|(project, _), _| !errand.projects.iter().any(|asked| asked.name == *project));
        self.begin(true);
        self.log.info(match errand.projects.as_slice() {
            [one] => format!("syncing {}", one.name),
            many => format!("syncing {} projects", many.len()),
        });
    }

    fn begin(&mut self, syncing: bool) {
        self.hosts.clear();
        self.last_prompt = None;
        self.sweeping = true;
        self.syncing = syncing;
        self.cloning = false;
        self.fetching = false;
        self.called_off = false;
        self.tally = Tally::default();
    }

    /// Something happened in the fetch under way.
    pub fn sweep_event(&mut self, event: Event<'a>) {
        match event {
            Event::Host { host, state } => {
                match &state {
                    HostState::Offline(why) => {
                        let note: Option<&String> =
                            self.config.label_of(&host).and_then(|label| self.config.hosts.get(label)).and_then(|host| host.note.as_ref());
                        let note: String = note.map_or_else(String::new, |note| format!(": {note}"));
                        self.log.warn(format!("{host}: offline ({why}){note}"));
                    }
                    HostState::Locked(why) => self.log.warn(format!("{host}: locked ({why})")),
                    HostState::Asking => self.log.info(format!("{host}: ssh needs to know something")),
                    HostState::Up => self.log.info(format!("{host}: there")),
                    HostState::Probing => {}
                }
                self.hosts.insert(host, state);
            }
            Event::Job { project, remote, kind, state } => {
                match (&state, kind) {
                    (JobState::Done(brought), Kind::Fetch) => {
                        self.tally.fetched += 1;
                        let what: &str = if brought.is_empty() { "nothing new" } else { brought };
                        self.log.info(format!("{project}/{remote}: {what}"));
                    }
                    (JobState::Done(took), Kind::Push) => {
                        self.tally.pushed += 1;
                        self.log.info(match took.is_empty() {
                            true => format!("{project}/{remote}: had it all"),
                            false => format!("{project}/{remote}: pushed {took}"),
                        });
                    }
                    (JobState::Done(_), Kind::Clone) => {
                        self.tally.cloned += 1;
                        self.log.info(format!("{project}: cloned from {remote}"));
                    }
                    (JobState::Done(_), Kind::Tags) => self.tally.asked += 1,
                    (JobState::Failed(why), _) => {
                        self.tally.failed += 1;
                        self.log.error(format!("{project}/{remote}: {kind} failed: {why}"));
                    }
                    (JobState::Skipped(_), _) => self.tally.skipped += 1,
                    // what a sync pushes is known only as it goes, and what a clone fetches after it
                    (JobState::Queued, _) if self.syncing || self.cloning => self.tally.jobs += 1,
                    (JobState::Queued | JobState::Running, _) => {}
                }
                self.jobs.insert((project.to_string(), remote), state);
            }
            Event::Did { project, what, failed: None } => {
                self.tally.moved += 1;
                self.log.info(format!("{project}: {what}"));
            }
            Event::Did { project, what, failed: Some(why) } => {
                self.tally.stuck += 1;
                self.log.error(format!("{project}: {what}: failed: {why}"));
            }
            Event::Left(left) => {
                self.tally.left += 1;
                self.log.warn(format!("{}: left: {left}", left.project.name));
            }
            Event::Read(report) => {
                let name: &str = &report.project().name;
                if let Some(old) = self.survey.reports.iter_mut().find(|old| old.project().name == name) {
                    *old = *report;
                    self.lay_columns();
                    self.arrange();
                }
            }
            Event::Tags { project, remote, there } => {
                self.log.info(format!("{project}/{remote}: has {} tags", there.len()));
                if let Some(list) = self.tags.as_mut().filter(|list| list.project.name == project) {
                    list.there.insert(remote, there);
                }
            }
            Event::Note(note) => self.log.warn(note),
            Event::Finished => self.end_sweep(),
        }
    }

    /// What was under way is over: say how it went, and go on to what waited for it.
    fn end_sweep(&mut self) {
        self.sweeping = false;
        let tally: Tally = self.tally;
        let failed: usize = tally.failed + tally.stuck;
        let counted = [
            (tally.cloned, "cloned"),
            (tally.fetched, "fetched"),
            (tally.asked, "asked for their tags"),
            (tally.moved, "updated here"),
            (tally.pushed, "pushed"),
            (failed, "failed"),
            (tally.left, "left as they are"),
            (tally.skipped, "passed over"),
        ];
        // a fetch says how many it fetched though that is none
        let said = |(n, word): &(usize, &str)| *n > 0 || (self.fetching && *word == "fetched");
        let parts: Vec<String> = counted.iter().filter(|part| said(part)).map(|(n, word)| format!("{n} {word}")).collect();
        let mut word: String = if parts.is_empty() { "nothing was to be done".to_string() } else { parts.join(", ") };
        let stranded: usize = self.survey.reports.iter().filter(|report| self.stranded(report)).count();
        if stranded > 0 {
            word.push_str(&format!("; {stranded} with work only a host that is offline would get"));
        }
        if self.called_off {
            word.push_str("; called off");
        }
        let level: LogLevel = match (failed, tally.skipped + tally.left + stranded) {
            (0, 0) => LogLevel::Info,
            (0, _) => LogLevel::Warn,
            _ => LogLevel::Error,
        };
        self.log.push(level, word.clone());
        self.toast.show(level, word);
        self.syncing = false;
        self.cloning = false;

        if let Some(errand) = self.pending.take()
            && !self.called_off
        {
            self.propose(errand);
        }
    }

    /* ===== syncing ========================================================= */

    /// What is done with a diverged branch without asking, by the configuration; none: it is asked.
    fn resolve(&self) -> Option<Resolve> {
        match self.config.settings.on_diverged {
            OnDiverged::Ask => None,
            OnDiverged::Rebase => Some(Resolve::Rebase),
            OnDiverged::Merge => Some(Resolve::Merge),
        }
    }

    /// The project's remote under the cursor, when the cursor is on a host's column: the first there.
    fn remote_at_cursor(&self) -> Option<Option<&RemoteInfo>> {
        let (Some(report), Some(Col::Place(i))) = (self.selected(), self.column()) else { return None };
        Some(report.remotes_in(&self.survey.places[i]).next())
    }

    /// The cursor's project as `want` has it; on a host's column, with its remote there and no other.
    fn sync_selected(&mut self, want: Want) -> Action<'a> {
        let aimed: Vec<&Report<'a>> = self.aimed();
        let Some(Col::Place(i)) = self.column() else {
            let projects: Vec<&'a Project> = aimed.into_iter().map(Report::project).collect();
            return if projects.is_empty() { Action::None } else { self.start(Errand { projects, want }) };
        };
        // those with a remote there, and what it is called: a sync names one remote for all it is of
        let place: &Place = &self.survey.places[i];
        let there: Vec<(&'a Project, String)> =
            aimed.into_iter().filter_map(|report| Some((report.project(), report.remotes_in(place).next()?.name.clone()))).collect();
        let Some(remote) = there.first().map(|(_, name)| name.clone()) else {
            self.toast.info("no remote of the project there");
            return Action::None;
        };
        if there.iter().any(|(_, name)| *name != remote) {
            self.toast.warn("the remotes there are not called the same in the projects marked: one at a time");
            return Action::None;
        }
        let projects: Vec<&'a Project> = there.into_iter().map(|(project, _)| project).collect();
        self.start(Errand { projects, want: Want { remote: Some(remote), ..want } })
    }

    /// Every project listed as `want` has it.
    fn sync_listed(&mut self, want: Want) -> Action<'a> {
        let projects: Vec<&'a Project> = self.rows.iter().filter_map(|row| self.report(row)).map(Report::project).collect();
        self.start(Errand { projects, want })
    }

    /// The report of the project called `name`.
    fn report_of(&self, name: &str) -> Option<&Report<'a>> {
        self.survey.reports.iter().find(|report| report.project().name == name)
    }

    /// A sync is asked for: first the fetch that tells what there is to do.
    fn start(&mut self, mut errand: Errand<'a>) -> Action<'a> {
        if self.busy() {
            return Action::None;
        }
        errand.projects.retain(|project| self.report_of(&project.name).is_some_and(|report| report.standing().is_some()));
        let jobs: Vec<Job<'a>> = fetches_for(errand.projects.iter().filter_map(|project| self.report_of(&project.name)), &errand.want);
        if jobs.is_empty() {
            self.toast.info("no remote to sync with there");
            return Action::None;
        }
        self.pending = Some(errand);
        Action::Fetch(jobs)
    }

    /// The plans of the projects of `errand` that have anything in them, as the projects stand.
    fn plans(&self, errand: &Errand<'a>) -> Vec<Plan<'a>> {
        let reports = errand.projects.iter().filter_map(|project| self.report_of(&project.name));
        reports.map(|report| plan(report, &errand.want)).filter(|plan| !plan.is_empty()).collect()
    }

    /**
    What `errand` comes to is known: put it to the user. One project
    whose branch has diverged, and nothing said of what to do then, is
    asked about first.
    */
    pub fn propose(&mut self, errand: Errand<'a>) {
        let undecided = |plan: &Plan| plan.left.iter().any(|left| left.why == Why::Diverged);
        let ask: bool = errand.projects.len() == 1 && errand.want.pull && errand.want.resolve.is_none();
        match ask && self.plans(&errand).iter().any(undecided) {
            true => self.dialog = Some(Dialog::Diverged { errand, choice: Diverged::Rebase }),
            false => self.propose_plan(errand),
        }
    }

    fn propose_plan(&mut self, errand: Errand<'a>) {
        let plans: Vec<Plan> = self.plans(&errand);
        if plans.iter().all(|plan| plan.steps.is_empty()) {
            let left: Vec<String> = plans.iter().flat_map(|plan| &plan.left).map(|left| format!("{}: left: {left}", left.project.name)).collect();
            match left.len() {
                0 => self.toast.info("nothing to do: all is level"),
                n => self.toast.warn(format!("nothing to do; {n} left as they are (L: the log says why)")),
            }
            left.into_iter().for_each(|line| self.log.warn(line));
            return;
        }
        self.dialog = Some(Dialog::Plan { errand, plans, scroll: Scroll::new() });
    }

    /* ===== cloning ========================================================= */

    /// The cursor's project, when it is not on this machine: from where the configuration says.
    fn clone_selected(&mut self) -> Action<'a> {
        if self.marks() > 0 {
            let aimed: Vec<&'a Project> = self.aimed().into_iter().filter(|report| missing(report)).map(Report::project).collect();
            return self.clone_those(aimed, "every project marked is on this machine");
        }
        let Some(report) = self.selected() else { return Action::None };
        let project: &'a Project = report.project();
        let why: Option<String> = match (&report.item.checkout, clone_of(project)) {
            (Checkout::Missing, Ok(_)) => None,
            (Checkout::Missing, Err(why)) => Some(format!("{}: not cloned: {why}", project.name)),
            _ => Some(format!("{} is on this machine already", project.name)),
        };
        match why {
            Some(why) => {
                self.toast.info(why);
                Action::None
            }
            None => self.propose_clone(vec![project]),
        }
    }

    /// Every project listed that is not on this machine and can be cloned.
    fn clone_listed(&mut self) -> Action<'a> {
        let listed: Vec<&'a Project> = self.rows.iter().filter_map(|row| self.report(row)).filter(|report| missing(report)).map(Report::project).collect();
        self.clone_those(listed, "every project listed is on this machine")
    }

    /// Of `missing`, which are not on this machine, those that can be cloned; `none` is said when there are none missing.
    fn clone_those(&mut self, missing: Vec<&'a Project>, none: &str) -> Action<'a> {
        let projects: Vec<&'a Project> = missing.iter().copied().filter(|project| clone_of(project).is_ok()).collect();
        if projects.is_empty() {
            self.toast.info(match missing.len() {
                0 => none.to_string(),
                n => format!("{n} not on this machine, and nothing to clone them with (L: the log says why)"),
            });
        }
        for project in missing.iter().filter(|project| !projects.contains(project)) {
            if let Err(why) = clone_of(project) {
                self.log.warn(format!("{}: not cloned: {why}", project.name));
            }
        }
        if projects.is_empty() { Action::None } else { self.propose_clone(projects) }
    }

    fn propose_clone(&mut self, projects: Vec<&'a Project>) -> Action<'a> {
        if !self.busy() {
            self.dialog = Some(Dialog::Clone { projects, scroll: Scroll::new() });
        }
        Action::None
    }

    /// The clone of `projects` begins.
    pub fn begin_clone(&mut self, projects: &[&Project]) {
        self.jobs.retain(|(project, _), _| !projects.iter().any(|asked| asked.name == *project));
        self.begin(false);
        self.cloning = true;
        self.log.info(match projects {
            [one] => format!("cloning {}", one.name),
            many => format!("cloning {} projects", many.len()),
        });
    }

    /// Where the clone of the project of `report` is, if one was asked for and it is not here yet.
    pub fn clone_job(&self, report: &Report) -> Option<&JobState> {
        let from: &String = report.project().urls.keys().next()?;
        self.job(report, from).filter(|_| matches!(report.item.checkout, Checkout::Missing))
    }

    /// A key while something is put to the user.
    fn dialog_key(&mut self, key: KeyEvent) -> Action<'a> {
        let Some(dialog) = self.dialog.take() else { return Action::None };
        match (dialog, key.code) {
            (_, KeyCode::Esc | KeyCode::Char('n' | 'q')) => self.toast.info("nothing done"),
            (Dialog::Plan { errand, .. }, KeyCode::Enter | KeyCode::Char('y')) => return Action::Sync(errand),
            // with the pushes or without: what is fetched and fast-forwarded stays
            (Dialog::Plan { mut errand, plans, scroll }, KeyCode::Char('p')) if errand.want.pull => {
                errand.want.push = !errand.want.push;
                let other: Vec<Plan> = self.plans(&errand);
                match other.iter().all(|plan| plan.steps.is_empty()) {
                    true => {
                        errand.want.push = !errand.want.push;
                        self.toast.info("there is nothing but pushes to do");
                        self.dialog = Some(Dialog::Plan { errand, plans, scroll });
                    }
                    false => self.dialog = Some(Dialog::Plan { errand, plans: other, scroll: Scroll::new() }),
                }
            }
            (Dialog::Plan { errand, plans, mut scroll }, _) => {
                _ = scroll.key(key);
                self.dialog = Some(Dialog::Plan { errand, plans, scroll });
            }
            (Dialog::Clone { projects, .. }, KeyCode::Enter | KeyCode::Char('y')) => return Action::Clone(projects),
            (Dialog::Clone { projects, mut scroll }, _) => {
                _ = scroll.key(key);
                self.dialog = Some(Dialog::Clone { projects, scroll });
            }
            (Dialog::Diverged { mut errand, choice }, KeyCode::Enter) => {
                errand.want.resolve = choice.resolve();
                self.propose_plan(errand);
            }
            (Dialog::Diverged { errand, choice }, code) => {
                let by: isize = match code {
                    KeyCode::Up | KeyCode::Char('k') => -1,
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => 1,
                    _ => 0,
                };
                self.dialog = Some(Dialog::Diverged { errand, choice: choice.step(by) });
            }
        }
        Action::None
    }

    /* ===== changes to the configuration ==================================== */

    /// A key while the groups are up.
    fn groups_key(&mut self, key: KeyEvent) -> Action<'a> {
        let Some(mut list) = self.groups.take() else { return Action::None };
        let names: Vec<(String, usize)> = self.group_names();
        let at: usize = list.on.as_ref().and_then(|on| names.iter().position(|(name, _)| name == on)).unwrap_or(0);
        let mut action: Action<'a> = Action::None;

        if let Some((old, mut editor)) = list.naming.take() {
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let new: String = editor.take().trim().to_string();
                    let change: Option<Change> = match old {
                        _ if new.is_empty() => None,
                        Some(old) if old == new => None,
                        Some(old) => Some(Change::RenameGroup { old, new: new.clone() }),
                        None => Some(Change::AddGroup(new.clone())),
                    };
                    if let Some(change) = change {
                        list.on = Some(new);
                        action = self.edit(change);
                    }
                }
                _ => {
                    _ = editor.handle_key(key);
                    list.naming = Some((old, editor));
                }
            }
            self.groups = Some(list);
            return action;
        }

        let step = |by: isize| names.get(at.saturating_add_signed(by).min(names.len().saturating_sub(1))).map(|(name, _)| name.clone());
        // with Ctrl the group goes where the cursor would
        let carried: bool = key.modifiers == KeyModifiers::CONTROL;
        match (key.code, names.get(at)) {
            (KeyCode::Up | KeyCode::Down, Some((name, _))) if carried => {
                let before: bool = key.code == KeyCode::Up;
                let other: Option<&(String, usize)> = if before { at.checked_sub(1).and_then(|i| names.get(i)) } else { names.get(at + 1) };
                if let Some((other, _)) = other {
                    list.on = Some(name.clone());
                    let order: Vec<String> = names.iter().map(|(name, _)| name.clone()).collect();
                    action = self.edit(Change::MoveGroup { name: name.clone(), other: other.clone(), before, order });
                }
            }
            // Shift is how a capital is typed; any other chord is nothing here
            _ if !(key.modifiers - KeyModifiers::SHIFT).is_empty() => {}
            (KeyCode::Esc | KeyCode::Char('q' | 'G'), _) => return Action::None,
            (KeyCode::Up | KeyCode::Char('k'), _) => list.on = step(-1),
            (KeyCode::Down | KeyCode::Char('j'), _) => list.on = step(1),
            (KeyCode::Char('n'), _) => list.naming = Some((None, LineEditor::default())),
            (KeyCode::Char('r') | KeyCode::Enter, Some((name, _))) => list.naming = Some((Some(name.clone()), LineEditor::new(name.as_str()))),
            (KeyCode::Char('x') | KeyCode::Delete, Some((name, 0))) => action = self.edit(Change::RemoveGroup(name.clone())),
            (KeyCode::Char('x') | KeyCode::Delete, Some((name, _))) => self.toast.info(format!("{name} has projects: only an empty group is removed")),
            _ => {}
        }
        self.groups = Some(list);
        action
    }

    /// Put the cursor's project up to be changed.
    fn edit_selected(&mut self) {
        let Some(report) = self.selected() else { return };
        let project: &Project = report.project();
        // what its repository has, or without one what it would be cloned with
        let remotes: Vec<(String, String)> = match &report.item.checkout {
            Checkout::Ready { remotes, .. } => remotes.iter().map(|remote| (remote.name.clone(), remote.url.clone())).collect(),
            _ => project.urls.iter().map(|(name, url)| (name.clone(), url.clone())).collect(),
        };
        // as the file has it: what H and m toggle is not the form's to write
        let mut fields: Vec<Field> = vec![
            Field::text("name", project.name.as_str()),
            Field::text("group", project.group.as_deref().unwrap_or_default()),
            Field::checkbox(HIDDEN_LABEL, project.hidden),
        ];
        for (name, url) in &remotes {
            fields.extend([Field::text("remote", name.as_str()), Field::text("  its url", url.as_str())]);
        }
        fields.extend([Field::text("new remote", ""), Field::text("  its url", "")]);
        let mut form = Form::new(format!("change {}", project.name), fields).min_width(FORM_MIN_W);
        form.set_note(Some(FORM_NOTE.into()));
        self.editing = Some(ProjectForm { project: project.name.clone(), form, group: project.group.clone(), hidden: project.hidden, remotes });
    }

    /// Put the form up that a project is added with: in the group of the cursor's, beside where that is.
    fn add_project(&mut self) {
        let beside: Option<&Project> = self.selected().map(Report::project);
        let group: &str = beside.and_then(|project| project.group.as_deref()).unwrap_or_default();
        let under: Option<String> = beside.and_then(|project| project.path.parent()).map(abbreviate_home);
        let fields: Vec<Field> = vec![
            Field::text("from", ""),
            Field::text("name", ""),
            Field::text("group", group),
            Field::text("clone into", ""),
            Field::checkbox(HIDDEN_LABEL, false),
        ];
        let mut form = Form::new("add a project", fields).min_width(FORM_MIN_W);
        form.set_note(Some(ADD_NOTE.into()));
        self.adding = Some(AddForm { form, under });
    }

    /// A key while a project is being added.
    fn adding_key(&mut self, key: KeyEvent) -> Action<'a> {
        let Some(mut adding) = self.adding.take() else { return Action::None };
        match adding.form.handle_key(key) {
            FormAction::Cancel => self.toast.info("nothing added"),
            FormAction::Submit => match adding.read(self.config) {
                Ok(_) if self.busy() => self.adding = Some(adding),
                Ok(new) => return Action::Edit(Change::AddProject(new)),
                Err((field, why)) => {
                    adding.form.fail(field, why);
                    self.adding = Some(adding);
                }
            },
            _ => self.adding = Some(adding),
        }
        Action::None
    }

    /// A key while a project is up to be changed.
    fn editing_key(&mut self, key: KeyEvent) -> Action<'a> {
        let Some(mut editing) = self.editing.take() else { return Action::None };
        match editing.form.handle_key(key) {
            FormAction::Cancel => self.toast.info("nothing changed"),
            FormAction::Submit => match editing.read(self.config) {
                Ok(edit) if edit.is_empty() => self.toast.info("nothing changed"),
                // it stays up while it cannot be done, so that what was typed is not lost
                Ok(_) if self.busy() => self.editing = Some(editing),
                Ok(edit) => return Action::Edit(Change::Project(edit)),
                Err((field, why)) => {
                    editing.form.fail(field, why);
                    self.editing = Some(editing);
                }
            },
            _ => self.editing = Some(editing),
        }
        Action::None
    }

    /**
    Move the cursor's project a place up or down in the configuration:
    to the other side of the project listed above it or below it. Not
    past a heading, since a group is not left by being moved.
    */
    fn move_selected(&mut self, up: bool) -> Action<'a> {
        if self.sort.is_some() {
            self.toast.info("sorted by a column: S lists in the order of the configuration, which is what a move changes");
            return Action::None;
        }
        let (Some(at), Some(report)) = (self.grid.cursor.selected(), self.selected()) else { return Action::None };
        let name: String = report.project().name.clone();
        let beside: Option<&Row> = if up { at.checked_sub(1).and_then(|i| self.rows.get(i)) } else { self.rows.get(at + 1) };
        let Some(other) = beside.and_then(|row| self.report(row)).map(|report| report.project().name.clone()) else {
            self.toast.info(format!("{name} is the {} there", if up { "first" } else { "last" }));
            return Action::None;
        };
        self.edit(Change::MoveProject { name, other, before: up })
    }

    /// A change to the configuration files, unless something is under way that was begun with them as they are.
    fn edit(&mut self, change: Change) -> Action<'a> {
        match self.busy() {
            true => Action::None,
            false => Action::Edit(change),
        }
    }

    /// A change was made, or could not be: say which.
    pub fn edited(&mut self, change: &Change, made: Result<()>) {
        match made {
            Ok(()) => {
                if let Change::Project(ProjectEdit { project, rename: Some(new), .. }) = change {
                    self.follow = Some(new.clone());
                    if self.marked.remove(project) {
                        self.marked.insert(new.clone());
                    }
                }
                if let Change::AddProject(Addition { name: Some(name), .. }) = change {
                    self.follow = Some(name.clone());
                }
                self.toast.info(change.done());
                self.log.info(format!("configuration: {}", change.done()));
            }
            Err(e) => {
                self.toast.error("the configuration was not changed (L: the log says why)");
                self.log.error(format!("configuration not changed: {e:#}"));
            }
        }
        self.arrange();
    }

    /* ===== toggles ========================================================= */

    /// Say what could not be written down, where it will be seen.
    fn not_kept(&mut self, error: Error) -> Action<'a> {
        self.log.error(format!("not written down: {error:#}"));
        self.toast.error("that could not be written down (L: the log says why)");
        Action::None
    }

    /// Hold the cursor's project, or let it go: written to the state file, not the configuration.
    fn toggle_hold(&mut self) -> Action<'a> {
        if self.busy() {
            return Action::None;
        }
        let projects: Vec<&'a Project> = self.aimed().into_iter().map(Report::project).collect();
        if projects.is_empty() {
            return Action::None;
        }
        // of several, all are held unless all are already
        let hold: bool = !projects.iter().all(|project| project.hold);
        for project in &projects {
            if let Err(e) = self.state.set_hold(&project.name, hold) {
                return self.not_kept(e);
            }
        }
        let whose: String = match projects.as_slice() {
            [one] => one.name.clone(),
            many => format!("{} projects", many.len()),
        };
        self.toast.info(match hold {
            true => format!("{whose}: held, and not pushed when everything is"),
            false => format!("{whose}: no longer held"),
        });
        Action::Reconfigure
    }

    /// The next role for the remote under the cursor: sync, mirror, ignore, and round.
    fn next_role(&mut self) -> Action<'a> {
        if self.busy() {
            return Action::None;
        }
        let Some(Some(remote)) = self.remote_at_cursor() else {
            self.toast.info("on a host's column, m gives the remote there another role");
            return Action::None;
        };
        let Some(report) = self.selected() else { return Action::None };
        let (project, name): (&Project, String) = (report.project(), remote.name.clone());
        let role: Role = match remote.role {
            Role::Sync => Role::Mirror,
            Role::Mirror => Role::Ignore,
            Role::Ignore => Role::Sync,
        };
        // the role the configuration gives it is not written down as another
        let names: Vec<&str> = report.item.checkout.remotes().iter().map(|remote| remote.name.as_str()).collect();
        let upstream: Option<&str> = report.head().and_then(|head| head.upstream.as_deref());
        let configured: Option<Role> = self.base.project(&project.name).map(|base| role_of(base, &name, upstream, &names));
        if let Err(e) = self.state.set_role(&project.name, &name, (configured != Some(role)).then_some(role)) {
            return self.not_kept(e);
        }
        self.toast.info(format!("{}/{name}: {role}", project.name));
        Action::Reconfigure
    }

    /// Whether the project has work, and every remote it is synced with was passed over as offline.
    fn stranded(&self, report: &Report) -> bool {
        let mut synced = report.item.checkout.remotes().iter().filter(|remote| remote.role == Role::Sync).peekable();
        report.needs_attention()
            && synced.peek().is_some()
            && synced.all(|remote| self.job(report, &remote.name) == Some(&JobState::Skipped(Skip::Offline)))
    }

    /// Where the fetch of `remote` of the project of `report` is, if one was asked for.
    pub fn job(&self, report: &Report, remote: &str) -> Option<&JobState> {
        self.jobs.get(&(report.project().name.clone(), remote.to_string()))
    }

    /// What the last fetch found of the hosts in `place`: the worst of it.
    pub fn place_state(&self, place: &Place) -> Option<&HostState> {
        let rank = |state: &HostState| match state {
            HostState::Up => 0,
            HostState::Probing => 1,
            HostState::Asking => 2,
            HostState::Locked(_) => 3,
            HostState::Offline(_) => 4,
        };
        let here = |host: &str| match place {
            Place::Host(label) => self.config.label_of(host) == Some(label.as_str()),
            Place::Unlisted(name) => name == host,
            Place::Local => false,
        };
        self.hosts.iter().filter(|(host, _)| here(host)).map(|(_, state)| state).max_by_key(|state| rank(state))
    }

    /**
    When `remote` of the project of `report` was last fetched: by this
    app, or by the last fetch anybody ran in the repository if that was
    from it.
    */
    pub fn fetched_of(&self, report: &Report, remote: &str) -> Option<SystemTime> {
        let here: Option<SystemTime> = self.state.fetched(&report.project().name, remote);
        let last: Option<SystemTime> =
            report.standing().filter(|status| status.fetched_from.iter().any(|from| from == remote)).and_then(|status| status.fetched);
        here.max(last)
    }

    /**
    How old what is shown of the project is: the oldest fetch among the
    remotes it is synced with (among all, when it is synced with none).
    None without remotes; a remote never fetched is older than any time.
    */
    pub fn oldest_fetch(&self, report: &Report) -> Option<Option<SystemTime>> {
        let remotes = report.item.checkout.remotes();
        let synced: Vec<_> = remotes.iter().filter(|remote| remote.role == Role::Sync).collect();
        let counted: Vec<_> = if synced.is_empty() { remotes.iter().collect() } else { synced };
        counted.iter().map(|remote| self.fetched_of(report, &remote.name)).min()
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
            // with the log open, a page is the log's
            KeyCode::PageUp | KeyCode::PageDown if self.log_open => _ = self.log_scroll.key(key),
            _ => {
                let rows: &[Row] = &self.rows;
                _ = self.grid.cursor.nav(len).selectable(|i| matches!(rows.get(i), Some(Row::Project(_)))).key(key);
            }
        }
    }
}

impl ProjectForm {
    /// What the form changes, or the field that cannot be as it is and why.
    fn read(&self, config: &Config) -> Result<ProjectEdit, (usize, String)> {
        let text = |field: usize| self.form.text(field).trim().to_string();
        let name: String = text(NAME_FIELD);
        if name.is_empty() {
            return Err((NAME_FIELD, "a project needs a name".to_string()));
        }
        if name != self.project && config.project(&name).is_some() {
            return Err((NAME_FIELD, format!("there is a project {name} already")));
        }
        let group: Option<String> = Some(text(GROUP_FIELD)).filter(|group| !group.is_empty());

        // the remotes there are, then the one that may be added: without a name it is removed, or not added
        let mut now: Vec<RemoteEdit> = Vec::new();
        for (i, was) in self.remotes.iter().map(Some).chain([None]).enumerate() {
            let (name_field, url_field): (usize, usize) = (REMOTE_FIELDS + 2 * i, REMOTE_FIELDS + 2 * i + 1);
            let (name, url): (String, String) = (text(name_field), text(url_field));
            match (name.is_empty(), url.is_empty(), was) {
                (true, false, None) => return Err((name_field, "the new remote needs a name".to_string())),
                (true, _, _) => continue,
                (false, true, _) => return Err((url_field, format!("{name} needs a URL"))),
                (false, false, _) if now.iter().any(|other| other.name == name) => return Err((name_field, format!("two remotes cannot both be called {name}"))),
                (false, false, _) => now.push(RemoteEdit { was: was.cloned(), name, url }),
            }
        }
        let same = |edit: &RemoteEdit| edit.was.as_ref().is_some_and(|(name, url)| *name == edit.name && *url == edit.url);
        let remotes: Option<RemoteEdits> = (now.len() != self.remotes.len() || !now.iter().all(same))
            .then(|| RemoteEdits { before: self.remotes.iter().map(|(name, _)| name.clone()).collect(), now });
        if let Some(Err(e)) = remotes.as_ref().map(RemoteEdits::steps) {
            return Err((REMOTE_FIELDS, e.to_string()));
        }
        let hidden: bool = self.form.checked(HIDDEN_FIELD);
        Ok(ProjectEdit {
            rename: (name != self.project).then_some(name),
            group: (group != self.group).then_some(group),
            hidden: (hidden != self.hidden).then_some(hidden),
            remotes,
            project: self.project.clone(),
        })
    }
}

impl AddForm {
    /**
    What the form adds, or the field that cannot be as it is and why. A
    name or a path left empty is filled in from where the project is
    from, and shown before it is taken: Enter once more takes it.
    */
    fn read(&mut self, config: &Config) -> Result<Addition, (usize, String)> {
        let text = |form: &Form, field: usize| form.text(field).trim().to_string();
        let from: String = text(&self.form, FROM_FIELD);
        if from.is_empty() {
            return Err((FROM_FIELD, "a directory, or the URL of a repository".to_string()));
        }
        let mut new = Addition { from, hidden: self.form.checked(NEW_HIDDEN_FIELD), ..Addition::default() };
        let cloned: bool = new.is_url();
        let mut filled: Option<usize> = None;

        let mut name: String = text(&self.form, NEW_NAME_FIELD);
        if name.is_empty() {
            // the last of the path, of a directory as of a URL
            name = RemoteUrl::parse(&new.from).name().to_string();
            if name.is_empty() || name == "." || name == ".." {
                return Err((NEW_NAME_FIELD, "what is it to be called?".to_string()));
            }
            self.form.editor_mut(NEW_NAME_FIELD).set_text(name.as_str());
            filled = Some(NEW_NAME_FIELD);
        }
        if config.project(&name).is_some() {
            return Err((NEW_NAME_FIELD, format!("there is a project {name} already")));
        }
        let mut into: String = text(&self.form, INTO_FIELD);
        if cloned && into.is_empty() {
            let Some(under) = &self.under else { return Err((INTO_FIELD, "where is it to be cloned into?".to_string())) };
            into = format!("{}/{name}", under.trim_end_matches('/'));
            self.form.editor_mut(INTO_FIELD).set_text(into.as_str());
            filled = Some(INTO_FIELD);
        }
        if let Some(field) = filled {
            return Err((field, FILLED_IN.to_string()));
        }
        new.name = Some(name);
        new.group = Some(text(&self.form, NEW_GROUP_FIELD)).filter(|group| !group.is_empty());
        new.path = cloned.then_some(into);
        Ok(new)
    }
}

/// Whether the project of `report` is wanted on this machine and not on it.
fn missing(report: &Report) -> bool {
    matches!(report.item.checkout, Checkout::Missing) && !report.project().skip
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::fake;

    fn press<'a>(app: &mut App<'a>, code: KeyCode) -> Action<'a> {
        app.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// A key with Ctrl held: what the cursor is on goes where the cursor would.
    fn carry<'a>(app: &mut App<'a>, code: KeyCode) -> Action<'a> {
        app.key(KeyEvent::new(code, KeyModifiers::CONTROL))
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
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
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
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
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
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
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
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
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
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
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
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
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
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::End);
        for _ in 0..5 {
            _ = press(&mut app, KeyCode::Right);
        }
        assert_eq!((on(&app), app.column()), ("epsilon", Some(Col::Place(1))));
        assert_eq!(press(&mut app, KeyCode::Char('r')), Action::Reread);
        app.reading = true;

        // a project fewer above the cursor
        let mut survey = fake::survey(&config);
        survey.reports.remove(1);
        app.replace(survey);
        assert!(!app.reading);
        assert_eq!((on(&app), app.column()), ("epsilon", Some(Col::Place(1))));
        assert_eq!(listed(&app), ["gamma", "[tools]", "beta", "[libs]", "epsilon"]);
    }

    #[test]
    fn a_host_only_hidden_projects_are_on_has_a_column_when_they_are_listed() {
        let config = fake::config();
        let state = State::default();
        let mut survey = fake::survey(&config);
        let Checkout::Ready { remotes, .. } = &mut survey.reports[3].item.checkout else { panic!("not cloned") };
        remotes[0].place = Place::Unlisted("example.net".to_string());
        let mut app = App::new(&config, survey, &state);
        let titles = |app: &App| app.survey.places.iter().map(|place| place.label().to_string()).collect::<Vec<_>>();
        assert_eq!(titles(&app), ["forge", "work"]);

        // sorted by the last column, which stays the last as one comes in before it
        _ = press(&mut app, KeyCode::Left);
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!((app.column(), app.sort.map(|sort| sort.column)), (Some(Col::Commit), Some(6)));
        _ = press(&mut app, KeyCode::Char('a'));
        assert_eq!(titles(&app), ["forge", "work", "example.net"]);
        assert_eq!((app.column(), app.sort.map(|sort| sort.column)), (Some(Col::Commit), Some(7)));

        // the cursor and the sort on the column that goes: on none after
        _ = press(&mut app, KeyCode::Left);
        _ = press(&mut app, KeyCode::Left);
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!((app.column(), app.sort.map(|sort| sort.column)), (Some(Col::Place(2)), Some(5)));
        _ = press(&mut app, KeyCode::Char('a'));
        assert_eq!(titles(&app), ["forge", "work"]);
        assert_eq!((app.column(), app.sort), (None, None));
    }

    fn jobs_of(action: Action) -> Vec<String> {
        match action {
            Action::Fetch(jobs) => jobs.iter().map(|job| format!("{}/{}", job.project.name, job.remote)).collect(),
            other => panic!("no fetch: {other:?}"),
        }
    }

    fn job_event(project: &'static str, remote: &str, state: JobState) -> Event<'static> {
        Event::Job { project, remote: remote.to_string(), kind: Kind::Fetch, state }
    }

    #[test]
    fn what_a_fetch_is_of() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(jobs_of(press(&mut app, KeyCode::Char('f'))), ["alpha/origin", "alpha/backup"]);
        // on a host's column: the remote there
        for _ in 0..5 {
            _ = press(&mut app, KeyCode::Right);
        }
        assert_eq!(jobs_of(press(&mut app, KeyCode::Char('f'))), ["alpha/backup"]);
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('f')), Action::None, "beta has nothing on work");
        _ = press(&mut app, KeyCode::End);
        assert_eq!(press(&mut app, KeyCode::Char('f')), Action::None, "epsilon is not cloned");

        // everything listed, and only that
        assert_eq!(jobs_of(press(&mut app, KeyCode::Char('F'))), ["gamma/origin", "alpha/origin", "alpha/backup", "beta/origin"]);
        _ = press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "beta");
        _ = press(&mut app, KeyCode::Enter);
        assert_eq!(jobs_of(press(&mut app, KeyCode::Char('F'))), ["beta/origin"]);
    }

    #[test]
    fn a_fetch_as_it_goes_and_how_it_went() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let jobs: Vec<Job> = match press(&mut app, KeyCode::Char('F')) {
            Action::Fetch(jobs) => jobs,
            other => panic!("no fetch: {other:?}"),
        };
        assert_eq!(press(&mut app, KeyCode::Char('X')), Action::None, "nothing to call off yet");
        app.begin_sweep(&jobs);
        assert!(app.sweeping && app.tally.jobs == 4);
        assert_eq!(press(&mut app, KeyCode::Char('F')), Action::None, "one at a time");
        assert_eq!(press(&mut app, KeyCode::Char('X')), Action::Stop);

        let (forge, work) = (Place::Host("forge".to_string()), Place::Host("work".to_string()));
        app.sweep_event(Event::Host { host: "example.com".to_string(), state: HostState::Up });
        app.sweep_event(Event::Host { host: "git.example.org".to_string(), state: HostState::Offline("no answer".to_string()) });
        assert_eq!(app.place_state(&forge), Some(&HostState::Up));
        assert_eq!(app.place_state(&work), Some(&HostState::Offline("no answer".to_string())));

        app.sweep_event(job_event("alpha", "origin", JobState::Running));
        let alpha = &app.survey.reports[1];
        assert_eq!(app.job(alpha, "origin"), Some(&JobState::Running));
        app.sweep_event(job_event("alpha", "origin", JobState::Done("main".to_string())));
        app.sweep_event(job_event("beta", "origin", JobState::Failed("bad object".to_string())));
        for project in ["gamma", "alpha"] {
            let remote: &str = if project == "gamma" { "origin" } else { "backup" };
            app.sweep_event(job_event(project, remote, JobState::Skipped(Skip::Offline)));
        }
        assert_eq!(app.tally, Tally { jobs: 4, fetched: 1, failed: 1, skipped: 2, ..Tally::default() });
        assert_eq!(app.tally.ended(), 4);

        app.sweep_event(Event::Finished);
        assert!(!app.sweeping);
        // gamma is behind, and the only remote it is synced with was not reached
        let word: &str = app.toast.get().unwrap().1;
        assert_eq!(word, "1 fetched, 1 failed, 2 passed over; 1 with work only a host that is offline would get; called off");
        let logged: Vec<String> = app.log.with(|entries| entries.iter().map(|entry| entry.msg.clone()).collect());
        assert_eq!(logged[0], "fetching 4 remotes");
        assert!(logged.contains(&"git.example.org: offline (no answer)".to_string()), "{logged:#?}");
        assert!(logged.contains(&"beta/origin: fetch failed: bad object".to_string()));
    }

    #[test]
    fn a_project_read_after_its_fetch_takes_the_place_of_what_was_known() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::Char('!'));
        assert_eq!(listed(&app), ["gamma", "[tools]", "beta"]);
        // delta's report is one of a project in sync: as if beta had turned out to be
        let mut fresh = fake::survey(&config).reports.remove(3);
        fresh.item.project = config.project("beta").unwrap();
        app.sweep_event(Event::Read(Box::new(fresh)));
        assert_eq!(listed(&app), ["gamma"]);
    }

    #[test]
    fn how_old_what_is_shown_is() {
        let config = fake::config();
        let state = State::default();
        let app = App::new(&config, fake::survey(&config), &state);
        let hour_ago = fake::now() - Duration::from_secs(3600);
        let (alpha, epsilon) = (&app.survey.reports[1], &app.survey.reports[4]);
        assert_eq!(app.fetched_of(alpha, "origin"), Some(hour_ago), "by the repository's last fetch");
        // a fetch of this app's own since
        state.record_fetch("alpha", "origin", fake::now());
        assert_eq!(app.fetched_of(alpha, "origin"), Some(fake::now()));
        assert_eq!(app.fetched_of(alpha, "backup"), Some(hour_ago));
        assert_eq!(app.oldest_fetch(alpha), Some(Some(fake::now())), "of what it is synced with: the mirror does not count");
        assert_eq!(app.oldest_fetch(epsilon), None);
    }

    #[test]
    fn what_ssh_asks_is_answered_or_declined() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let question = || Question { prompt: "Enter passphrase for key 'k':".to_string(), secret: true, notice: false };
        let ask = |app: &mut App| {
            let (reply, answer) = std::sync::mpsc::channel();
            app.ask(Asked { question: question(), reply });
            answer
        };

        let answer = ask(&mut app);
        assert!(app.answer.is_secret() && !app.asked_again);
        type_in(&mut app, "qf");
        assert!(app.filter.text().is_empty() && app.asked.is_some(), "the keys are the answer's, `q` too");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(answer.recv().unwrap().as_deref(), Some("qf"));
        assert!(app.asked.is_none() && app.answer.is_empty());

        // the same again: that was not it
        let answer = ask(&mut app);
        assert!(app.asked_again);
        type_in(&mut app, "x");
        _ = press(&mut app, KeyCode::Esc);
        assert_eq!(answer.recv().unwrap(), None);
        assert!(app.answer.is_empty(), "what was typed is not kept");

        // quit with a question up: whoever asked gets no answer
        let answer = ask(&mut app);
        assert_eq!(app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::Quit);
        app.asked = None;
        assert!(answer.recv().is_err());
    }

    /// Press `key`, which asks for a sync: the fetch it begins with, run to its end with nothing new found.
    fn fetched_for<'a>(app: &mut App<'a>, key: char) -> Vec<String> {
        let jobs: Vec<Job> = match press(app, KeyCode::Char(key)) {
            Action::Fetch(jobs) => jobs,
            other => panic!("no fetch first: {other:?}"),
        };
        app.begin_sweep(&jobs);
        app.sweep_event(Event::Finished);
        jobs.iter().map(|job| format!("{}/{}", job.project.name, job.remote)).collect()
    }

    /// The plan that is up, in words: what is done, and how many things are left.
    fn plan_up(app: &App) -> (Vec<String>, usize) {
        let Some(Dialog::Plan { plans, .. }) = &app.dialog else { panic!("no plan: {:?}", app.dialog) };
        let steps = plans.iter().flat_map(|plan| &plan.steps).map(|step| format!("{}: {step}", step.project.name)).collect();
        (steps, plans.iter().map(|plan| plan.left.len()).sum())
    }

    #[test]
    fn a_sync_fetches_then_shows_its_plan_and_goes_when_that_is_agreed_to() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        // what is synced with, of what is listed and cloned: no mirror, nothing hidden
        assert_eq!(fetched_for(&mut app, 'Y'), ["gamma/origin", "alpha/origin", "beta/origin"]);
        let both = ["gamma: master: fast-forward 4 from origin", "beta: main: push 1 to origin"].map(String::from);
        assert_eq!(plan_up(&app), (both.to_vec(), 1), "and gamma's other branch has diverged");
        assert_eq!(app.dialog.as_ref().map(Dialog::steps), Some(2));

        // the keys are the plan's: without the pushes, and with them again
        assert_eq!(press(&mut app, KeyCode::Char('p')), Action::None);
        assert_eq!(plan_up(&app).0, ["gamma: master: fast-forward 4 from origin"]);
        _ = press(&mut app, KeyCode::Char('p'));
        assert_eq!(plan_up(&app).0, both);
        assert_eq!(press(&mut app, KeyCode::Char('F')), Action::None);
        assert!(app.dialog.is_some());

        let Action::Sync(errand) = press(&mut app, KeyCode::Enter) else { panic!("no go") };
        let names: Vec<&str> = errand.projects.iter().map(|project| project.name.as_str()).collect();
        assert_eq!((names, &errand.want), (vec!["gamma", "alpha", "beta"], &Want::SYNC));
        assert!(app.dialog.is_none());

        app.begin_sync(&errand);
        assert!(app.sweeping && app.syncing);
        assert_eq!(press(&mut app, KeyCode::Char('H')), Action::None, "nothing is toggled under a sync");
        app.sweep_event(Event::Did { project: "gamma", what: "master: fast-forwarded 4 from origin".to_string(), failed: None });
        let push = |state: JobState| Event::Job { project: "beta", remote: "origin".to_string(), kind: Kind::Push, state };
        app.sweep_event(push(JobState::Queued));
        assert_eq!((app.tally.jobs, app.tally.ended()), (1, 0));
        app.sweep_event(push(JobState::Done("main".to_string())));
        let left = plan(&app.survey.reports[0], &Want::SYNC).left.remove(0);
        app.sweep_event(Event::Left(left));
        app.sweep_event(Event::Finished);
        assert!(!app.sweeping && !app.syncing && app.dialog.is_none());
        assert_eq!(app.toast.get().unwrap().1, "1 updated here, 1 pushed, 1 left as they are");
        let logged: Vec<String> = app.log.with(|entries| entries.iter().map(|entry| entry.msg.clone()).collect());
        for line in ["syncing 3 projects", "beta/origin: pushed main", "gamma: left: topic on origin: diverged, and not checked out"] {
            assert!(logged.contains(&line.to_string()), "{line}: {logged:#?}");
        }
    }

    #[test]
    fn a_push_goes_everywhere_or_to_the_remote_under_the_cursor() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(fetched_for(&mut app, 'p'), ["alpha/origin", "alpha/backup"]);
        assert_eq!(plan_up(&app), (vec!["alpha: main: push 3 to backup".to_string()], 0));
        assert_eq!(press(&mut app, KeyCode::Char('p')), Action::None, "a push has no pushes to leave out");
        assert_eq!(plan_up(&app).0.len(), 1);
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.dialog.is_none());

        // on a host's column: the remote there, and no other
        for _ in 0..4 {
            _ = press(&mut app, KeyCode::Right);
        }
        assert_eq!(fetched_for(&mut app, 'y'), ["alpha/origin"]);
        assert!(app.dialog.is_none());
        assert_eq!(app.toast.get().unwrap().1, "nothing to do: all is level");
        _ = press(&mut app, KeyCode::Right);
        assert_eq!(fetched_for(&mut app, 'y'), ["alpha/backup"]);
        let Some(Dialog::Plan { errand, .. }) = &app.dialog else { panic!("no plan") };
        assert_eq!(errand.want, Want { remote: Some("backup".to_string()), held: true, ..Want::SYNC });
        assert_eq!(plan_up(&app).0, ["alpha: main: push 3 to backup"]);
        _ = press(&mut app, KeyCode::Char('n'));

        // nothing of the project there
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('y')), Action::None);
        assert_eq!(app.toast.get().unwrap().1, "no remote of the project there");
        // everything listed, everywhere
        assert_eq!(fetched_for(&mut app, 'P'), ["gamma/origin", "alpha/origin", "alpha/backup", "beta/origin"]);
        assert_eq!(plan_up(&app), (vec!["alpha: main: push 3 to backup".to_string(), "beta: main: push 1 to origin".to_string()], 1));
    }

    #[test]
    fn a_sync_whose_fetch_was_called_off_goes_no_further() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let Action::Fetch(jobs) = press(&mut app, KeyCode::Char('Y')) else { panic!("no fetch") };
        app.begin_sweep(&jobs);
        assert_eq!(press(&mut app, KeyCode::Char('Y')), Action::None, "one thing at a time");
        assert_eq!(press(&mut app, KeyCode::Char('X')), Action::Stop);
        app.sweep_event(Event::Finished);
        assert!(app.dialog.is_none());
        assert!(app.toast.get().unwrap().1.ends_with("; called off"));
        // and the next fetch is only a fetch
        let Action::Fetch(jobs) = press(&mut app, KeyCode::Char('F')) else { panic!("no fetch") };
        app.begin_sweep(&jobs);
        app.sweep_event(Event::Finished);
        assert!(app.dialog.is_none());
    }

    #[test]
    fn a_branch_that_has_diverged_is_asked_about_and_left_unless_told() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::diverged(&config), &state);
        assert_eq!(fetched_for(&mut app, 'y'), ["gamma/origin"]);
        assert!(matches!(app.dialog, Some(Dialog::Diverged { choice: Diverged::Rebase, .. })), "{:?}", app.dialog);
        _ = press(&mut app, KeyCode::Up);
        assert!(matches!(app.dialog, Some(Dialog::Diverged { choice: Diverged::Leave, .. })));
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(plan_up(&app), (vec!["gamma: main: rebase onto origin/main".to_string(), "gamma: main: push 2 to origin".to_string()], 0));
        let Action::Sync(errand) = press(&mut app, KeyCode::Char('y')) else { panic!("no go") };
        assert_eq!(errand.want.resolve, Some(Resolve::Rebase));

        // left as it is: nothing to do, and the log says what was left
        _ = fetched_for(&mut app, 'y');
        _ = press(&mut app, KeyCode::Up);
        _ = press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        assert_eq!(app.toast.get().unwrap().1, "nothing to do; 1 left as they are (L: the log says why)");
        let last: String = app.log.with(|entries| entries.back().unwrap().msg.clone());
        assert_eq!(last, "gamma: left: main on origin: diverged: a rebase or a merge is yours to choose");

        // many at once: nobody is asked, and it is left
        _ = fetched_for(&mut app, 'Y');
        assert_eq!(plan_up(&app), (vec!["beta: main: push 1 to origin".to_string()], 1));
    }

    #[test]
    fn what_is_toggled_goes_to_the_state_and_the_configuration_is_read_again() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        assert_eq!(press(&mut app, KeyCode::Char('H')), Action::Reconfigure);
        assert_eq!((state.hold("gamma"), state.hold("alpha")), (Some(true), None));
        assert_eq!(app.toast.get().unwrap().1, "gamma: held, and not pushed when everything is");

        assert_eq!(press(&mut app, KeyCode::Char('m')), Action::None, "off a host's column there is no remote to mean");
        _ = press(&mut app, KeyCode::Down);
        for _ in 0..5 {
            _ = press(&mut app, KeyCode::Right);
        }
        assert_eq!(press(&mut app, KeyCode::Char('m')), Action::Reconfigure);
        assert_eq!(state.role("alpha", "backup"), Some(Role::Ignore), "a mirror, then ignored");
        assert_eq!(app.toast.get().unwrap().1, "alpha/backup: ignore");

        // round to what the configuration makes of it: that is not written down as a role given here
        let Checkout::Ready { remotes, .. } = &mut app.survey.reports[1].item.checkout else { panic!("not cloned") };
        remotes[1].role = Role::Sync;
        assert_eq!(press(&mut app, KeyCode::Char('m')), Action::Reconfigure);
        assert_eq!(state.role("alpha", "backup"), None);
    }

    #[test]
    fn a_project_that_is_not_here_is_cloned_when_that_is_agreed_to() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        assert_eq!(press(&mut app, KeyCode::Char('c')), Action::None);
        assert_eq!(app.toast.get().unwrap().1, "gamma is on this machine already");
        assert!(app.dialog.is_none());

        _ = press(&mut app, KeyCode::End);
        assert_eq!(press(&mut app, KeyCode::Char('c')), Action::None, "asked first");
        assert!(matches!(&app.dialog, Some(Dialog::Clone { projects, .. }) if projects.len() == 1), "{:?}", app.dialog);
        _ = press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none());
        _ = press(&mut app, KeyCode::Char('C'));
        let Action::Clone(projects) = press(&mut app, KeyCode::Enter) else { panic!("no go") };
        assert_eq!(projects.iter().map(|project| project.name.as_str()).collect::<Vec<_>>(), ["epsilon"]);

        app.begin_clone(&projects);
        assert!(app.sweeping && app.cloning);
        let clone = |state: JobState| Event::Job { project: "epsilon", remote: "origin".to_string(), kind: Kind::Clone, state };
        app.sweep_event(clone(JobState::Queued));
        app.sweep_event(clone(JobState::Running));
        assert_eq!(app.clone_job(&app.survey.reports[4]), Some(&JobState::Running));
        assert_eq!((app.tally.jobs, app.tally.ended()), (1, 0));
        app.sweep_event(clone(JobState::Done(String::new())));
        app.sweep_event(Event::Finished);
        assert!(!app.sweeping && !app.cloning);
        assert_eq!(app.toast.get().unwrap().1, "1 cloned");
        let logged: Vec<String> = app.log.with(|entries| entries.iter().map(|entry| entry.msg.clone()).collect());
        assert_eq!(logged, ["cloning epsilon", "epsilon: cloned from origin", "1 cloned"]);

        // nothing listed that is not here
        _ = press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "tools");
        _ = press(&mut app, KeyCode::Enter);
        assert_eq!(press(&mut app, KeyCode::Char('C')), Action::None);
        assert_eq!(app.toast.get().unwrap().1, "every project listed is on this machine");
    }

    #[test]
    fn what_has_changed_is_listed_for_a_project_that_has_changes() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::Char('t'));
        assert_eq!((on(&app), app.changes.is_some()), ("gamma", false), "clean: nothing to list");

        _ = press(&mut app, KeyCode::Down);
        _ = press(&mut app, KeyCode::Down);
        _ = press(&mut app, KeyCode::Char('t'));
        assert_eq!((on(&app), app.changes.is_some()), ("beta", true));
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert_eq!(on(&app), "beta", "the table does not move under it");
        _ = press(&mut app, KeyCode::Esc);
        assert!(app.changes.is_none());
    }

    #[test]
    fn a_closer_look_is_of_the_work_tree_or_of_the_branch_against_the_remote_under_the_cursor() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        assert_eq!(press(&mut app, KeyCode::Char('D')), Action::None, "gamma is clean");
        assert_eq!(press(&mut app, KeyCode::Char('z')), Action::None, "and has no stash");
        assert_eq!(app.toast.get().unwrap().1, "gamma: nothing is stashed");

        // gamma is behind its remote on the second host
        (0..5).for_each(|_| _ = press(&mut app, KeyCode::Right));
        let Action::Look(look) = press(&mut app, KeyCode::Char('D')) else { panic!("no look: {:?}", app.toast.get()) };
        let What::Sides { branch, against } = &look.what else { panic!("{look:?}") };
        assert_eq!((look.project.name.as_str(), branch.as_str(), against.standing), ("gamma", "master", Standing::Behind(4)));
        // and has no remote on the first
        _ = press(&mut app, KeyCode::Left);
        assert_eq!(press(&mut app, KeyCode::Char('D')), Action::None);

        // off the hosts' columns it is the work tree
        (0..4).for_each(|_| _ = press(&mut app, KeyCode::Left));
        _ = press(&mut app, KeyCode::Down);
        _ = press(&mut app, KeyCode::Down);
        let Action::Look(look) = press(&mut app, KeyCode::Char('D')) else { panic!("no look") };
        assert_eq!((on(&app), look.what), ("beta", What::Tree));
    }

    #[test]
    fn what_is_marked_is_what_a_key_for_one_project_is_about() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        // gamma and alpha: the mark goes on to the next project
        _ = press(&mut app, KeyCode::Char(' '));
        _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!((on(&app), app.marks()), ("beta", 2));
        let Action::Fetch(jobs) = press(&mut app, KeyCode::Char('f')) else { panic!("no fetch") };
        let mut of: Vec<&str> = jobs.iter().map(|job| job.project.name.as_str()).collect();
        of.dedup();
        assert_eq!(of, ["gamma", "alpha"], "not beta, which the cursor is on");

        let Action::Fetch(_) = press(&mut app, KeyCode::Char('p')) else { panic!("no push") };
        let names: Vec<&str> = app.pending.as_ref().unwrap().projects.iter().map(|project| project.name.as_str()).collect();
        assert_eq!(names, ["gamma", "alpha"]);
        app.pending = None;

        // on a host's column: those with a remote there, when it is called the same
        (0..5).for_each(|_| _ = press(&mut app, KeyCode::Right));
        assert_eq!(press(&mut app, KeyCode::Char('y')), Action::None, "gamma's is origin there and alpha's backup");
        assert!(app.toast.get().unwrap().1.contains("not called the same"));

        // space again takes a mark away; backspace takes them all away, and the column
        _ = press(&mut app, KeyCode::Up);
        _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!((on(&app), app.marks()), ("beta", 1));
        _ = press(&mut app, KeyCode::Backspace);
        assert_eq!((app.marks(), app.column()), (0, None));
        let Action::Fetch(jobs) = press(&mut app, KeyCode::Char('f')) else { panic!("no fetch") };
        assert!(jobs.iter().all(|job| job.project.name == "beta"));
    }

    #[test]
    fn the_groups_are_changed_from_their_list() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        assert_eq!(app.group_names(), [("tools".to_string(), 2), ("libs".to_string(), 2)], "the hidden one counted");
        _ = press(&mut app, KeyCode::Char('G'));
        // a new one: n, its name, Enter
        _ = press(&mut app, KeyCode::Char('n'));
        type_in(&mut app, " kit ");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Edit(Change::AddGroup("kit".to_string())));
        // the cursor is on the first: another name for it, and down a place
        _ = press(&mut app, KeyCode::Up);
        _ = press(&mut app, KeyCode::Char('r'));
        type_in(&mut app, "2");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Edit(Change::RenameGroup { old: "tools".to_string(), new: "tools2".to_string() }));
        app.groups.as_mut().unwrap().on = Some("tools".to_string());
        let moved = Change::MoveGroup { name: "tools".to_string(), other: "libs".to_string(), before: false, order: vec!["tools".to_string(), "libs".to_string()] };
        assert_eq!(carry(&mut app, KeyCode::Down), Action::Edit(moved));
        assert_eq!(carry(&mut app, KeyCode::Up), Action::None, "the first goes no further up");
        // only an empty one is removed
        assert_eq!(press(&mut app, KeyCode::Char('x')), Action::None);
        assert!(app.toast.get().unwrap().1.contains("only an empty group"));
        _ = press(&mut app, KeyCode::Esc);
        assert!(app.groups.is_none());
    }

    #[test]
    fn a_project_is_changed_from_its_form() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::Down);
        _ = press(&mut app, KeyCode::Char('e'));
        assert_eq!(on(&app), "alpha");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None, "as it is: nothing to do");
        assert_eq!((app.editing.is_none(), app.toast.get().unwrap().1), (true, "nothing changed"));

        // another name, no group, the second remote away, and a new one without its URL
        _ = press(&mut app, KeyCode::Char('e'));
        type_in(&mut app, "2");
        _ = press(&mut app, KeyCode::Tab);
        (0..5).for_each(|_| _ = press(&mut app, KeyCode::Backspace));
        _ = press(&mut app, KeyCode::Tab);
        _ = press(&mut app, KeyCode::Char(' '));
        (0..3).for_each(|_| _ = press(&mut app, KeyCode::Tab));
        (0..6).for_each(|_| _ = press(&mut app, KeyCode::Backspace));
        (0..2).for_each(|_| _ = press(&mut app, KeyCode::Tab));
        type_in(&mut app, "work");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        // the field that is wrong has the cursor
        assert_eq!(app.editing.as_ref().unwrap().form.error(), Some("work needs a URL"));
        type_in(&mut app, "git@git.example.org:team/alpha.git");
        let Action::Edit(Change::Project(edit)) = press(&mut app, KeyCode::Enter) else { panic!("no change") };
        assert_eq!((edit.project.as_str(), edit.rename.as_deref(), &edit.group), ("alpha", Some("alpha2"), &Some(None)));
        assert_eq!(edit.hidden, Some(true), "the box was ticked");
        let remotes = edit.remotes.unwrap();
        assert_eq!(remotes.before, ["origin", "backup"]);
        let now: Vec<(&str, bool)> = remotes.now.iter().map(|edit| (edit.name.as_str(), edit.was.is_some())).collect();
        assert_eq!(now, [("origin", true), ("work", false)]);

        // a name another project has
        _ = press(&mut app, KeyCode::Char('e'));
        (0..5).for_each(|_| _ = press(&mut app, KeyCode::Backspace));
        type_in(&mut app, "beta");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(app.editing.as_ref().unwrap().form.error(), Some("there is a project beta already"));
        _ = press(&mut app, KeyCode::Esc);
        assert!(app.editing.is_none());
    }

    #[test]
    fn a_project_is_moved_a_place_among_those_listed_with_it() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let moved = |name: &str, other: &str, before: bool| Action::Edit(Change::MoveProject { name: name.to_string(), other: other.to_string(), before });
        // gamma is in no group, and alone there: a heading is not passed
        assert_eq!(carry(&mut app, KeyCode::Down), Action::None);
        assert_eq!(app.toast.get().unwrap().1, "gamma is the last there");
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(on(&app), "alpha");
        assert_eq!(carry(&mut app, KeyCode::Up), Action::None, "the first of its group");
        assert_eq!(carry(&mut app, KeyCode::Down), moved("alpha", "beta", false));
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(carry(&mut app, KeyCode::Up), moved("beta", "alpha", true));

        // sorted by a column, the order shown is not the configuration's
        _ = press(&mut app, KeyCode::Char('s'));
        assert_eq!(carry(&mut app, KeyCode::Up), Action::None);
        assert!(app.toast.get().unwrap().1.contains("sorted by a column"));
    }

    #[test]
    fn a_project_is_added_from_a_form_that_fills_in_what_is_left_empty() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::Down);
        _ = press(&mut app, KeyCode::Char('A'));
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(app.adding.as_ref().unwrap().form.error(), Some("a directory, or the URL of a repository"));

        // a URL: its name and where it goes are filled in, beside the cursor's project and in its group
        type_in(&mut app, "git@example.com:alice/new.git");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        let form = &app.adding.as_ref().unwrap().form;
        assert_eq!((form.text(NEW_NAME_FIELD), form.text(INTO_FIELD), form.error()), ("new", "/nowhere/new", Some(FILLED_IN)));
        let Action::Edit(Change::AddProject(new)) = press(&mut app, KeyCode::Enter) else { panic!("nothing added") };
        let expected = Addition {
            from: "git@example.com:alice/new.git".to_string(),
            name: Some("new".to_string()),
            group: Some("tools".to_string()),
            path: Some("/nowhere/new".to_string()),
            hidden: false,
        };
        assert_eq!(new, expected);
        assert!(app.adding.is_none());

        // a directory has no path to be cloned into, and a name that is taken is not taken again
        _ = press(&mut app, KeyCode::Char('A'));
        type_in(&mut app, "~/src/beta/");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(app.adding.as_ref().unwrap().form.error(), Some("there is a project beta already"));
        type_in(&mut app, "2");
        let Action::Edit(Change::AddProject(new)) = press(&mut app, KeyCode::Enter) else { panic!("nothing added") };
        assert_eq!((new.from.as_str(), new.name.as_deref(), new.path), ("~/src/beta/", Some("beta2"), None));
    }

    #[test]
    fn a_pull_brings_what_a_remote_has_here_and_pushes_nothing() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        // gamma is behind its remote on the second host: from there only
        (0..5).for_each(|_| _ = press(&mut app, KeyCode::Right));
        let Action::Fetch(jobs) = press(&mut app, KeyCode::Char('u')) else { panic!("no fetch before the pull") };
        assert_eq!(jobs.iter().map(|job| (job.project.name.as_str(), job.remote.as_str())).collect::<Vec<_>>(), [("gamma", "origin")]);
        let errand = app.pending.take().unwrap();
        assert_eq!(errand.want, Want { remote: Some("origin".to_string()), resolve: errand.want.resolve, ..Want::ARRIVE });
        assert!(errand.want.pull && !errand.want.push);

        // every project listed, from every remote it is synced with
        _ = press(&mut app, KeyCode::Backspace);
        let Action::Fetch(_) = press(&mut app, KeyCode::Char('U')) else { panic!("no fetch before the pull") };
        assert_eq!(app.pending.as_ref().unwrap().want, Want::ARRIVE);
    }

    #[test]
    fn a_branch_is_switched_to_from_the_list_of_them() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let Action::Branches(project) = press(&mut app, KeyCode::Char('b')) else { panic!("no branches asked for") };
        assert_eq!(project.name, "gamma");
        let branch = |name: &str, current: bool, only_on: Option<&str>| Listed {
            name: name.to_string(),
            current,
            only_on: only_on.map(str::to_string),
            upstream: None,
            track: String::new(),
            committed: 0,
            subject: String::new(),
            merged: false,
        };
        let listed = || Ok(vec![branch("master", true, None), branch("topic", false, None), branch("theirs", false, Some("origin"))]);
        app.show_branches(project, listed());
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None, "the one checked out");
        assert!(app.branches.is_none() && app.toast.get().unwrap().1.contains("master is the one checked out"));

        app.show_branches(project, listed());
        _ = press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Switch(project, Target::Local("topic".to_string())));
        app.show_branches(project, listed());
        _ = press(&mut app, KeyCode::End);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Switch(project, Target::Tracking { name: "theirs".to_string(), remote: "origin".to_string() }));

        // a new one: n, its name, Enter
        app.show_branches(project, listed());
        _ = press(&mut app, KeyCode::Char('n'));
        type_in(&mut app, "next");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Switch(project, Target::New("next".to_string())));

        // one that is done with is deleted when that is agreed to; one with commits of its own only by D
        app.show_branches(project, listed());
        assert_eq!(press(&mut app, KeyCode::Char('d')), Action::None);
        assert!(app.branches.as_ref().unwrap().removing.is_none() && app.toast.get().unwrap().1.contains("is the one checked out"));
        _ = press(&mut app, KeyCode::Down);
        _ = press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.branches.as_ref().unwrap().removing, Some((vec!["topic".to_string()], false)));
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.branches.as_ref().is_some_and(|list| list.removing.is_none()), "not now, and the list stays");
        _ = press(&mut app, KeyCode::Char('D'));
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Prune(project, vec!["topic".to_string()], true));
        _ = press(&mut app, KeyCode::End);
        assert_eq!(press(&mut app, KeyCode::Char('d')), Action::None);
        assert!(app.toast.get().unwrap().1.contains("is a remote's"));

        // x is every branch that is done with: what it follows gone, or following nothing and merged
        assert_eq!(press(&mut app, KeyCode::Char('x')), Action::None);
        assert!(app.toast.get().unwrap().1.contains("no branch whose remote branch is gone"));
        let spent = vec![
            branch("master", true, None),
            Listed { merged: true, ..branch("topic", false, None) },
            Listed { upstream: Some("origin/sent".to_string()), track: "[gone]".to_string(), ..branch("sent", false, None) },
            Listed { upstream: Some("origin/live".to_string()), merged: true, ..branch("live", false, None) },
        ];
        app.show_branches(project, Ok(spent));
        _ = press(&mut app, KeyCode::Char('x'));
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Prune(project, vec!["topic".to_string(), "sent".to_string()], false));
        app.pruned(project, vec![("topic".to_string(), Ok(())), ("sent".to_string(), Err(anyhow::anyhow!("not fully merged")))]);
        assert!(app.toast.get().unwrap().1.contains("deleted topic; sent left"));
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);

        // a project that is not on this machine has none
        _ = press(&mut app, KeyCode::End);
        assert_eq!(on(&app), "epsilon");
        assert_eq!(press(&mut app, KeyCode::Char('b')), Action::None);
    }

    #[test]
    fn the_tags_a_remote_lacks_are_pushed_when_that_is_agreed_to() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let Action::Tags(project) = press(&mut app, KeyCode::Char('T')) else { panic!("no tags asked for") };
        assert_eq!(project.name, "gamma");
        let tagged = |name: &str, id: &str| tag::Listed { name: name.to_string(), id: id.to_string(), made: 0, subject: String::new() };
        let asks = app.show_tags(project, Ok(vec![tagged("v2", "2"), tagged("v1", "1")]));
        assert_eq!(asks.iter().map(|job| (job.remote.as_str(), &job.op)).collect::<Vec<_>>(), [("origin", &Op::Tags)]);

        // nothing is pushed on a guess
        assert_eq!(press(&mut app, KeyCode::Char('p')), Action::None);
        assert!(app.toast.get().unwrap().1.contains("c asks them"));
        let there = |tags: &[(&str, &str)]| -> There { tags.iter().map(|(name, id)| (name.to_string(), id.to_string())).collect() };
        app.sweep_event(Event::Tags { project: "gamma", remote: "origin".to_string(), there: there(&[("v1", "1"), ("old", "0")]) });
        let list = app.tags.as_ref().unwrap();
        assert_eq!(list.lacking("origin"), ["v2"]);
        assert_eq!(list.elsewhere(), [("old", vec!["origin"])]);

        assert_eq!(press(&mut app, KeyCode::Char('p')), Action::None);
        assert!(app.tags.as_ref().unwrap().pushing.is_some(), "asked first");
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.tags.as_ref().is_some_and(|list| list.pushing.is_none()), "not now, and the list stays");
        _ = press(&mut app, KeyCode::Char('p'));
        let Action::Fetch(pushes) = press(&mut app, KeyCode::Enter) else { panic!("nothing pushed") };
        assert_eq!(pushes.iter().map(|job| (job.remote.as_str(), &job.op)).collect::<Vec<_>>(), [("origin", &Op::PushTags(vec!["v2".to_string()]))]);

        // one the remote has as something else is not pushed over it
        app.sweep_event(Event::Tags { project: "gamma", remote: "origin".to_string(), there: there(&[("v1", "1"), ("v2", "x")]) });
        assert_eq!(press(&mut app, KeyCode::Char('p')), Action::None);
        assert!(app.toast.get().unwrap().1.contains("no remote lacks a tag"));
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.tags.is_none());
    }

    #[test]
    fn remotes_that_are_not_the_configurations_are_put_up_for_one_side_to_take_the_others() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        assert_eq!(press(&mut app, KeyCode::Char('R')), Action::None);
        let list = app.drift.as_ref().unwrap();
        assert_eq!((list.project.name.as_str(), list.drifts.len()), ("gamma", 1));
        assert!(matches!(&list.drifts[0], Drift::Unwritten { name, .. } if name == "origin"), "the configuration has no URL for it");

        // nothing is removed from a repository, so there is nothing to give this one
        assert_eq!(press(&mut app, KeyCode::Char('r')), Action::None);
        assert!(app.drift.is_some() && app.toast.get().unwrap().1.contains("nothing its repository lacks"));
        assert_eq!(press(&mut app, KeyCode::Char('c')), Action::Edit(Change::Remotes { project: "gamma".to_string(), from: Side::Repository }));
        assert!(app.drift.is_none());

        _ = press(&mut app, KeyCode::Char('R'));
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.drift.is_none());
        // a project that is not on this machine has nothing to compare
        _ = press(&mut app, KeyCode::End);
        assert_eq!(press(&mut app, KeyCode::Char('R')), Action::None);
        assert!(app.drift.is_none() && app.toast.get().unwrap().1.contains("no repository here"));
    }

    #[test]
    fn the_help_takes_the_keys_while_it_is_up() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        _ = press(&mut app, KeyCode::Char('?'));
        assert!(app.help.is_some());
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert_eq!(on(&app), "gamma", "the table does not move under it");
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::None);
        assert!(app.help.is_none());
        assert_eq!(app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::Quit);
    }
}
