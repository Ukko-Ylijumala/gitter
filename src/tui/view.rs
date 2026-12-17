// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The main view drawn: the table of projects with a column a host, the pane
of the project the cursor is on, the filter and the status line.
*/

use minitui::{
    Column, ConfirmDialog, GridTable, HelpPopup, InputDialog, KeyHints, LogView, Stamp, StatusBar, TableRow, pill,
    timesince::UtcOffset,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Paragraph, Wrap},
};
use std::time::{Duration, SystemTime};
use strum::IntoEnumIterator;

use super::app::{App, Col, Dialog, Diverged, Errand, Row, TagList, columns};
use crate::{
    config::{Project, Role},
    drift::Drift,
    branch::Listed,
    tag::Listed as Tagged,
    inventory::{Checkout, Place, RemoteInfo},
    look::{Mark, Page},
    paths::abbreviate_home,
    report::{NONE, Report, against, age, ago, committed},
    status::{Against, Branch, Change, Standing, Status},
    sweep::{HostState, Job, JobState, Op, Skip},
    sync::{Act, Plan},
};

/* ===== consts ============================================================== */

static APP: &str = "gitter";
/// Beside the name, at the top: which gitter this is.
static VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
/// Cells between two columns of the table.
const GAP: u16 = 2;
/// The narrowest the pane beside the table may be; narrower, it goes below.
const DETAIL_MIN_W: u16 = 44;
/// The pane's height below the table, and the least height that has room for both.
const DETAIL_H: u16 = 12;
const STACK_MIN_H: u16 = 2 * DETAIL_H;
/// The height of the log's pane, and the least height of what is above it.
const LOG_H: u16 = 9;
const LOG_MIN_ABOVE: u16 = 8;
/// After a host's name at the head of its column, when it was not reached and when it lets nobody in.
static OFFLINE_MARK: &str = " ⊘";
static LOCKED_MARK: &str = " ✗";
/// Before a remote's standing while its fetch waits, runs, and when it failed.
static QUEUED_MARK: &str = "· ";
static RUNNING_MARK: &str = "⟳ ";
static FAILED_MARK: &str = "✗ ";
/// After a mirror's standing: it is pushed to, and nothing is waited from it.
static MIRROR_MARK: &str = " m";
/// How many of the paths changed the pane lists; the rest are in the list `t` puts up.
const CHANGES_SHOWN: usize = 8;
/// How wide what says which side has a remote is: `only in the configuration`.
const LOCATION_W: usize = 25;
static CHANGES_KEYS: &str = "↑ ↓ scroll · Esc closes";
static BRANCHES_KEYS: &str = "↑ ↓ choose · Enter switch to it · n a new one, from here · d delete it · x all that are done with · Esc closes";
static GO_KEYS: &str = "Enter go · Esc not now";
static TAGS_KEYS: &str = "↑ ↓ scroll · c ask the remotes again · p push what they lack · Esc closes";
static DRIFT_KEYS: &str = "c the configuration takes what the repository has · r the repository is given what the configuration has · Esc neither";
static GROUPS_KEYS: &str = "↑ ↓ choose · n new · r rename · x remove, when empty · Ctrl-↑ Ctrl-↓ move · Esc closes";
static PAGE_KEYS: &str = "↑ ↓ PgUp PgDn scroll · ← → sideways · Esc closes";
/// Before a remote's URL, on the line under its name.
/// Before the line the cursor of a list is on; two blanks before the others.
static CURSOR_MARK: &str = "▸ ";
static URL_INDENT: &str = "    ";

const DIM: Style = Style::new().add_modifier(Modifier::DIM);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
const GOOD: Style = Style::new().fg(Color::Green);
const WARN: Style = Style::new().fg(Color::Yellow);
const BAD: Style = Style::new().fg(Color::Red);
const AHEAD: Style = Style::new().fg(Color::Yellow);
const BEHIND: Style = Style::new().fg(Color::Cyan);
const ABSENT: Style = Style::new().fg(Color::Magenta);
const GROUP: Style = Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD);
const BADGE: Style = Style::new().fg(Color::Black).bg(Color::Cyan);
const BUSY: Style = Style::new().fg(Color::Black).bg(Color::Yellow);
/// The name of a project that is marked.
const MARKED: Style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
const LABEL: Style = Style::new().fg(Color::DarkGray);

/// What the lines above the hunks of a file's diff begin with.
const DIFF_HEADS: [&str; 4] = ["diff --git ", "index ", "--- ", "+++ "];

/// Under a plan, and under the question of a diverged branch.
static PLAN_KEYS: &str = "Enter go · p with or without the pushes · Esc not now";
static PUSH_KEYS: &str = "Enter go · Esc not now";
static DIVERGED_KEYS: &str = "↑ ↓ choose · Enter go on · Esc not now";

static HINTS: &[(&str, &str)] = &[
    ("?", "help"),
    ("q", "quit"),
    ("/", "filter"),
    ("y", "sync"),
    ("Y", "sync all"),
    ("u", "pull"),
    ("f", "fetch"),
    ("F", "fetch all"),
    ("p", "push"),
    ("c", "clone"),
    ("s", "sort"),
    ("L", "log"),
    ("!", "attention"),
    ("g", "groups"),
    ("a", "hidden"),
    ("d", "detail"),
    ("r", "reread"),
];

static HELP: &str = "\
 ↑ ↓  j k        the project above, below
 ← →  h l        the column: a host's is its remote
 PgUp PgDn       a page
 Home End        the first, the last
 Ctrl-↑ Ctrl-↓   move the project a place up or down among those listed with it: in the configuration file,
                   whose order it is. Not while sorted by a column, and not out of its group
 Space           mark the project, or take its mark away: f y u p c H are then about the marked ones on the list
 Backspace       no project marked, and the cursor on no column

 /               filter; Enter keeps it, Esc drops it. A word: in the name, group, branch or path
                   is:dirty  is:attention  is:ahead  is:behind  is:diverged  is:lagging  is:missing  is:clean  is:drift
                   g:GROUP  h:HOST  b:BRANCH
 s               sort by the column; again turns it round
 S               the order of the configuration
 !               only what needs attention
 g               under the groups, or not
 a               hidden and skipped projects too
 d  Enter        the project's pane
 t               what has changed in the project's work tree, a path a line as git status --short has them
 D               the changes themselves, as git diff has them; on a host's column the commits the branch and
                   the remote there lack of each other's, and what differs between the two
 z               what is stashed in the project, and the paths of each stash
 r               look at the repositories again
 f               fetch the project's remotes (or the marked projects'); on a host's column only its remote there
 F               fetch every remote of every project listed
 y               sync the project: fetch, fast-forward what is behind, push what is ahead; on a host's column
                   with its remote there only
 Y               sync every project listed; mirrors are not pushed to, nor projects that are held
 u               pull: fetch, and fast-forward what is behind; nothing is pushed. On a host's column from its
                   remote there only
 U               pull every project listed: what the other machine pushed, brought here
 p               push the project everywhere, its mirrors too; on a host's column to its remote there
 P               push every project listed everywhere: before leaving this machine
 c               clone the project, when it is not on this machine: from the url the configuration has for it
 C               clone every project listed that is not here
 T               the project's tags, and which of them each remote has: asked of the remotes then. p pushes
                   the ones a remote lacks, when that is agreed to; one it has as something else is left
 R               where the remotes of the project's repository are not the ones the configuration has URLs
                   for: the configuration takes the repository's, or the repository is given what it lacks
 b               the project's branches, its own and those only a remote has: Enter switches to one, n makes a
                   new one. What git would write over stays, and the branch with it. d deletes the one under
                   the cursor, as far as git will: D also one with commits only it has. x deletes every one
                   that is done with: what it follows is gone from its remote, or it follows nothing and is
                   merged into the one checked out
 e               the project's name, its group, whether it is hidden, and its remotes, to be changed: in the
                   configuration file, and the remotes in its repository too
 A               add a project: a directory here that is in a repository, or the URL of one to clone
 G               the groups: a new one, another name or place for one, an empty one removed. Written to the
                   configuration file, in whichever of its files each thing is
 H               hold the project, or let it go
 m               on a host's column: the remote there synced with, a mirror, ignored
 X               call what is under way off
 L               the log; PgUp PgDn move it while it is open
 ?  F1           this help
 q  Ctrl-C       quit

 ok              the branch is where the remote's is
 ↑n              n commits here the remote lacks: to push
 ↓n              n commits there the branch lacks: to pull
 ↑n↓m            both: diverged
 absent          the remote has no such branch
 m               a mirror: pushed to, never merged from
 held            not pushed when everything is, only when asked
 faint           as of a fetch older than the configuration allows
 · ⟳ ✗           the remote's fetch waits, runs, failed
 ⊘ ✗ on a host   it was not reached; it lets nobody in

 All of it as of the last fetch of each remote. A host is asked once whether it is there before any of its
 remotes is; ssh asks for a key's passphrase once, and the key stays in the agent.

 A sync shows what it would do before it does any of it. Nothing is forced: a branch that has diverged is left
 until a rebase or a merge is chosen for it, and one that ends in conflicts is put back as it was. What H and m
 toggle is kept in the state file, not in the configuration file.";

/* ===== the frame =========================================================== */

/// One frame of the main view, as of `now`.
pub fn draw(frame: &mut Frame, app: &mut App, now: SystemTime) {
    let filter_rows: u16 = u16::from(app.filter.bar().is_shown());
    let [top, body, filter, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(filter_rows),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    frame.render_widget(header(app), top);
    let body: Rect = match app.log_open && body.height >= LOG_H + LOG_MIN_ABOVE {
        true => {
            let [body, log] = Layout::vertical([Constraint::Fill(1), Constraint::Length(LOG_H)]).areas(body);
            let view = LogView::new(&app.log).stamp(Stamp::Time).offset(UtcOffset::local()).block(Block::bordered().title(" log "));
            frame.render_stateful_widget(view, log, &mut app.log_scroll);
            body
        }
        false => body,
    };
    body_panes(frame, app, body, now);
    if filter_rows > 0 {
        let (listed, all, _) = app.counts();
        frame.render_widget(app.filter.bar().count(listed, all), filter);
    }
    frame.render_widget(status_bar(app, now), status);
    frame.render_widget(StatusBar::new().hints(KeyHints::new(HINTS)), keys);

    if let Some(scroll) = &mut app.help {
        frame.render_stateful_widget(HelpPopup::new(HELP).style(Color::Cyan), frame.area(), scroll);
    }
    if app.changes.is_some()
        && let Some(report) = app.selected()
    {
        let title: String = format!("{}: {} changed or untracked", report.project().name, plural(report.standing().map_or(0, |s| s.local.dirty()), "path"));
        let popup = HelpPopup::new(changes_text(report)).title(title).style(Color::Yellow).footer(CHANGES_KEYS);
        if let Some(scroll) = &mut app.changes {
            frame.render_stateful_widget(popup, frame.area(), scroll);
        }
    }
    if let Some((page, scroll)) = &mut app.page {
        let popup = HelpPopup::new(page_text(page)).title(page.title.as_str()).style(Color::Yellow).footer(PAGE_KEYS);
        frame.render_stateful_widget(popup, frame.area(), scroll);
    }
    if let Some(editing) = &app.editing {
        frame.render_widget(&editing.form, frame.area());
    }
    if let Some(adding) = &app.adding {
        frame.render_widget(&adding.form, frame.area());
    }
    if let Some(list) = &app.branches {
        let title: String = format!("{}: branches", list.project.name);
        let footer: String = match &list.removing {
            Some((names, true)) => format!("delete {}, and the commits only it has?  {GO_KEYS}", names.join(", ")),
            Some((names, false)) => format!("delete {}?  {GO_KEYS}", names.join(", ")),
            None => BRANCHES_KEYS.to_string(),
        };
        let popup = HelpPopup::new(branches_text(&list.listed, list.at, now)).title(title).style(Color::Yellow).footer(footer);
        frame.render_widget(popup, frame.area());
        if let Some(editor) = &list.naming {
            frame.render_widget(InputDialog::new("a new branch, from what is checked out", "its name:", editor).hint("Enter makes it, Esc not now"), frame.area());
        }
    }
    if let Some(list) = &mut app.tags {
        let title: String = format!("{}: {}", list.project.name, plural(list.listed.len(), "tag"));
        let footer: String = match &list.pushing {
            Some(pushes) => format!("push {}?  Enter go · Esc not now", tag_pushes(pushes)),
            None => TAGS_KEYS.to_string(),
        };
        let popup = HelpPopup::new(tags_text(list, now)).title(title).style(Color::Yellow).footer(footer);
        frame.render_stateful_widget(popup, frame.area(), &mut list.scroll);
    }
    if let Some(list) = &app.drift {
        let title: String = format!("{}: its remotes, here and in the configuration", list.project.name);
        frame.render_widget(HelpPopup::new(drift_text(&list.drifts)).title(title).style(Color::Yellow).footer(DRIFT_KEYS), frame.area());
    }
    if let Some(list) = &app.groups {
        let popup = HelpPopup::new(groups_text(&app.group_names(), list.on.as_deref())).title("groups").style(Color::Yellow).footer(GROUPS_KEYS);
        frame.render_widget(popup, frame.area());
        if let Some((old, editor)) = &list.naming {
            let title: String = match old {
                Some(old) => format!("rename the group {old}"),
                None => "a new group".to_string(),
            };
            frame.render_widget(InputDialog::new(title.as_str(), "its name:", editor).hint("Enter names it, Esc not now"), frame.area());
        }
    }
    match &mut app.dialog {
        Some(Dialog::Plan { errand, plans, scroll }) => {
            let popup = HelpPopup::new(plan_text(plans)).title(plan_title(errand)).style(Color::Yellow).footer(match errand.want.pull {
                true => PLAN_KEYS,
                false => PUSH_KEYS,
            });
            frame.render_stateful_widget(popup, frame.area(), scroll);
        }
        Some(Dialog::Clone { projects, scroll }) => {
            let title: String = match projects.as_slice() {
                [one] => format!("clone {}", one.name),
                many => format!("clone {} projects", many.len()),
            };
            let popup = HelpPopup::new(clone_text(projects)).title(title).style(Color::Yellow).footer(PUSH_KEYS);
            frame.render_stateful_widget(popup, frame.area(), scroll);
        }
        Some(Dialog::Diverged { errand, choice }) => {
            let dialog = ConfirmDialog::new("diverged", diverged_text(errand, *choice)).hint(DIVERGED_KEYS).style(Color::Yellow);
            frame.render_widget(dialog, frame.area());
        }
        None => {}
    }
    if let Some(asked) = &app.asked {
        let title: &str = if asked.question.secret { "ssh asks, and what is typed is not shown" } else { "ssh asks" };
        let again: Option<&str> = app.asked_again.then_some("that was not it: ssh asks again");
        let dialog =
            InputDialog::new(title, asked.question.prompt.as_str(), &app.answer).error(again).hint("Enter answers, Esc declines");
        frame.render_widget(dialog, frame.area());
    }
}

/// What a plan is of, for the head of its dialog.
fn plan_title(errand: &Errand) -> String {
    let what: &str = match (errand.want.pull, errand.want.push) {
        (true, true) => "sync",
        (true, false) => "fetch and fast-forward",
        (false, _) => "push",
    };
    match (errand.projects.as_slice(), &errand.want.remote) {
        ([one], Some(remote)) => format!("{what} {} with {remote}", one.name),
        ([one], None) => format!("{what} {}", one.name),
        (many, _) => format!("{what} {} projects", many.len()),
    }
}

/// The plans, a project a heading: what is done in the colour of what it is, what is left faint.
fn plan_text(plans: &[Plan]) -> Text<'static> {
    let mut lines: Vec<Line> = Vec::new();
    let (mut steps, mut left): (usize, usize) = (0, 0);
    for plan in plans {
        let Some(project) = plan.steps.first().map(|step| step.project).or(plan.left.first().map(|left| left.project)) else { continue };
        lines.push(Line::styled(project.name.clone(), BOLD));
        for step in &plan.steps {
            let style: Style = match step.act {
                Act::FastForward => BEHIND,
                Act::Push => AHEAD,
                Act::Rebase | Act::Merge => BAD,
            };
            lines.push(Line::styled(format!("  {step}"), style));
        }
        for item in &plan.left {
            lines.push(Line::styled(format!("  left: {item}"), DIM));
        }
        steps += plan.steps.len();
        left += plan.left.len();
    }
    lines.push(Line::default());
    lines.push(Line::raw(match left {
        0 => format!("{steps} to do"),
        _ => format!("{steps} to do, {left} left as they are"),
    }));
    Text::from(lines)
}

/// The projects to clone, a project a heading: from where, into where, and its other remotes.
fn clone_text(projects: &[&Project]) -> Text<'static> {
    let mut lines: Vec<Line> = Vec::new();
    for project in projects {
        lines.push(Line::styled(project.name.clone(), BOLD));
        lines.push(Line::raw(format!("  into {}", abbreviate_home(&project.path))));
        for (i, (name, url)) in project.urls.iter().enumerate() {
            let what: &str = if i == 0 { "from" } else { " and" };
            lines.push(Line::from(vec![Span::raw(format!("  {what} {name}  ")), Span::styled(url.clone(), DIM)]));
        }
    }
    Text::from(lines)
}

/// The question of a branch that has diverged, with the choice marked.
fn diverged_text(errand: &Errand, choice: Diverged) -> Text<'static> {
    let name: &str = errand.projects.first().map_or("", |project| project.name.as_str());
    let mut lines: Vec<Line> = vec![
        Line::raw(format!("The branch checked out of {name} and its remote each have")),
        Line::raw("commits the other lacks."),
        Line::default(),
    ];
    for option in Diverged::iter() {
        lines.push(match option == choice {
            true => Line::styled(format!("{CURSOR_MARK}{option}"), BOLD),
            false => Line::raw(format!("  {option}")),
        });
    }
    Text::from(lines)
}

/// The top line: the name, how many projects, what of them is listed.
fn header(app: &App) -> Line<'static> {
    let (listed, all, attention) = app.counts();
    let mut parts: Vec<String> = vec![match listed == all {
        true => format!("{all} projects"),
        false => format!("{listed} of {all} projects"),
    }];
    parts.push(match (attention, app.attention) {
        (0, _) => "all where their remotes are".to_string(),
        (n, true) => format!("{n} need attention, only those listed"),
        (n, false) => format!("{n} need attention"),
    });
    if !app.hidden && app.unlisted() > 0 {
        parts.push(format!("{} hidden", app.unlisted()));
    }
    if app.marks() > 0 {
        parts.push(format!("{} marked", app.marks()));
    }
    Line::from(vec![pill(APP, BADGE), Span::raw(" "), Span::styled(VERSION, DIM), Span::raw("  "), Span::raw(parts.join(" · "))])
}

/// The line above the keys: the last word, and how old what is shown is. A line
/// of its own, so that the keys stay where they are whatever it says.
fn status_bar<'a>(app: &'a App, now: SystemTime) -> StatusBar<'a> {
    let left: Line = match (app.sweeping, app.toast.line(), app.reading) {
        (true, _, _) if app.syncing && app.tally.jobs == 0 => Line::from(pill("syncing", BUSY)),
        (true, _, _) => {
            let what: &str = match (app.syncing, app.cloning) {
                (true, _) => "pushing",
                (false, true) => "cloning",
                (false, false) => "fetching",
            };
            Line::from(pill(format!("{what} {}/{}", app.tally.ended(), app.tally.jobs), BUSY))
        }
        (false, Some(line), _) => line,
        (false, None, true) => Line::from(pill("reading", BUSY)),
        (false, None, false) => Line::default(),
    };
    let right: Line = Line::from(Span::styled(format!("read {} ", ago(app.survey.taken, now)), DIM));
    StatusBar::new().left(left).right(right)
}

/* ===== the table and the pane ============================================== */

fn body_panes(frame: &mut Frame, app: &mut App, body: Rect, now: SystemTime) {
    let titles: Vec<String> = app.survey.places.iter().map(|place| place_title(app, place)).collect();
    let columns: Vec<Column> = columns(&titles);
    let rows: Vec<TableRow<'static>> = app.rows.iter().map(|row| table_row(app, row, now)).collect();
    let block = Block::bordered().title(" projects ");
    let want: u16 = GridTable::new(&columns, rows.clone()).gap(GAP).block(block.clone()).measure(&mut app.grid);

    // the pane beside the table where there is room, below it where there is height
    let open: bool = app.detail && app.selected().is_some();
    let (table, pane): (Rect, Option<Rect>) = if !open {
        (body, None)
    } else if body.width.saturating_sub(want) >= DETAIL_MIN_W {
        let [table, pane] = Layout::horizontal([Constraint::Length(want), Constraint::Fill(1)]).areas(body);
        (table, Some(pane))
    } else if body.height >= STACK_MIN_H {
        let [table, pane] = Layout::vertical([Constraint::Fill(1), Constraint::Length(DETAIL_H)]).areas(body);
        (table, Some(pane))
    } else {
        (body, None)
    };

    if rows.is_empty() {
        let none: &str = if app.filter.is_active() || app.attention { "nothing to list: Esc and ! list more" } else { "no projects" };
        frame.render_widget(Paragraph::new(Span::styled(none, DIM)).block(block), table);
    } else {
        // the lines in view, a group's heading brought in with its first project
        let lines: usize = block.inner(table).height.saturating_sub(1).into();
        let listed: &[Row] = &app.rows;
        let window = app.grid.cursor.window_selectable(rows.len(), lines, |i| matches!(listed.get(i), Some(Row::Project(_))));
        let len: usize = rows.len();
        let in_view = rows.into_iter().skip(window.start).take(window.len());
        let grid = GridTable::new(&columns, in_view).windowed(len).gap(GAP).block(block).sort(app.sort).indicator("rows");
        frame.render_stateful_widget(grid, table, &mut app.grid);
    }

    if let (Some(pane), Some(report)) = (pane, app.selected()) {
        let place: Option<&Place> = match app.column() {
            Some(Col::Place(i)) => app.survey.places.get(i),
            _ => None,
        };
        let title: String = format!(" {} ", report.project().name);
        let text: Text = detail(app, report, place, now);
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(Block::bordered().title(title)), pane);
    }
}

/// A line of the table.
fn table_row(app: &App, row: &Row, now: SystemTime) -> TableRow<'static> {
    let report: &Report = match row {
        Row::Group(name) => return TableRow::heading(Line::styled(format!("── {name} ──"), GROUP)),
        Row::Project(i) => &app.survey.reports[*i],
    };
    let project = report.project();
    let status: Option<&Status> = report.standing();
    let head: Option<&Branch> = report.head();

    let local: Span = Span::styled(
        report.local_label(),
        match (status, &report.item.checkout) {
            (Some(status), _) if !report.needs_attention() && status.local.is_clean() => DIM,
            (Some(_), _) => WARN,
            (None, Checkout::Missing) => DIM,
            (None, _) => BAD,
        },
    );
    let local: Line = match app.clone_job(report) {
        Some(JobState::Running) => Line::from(vec![Span::styled(RUNNING_MARK, AHEAD), Span::styled("being cloned", AHEAD)]),
        job => Line::from(job_span(job).into_iter().chain([local]).collect::<Vec<Span>>()),
    };
    let name: Line = match app.is_marked(report) {
        true => Line::styled(project.name.clone(), MARKED),
        false => Line::from(project.name.clone()),
    };
    let mut cells: Vec<Line> = vec![name, Line::from(report.branch_label()), local];
    cells.extend(app.survey.places.iter().map(|place| place_cell(app, report, head, place, now)));
    cells.push(match app.oldest_fetch(report).filter(|_| status.is_some()) {
        Some(when) => fetched_span(when, app.config.settings.stale_after, now).into(),
        None => Line::styled(NONE, DIM),
    });
    cells.push(match head {
        Some(head) => Line::from(ago(committed(head), now)),
        None => Line::styled(NONE, DIM),
    });

    let dim: bool = project.hidden || project.skip || matches!(report.item.checkout, Checkout::Missing);
    TableRow::new(cells).style(if dim { DIM } else { Style::new() })
}

/// The head of a host's column: its name, marked when the last fetch did not get through to it.
fn place_title(app: &App, place: &Place) -> String {
    let mark: &str = match app.place_state(place) {
        Some(HostState::Offline(_)) => OFFLINE_MARK,
        Some(HostState::Locked(_)) => LOCKED_MARK,
        _ => "",
    };
    format!("{}{mark}", place.label())
}

/// Whether a fetch at `when` (never, if none) is older than what is shown may be.
fn is_stale(when: Option<SystemTime>, stale_after: Duration, now: SystemTime) -> bool {
    when.is_none_or(|when| age(when, now) > stale_after)
}

/// When something was last fetched, marked when what is shown of it is old.
fn fetched_span(when: Option<SystemTime>, stale_after: Duration, now: SystemTime) -> Span<'static> {
    let text: String = when.map_or_else(|| "never".to_string(), |when| ago(when, now));
    Span::styled(text, if is_stale(when, stale_after, now) { WARN } else { Style::new() })
}

/// Where the fetch of a remote is, before its standing; nothing once it is done.
fn job_span(job: Option<&JobState>) -> Option<Span<'static>> {
    match job? {
        JobState::Queued => Some(Span::styled(QUEUED_MARK, DIM)),
        JobState::Running => Some(Span::styled(RUNNING_MARK, AHEAD)),
        JobState::Failed(_) => Some(Span::styled(FAILED_MARK, BAD)),
        JobState::Done(_) | JobState::Skipped(_) => None,
    }
}

/// Where the branch checked out stands against the project's remotes in `place`.
fn place_cell(app: &App, report: &Report, head: Option<&Branch>, place: &Place, now: SystemTime) -> Line<'static> {
    let mut spans: Vec<Span> = Vec::new();
    for remote in report.remotes_in(place) {
        if !spans.is_empty() {
            spans.push(Span::raw(", "));
        }
        spans.extend(job_span(app.job(report, &remote.name)));
        let stale: bool = is_stale(app.fetched_of(report, &remote.name), app.config.settings.stale_after, now);
        match head.map(|head| against(head, &remote.name)) {
            Some(Some(against)) => spans.extend(standing_spans(against, stale)),
            Some(None) => spans.push(Span::styled(Role::Ignore.to_string(), DIM)),
            // no branch to compare: the remote is there all the same
            None => spans.push(Span::styled(remote.name.clone(), DIM)),
        }
    }
    if spans.is_empty() { Line::styled(NONE, DIM) } else { Line::from(spans) }
}

/// A standing in its colour, faint when it is as of an old fetch; a mirror's marked.
fn standing_spans(against: &Against, stale: bool) -> Vec<Span<'static>> {
    let style: Style = match against.standing {
        Standing::InSync => GOOD,
        Standing::Ahead(_) => AHEAD,
        Standing::Behind(_) => BEHIND,
        Standing::Diverged { .. } => BAD.add_modifier(Modifier::BOLD),
        Standing::Absent => ABSENT,
    };
    let style: Style = if stale { style.add_modifier(Modifier::DIM) } else { style };
    let mut spans: Vec<Span> = vec![Span::styled(against.standing.to_string(), style)];
    if against.role == Role::Mirror {
        spans.push(Span::styled(MIRROR_MARK, DIM));
    }
    spans
}

/* ===== the pane ============================================================ */

/// `n` of `what`, which there may be one of.
fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("{n} {what}") } else { format!("{n} {what}s") }
}

/// A label and what it is of, on a line.
fn labelled(label: &'static str, spans: impl IntoIterator<Item = Span<'static>>) -> Line<'static> {
    let mut line: Vec<Span> = vec![Span::styled(format!("{label:<8}"), LABEL)];
    line.extend(spans);
    Line::from(line)
}

/**
A path changed, as a line of `git status --short` and in its colours:
what is staged green, what is not red, as is all of a path that is
untracked or in conflict.
*/
fn change_line(change: &Change) -> Line<'static> {
    let staged: Style = if change.untracked() || change.unmerged { BAD } else { GOOD };
    Line::from(vec![
        Span::raw("  "),
        Span::styled(change.staged.to_string(), staged),
        Span::styled(change.unstaged.to_string(), BAD),
        Span::raw(format!(" {}", change.paths())),
    ])
}

/// The branches to choose from, the cursor on the one `at`: the one checked out starred, what only a remote has faint.
fn branches_text(listed: &[Listed], at: usize, now: SystemTime) -> Text<'static> {
    if listed.is_empty() {
        return Text::from(Line::styled("  no branches yet: n makes one", DIM));
    }
    let wide = |of: fn(&Listed) -> String| listed.iter().map(|branch| of(branch).chars().count()).max().unwrap_or(0);
    let follows = |branch: &Listed| match (&branch.only_on, &branch.upstream) {
        (Some(remote), _) => format!("only on {remote}"),
        (None, Some(upstream)) => format!("{upstream} {}", branch.track).trim_end().to_string(),
        (None, None) if branch.merged && !branch.current => "follows nothing, merged".to_string(),
        (None, None) => "follows nothing".to_string(),
    };
    let (name_w, follows_w): (usize, usize) = (wide(|branch| branch.name.clone()), wide(follows));
    let line = |(i, branch): (usize, &Listed)| {
        let style: Style = match (i == at, branch.only_on.is_some()) {
            (true, _) => BOLD,
            (false, true) => DIM,
            (false, false) => Style::new(),
        };
        let (cursor, head): (&str, &str) = (if i == at { CURSOR_MARK } else { "  " }, if branch.current { "* " } else { "  " });
        Line::from(vec![
            Span::raw(cursor),
            Span::styled(head, GOOD),
            Span::styled(format!("{:<name_w$}  ", branch.name), style),
            Span::styled(format!("{:<follows_w$}  ", follows(branch)), DIM),
            Span::styled(format!("{}  ", ago(branch.committed(), now)), DIM),
            Span::styled(branch.subject.clone(), DIM),
        ])
    };
    Text::from(listed.iter().enumerate().map(line).collect::<Vec<Line>>())
}

/// The remotes a repository and the configuration do not agree on, each with which of them has it, and where.
fn drift_text(drifts: &[Drift]) -> Text<'static> {
    let name_w: usize = drifts.iter().map(|drift| drift.name().chars().count()).max().unwrap_or(0);
    let line = |name: &str, word: &'static str, style: Style, url: &str| {
        Line::from(vec![Span::raw(format!("  {name:<name_w$}  ")), Span::styled(format!("{word:<LOCATION_W$}  "), style), Span::styled(url.to_string(), DIM)])
    };
    let mut lines: Vec<Line> = Vec::new();
    for drift in drifts {
        match drift {
            Drift::Unwritten { name, url } => lines.push(line(name, "only in the repository", AHEAD, url)),
            Drift::Unmade { name, url } => lines.push(line(name, "only in the configuration", BEHIND, url)),
            Drift::Moved { name, here, written } => {
                lines.push(line(name, "in the repository", ABSENT, here));
                lines.push(line("", "in the configuration", ABSENT, written));
            }
        }
    }
    Text::from(lines)
}

/// What the pushes of tags `pushes` are of: how many to which remote.
fn tag_pushes(pushes: &[Job]) -> String {
    let of = |job: &Job| match &job.op {
        Op::PushTags(names) => format!("{} to {}", plural(names.len(), "tag"), job.remote),
        _ => job.remote.clone(),
    };
    pushes.iter().map(of).collect::<Vec<String>>().join(", ")
}

/**
The tags of a project, the newest first, each with where it stands on the
remotes: which lack it, which have another by its name, which have not
said. Then the ones only a remote has, faint.
*/
fn tags_text(list: &TagList, now: SystemTime) -> Text<'static> {
    let mut lines: Vec<Line> = Vec::new();
    let elsewhere: Vec<(&str, Vec<&str>)> = list.elsewhere();
    let names = list.listed.iter().map(|tag| tag.name.as_str()).chain(elsewhere.iter().map(|(name, _)| *name));
    let name_w: usize = names.map(|name| name.chars().count()).max().unwrap_or(0);
    let age_w: usize = list.listed.iter().map(|tag| ago(tag.made(), now).chars().count()).max().unwrap_or(0);
    // where each stands, in words: the widest of them is the width of their column
    let stands = |tag: &Tagged| -> Vec<(String, Style)> {
        let (absent, differs, unasked) = list.standing(tag);
        let parts = [(absent, "not on", AHEAD), (differs, "another on", BAD), (unasked, "not known on", DIM)];
        let said: Vec<(String, Style)> = parts
            .into_iter()
            .filter(|(remotes, ..)| !remotes.is_empty())
            .map(|(remotes, word, style)| (format!("{word} {}  ", remotes.join(", ")), style))
            .collect();
        match (said.is_empty(), list.remotes.is_empty()) {
            (false, _) => said,
            (true, true) => vec![("no remote to be on  ".to_string(), DIM)],
            (true, false) => vec![("on every remote  ".to_string(), GOOD)],
        }
    };
    let standing: Vec<Vec<(String, Style)>> = list.listed.iter().map(stands).collect();
    let wide = |stands: &Vec<(String, Style)>| stands.iter().map(|(text, _)| text.chars().count()).sum::<usize>();
    let standing_w: usize = standing.iter().map(wide).max().unwrap_or(0);
    for (tag, stands) in list.listed.iter().zip(standing) {
        let pad: usize = standing_w - wide(&stands);
        let mut line: Vec<Span> = vec![Span::raw(format!("  {:<name_w$}  ", tag.name)), Span::styled(format!("{:<age_w$}  ", ago(tag.made(), now)), DIM)];
        line.extend(stands.into_iter().map(|(text, style)| Span::styled(text, style)));
        line.push(Span::styled(format!("{:pad$}{}", "", tag.subject), DIM));
        lines.push(Line::from(line));
    }
    for (name, remotes) in elsewhere {
        lines.push(Line::styled(format!("  {name:<name_w$}  {:<age_w$}  only on {}", "", remotes.join(", ")), DIM));
    }
    if lines.is_empty() {
        lines.push(Line::styled("  no tags, here or on a remote that has answered", DIM));
    }
    Text::from(lines)
}

/// The groups in the order they are listed in, each with how many projects it has; `on` is the cursor's.
fn groups_text(groups: &[(String, usize)], on: Option<&str>) -> Text<'static> {
    if groups.is_empty() {
        return Text::from(Line::styled("  no groups yet: n makes one", DIM));
    }
    let on: &str = on.filter(|on| groups.iter().any(|(name, _)| name == on)).unwrap_or(groups[0].0.as_str());
    let wide: usize = groups.iter().map(|(name, _)| name.chars().count()).max().unwrap_or(0);
    let line = |(name, projects): &(String, usize)| {
        let (mark, style): (&str, Style) = if name == on { (CURSOR_MARK, BOLD) } else { ("  ", Style::new()) };
        let count: Span = match projects {
            0 => Span::styled("empty", DIM),
            n => Span::styled(plural(*n, "project"), DIM),
        };
        Line::from(vec![Span::raw(mark), Span::styled(format!("{name:<wide$}  "), style), count])
    };
    Text::from(groups.iter().map(line).collect::<Vec<Line>>())
}

/// A line of a diff in the colours git gives it, by what it begins with.
fn diff_style(line: &str) -> Style {
    match line {
        _ if DIFF_HEADS.iter().any(|head| line.starts_with(head)) => BOLD,
        _ if line.starts_with("@@") => BEHIND,
        _ if line.starts_with('+') => GOOD,
        _ if line.starts_with('-') => BAD,
        _ => Style::new(),
    }
}

/// What a closer look found, a line as what it is marked.
fn page_text(page: &Page) -> Text<'static> {
    let line = |(mark, text): &(Mark, String)| match mark {
        Mark::Heading => Line::styled(text.clone(), GROUP),
        Mark::Entry => Line::raw(format!("  {text}")),
        Mark::Diff => Line::styled(text.clone(), diff_style(text)),
        Mark::Note => Line::styled(format!("  {text}"), DIM),
    };
    Text::from(page.lines.iter().map(line).collect::<Vec<Line>>())
}

/// What has changed in the work tree of `report`, a path a line.
fn changes_text(report: &Report) -> Text<'static> {
    let changes: &[Change] = report.standing().map_or(&[], |status| &status.local.changes);
    match changes.is_empty() {
        true => Text::from(Line::styled("  nothing has changed", DIM)),
        false => Text::from(changes.iter().map(change_line).collect::<Vec<Line>>()),
    }
}

/// All there is to say of the project of `report`; the remotes in `place` marked.
fn detail(app: &App, report: &Report, place: Option<&Place>, now: SystemTime) -> Text<'static> {
    let project = report.project();
    let stale_after: Duration = app.config.settings.stale_after;
    let mut lines: Vec<Line> = vec![labelled("path", [Span::raw(abbreviate_home(&project.path))])];
    if let Some(group) = &project.group {
        lines.push(labelled("group", [Span::raw(group.clone())]));
    }
    let notes: Vec<&str> = report.notes();
    if !notes.is_empty() {
        lines.push(labelled("", [Span::styled(notes.join(", "), WARN)]));
    }
    match (&report.item.checkout, &report.status) {
        (Checkout::Missing, _) => {
            for (i, (name, url)) in project.urls.iter().enumerate() {
                lines.push(labelled(if i == 0 { "from" } else { "" }, [Span::raw(format!("{name}  ")), Span::styled(url.clone(), DIM)]));
            }
            if let Some(JobState::Failed(why)) = app.clone_job(report) {
                lines.push(Line::styled(format!("clone failed: {why}"), BAD));
            }
        }
        (Checkout::Broken(why), _) => lines.push(Line::styled(why.clone(), BAD)),
        (_, Some(Err(e))) => lines.push(Line::styled(format!("{e:#}"), BAD)),
        _ => {}
    }

    if let Some(status) = report.standing() {
        lines.push(labelled("branch", [Span::styled(report.branch_label(), BOLD)]));
        let local = &status.local;
        let mut tree: Vec<String> = Vec::new();
        if local.dirty() > 0 {
            tree.push(format!("{} changed or untracked", plural(local.dirty(), "path")));
        }
        if local.stashes > 0 {
            tree.push(format!("{} stashed", local.stashes));
        }
        if let Some(busy) = local.busy {
            tree.push(format!("in a {busy}"));
        }
        lines.push(labelled("tree", [match tree.is_empty() {
            true => Span::styled("clean", GOOD),
            false => Span::styled(tree.join(", "), WARN),
        }]));
        if let Some(head) = status.head() {
            lines.push(labelled("commit", [Span::raw(ago(committed(head), now))]));
        }
        if !local.changes.is_empty() {
            lines.push(Line::default());
            lines.push(Line::styled("changes", LABEL));
            lines.extend(local.changes.iter().take(CHANGES_SHOWN).map(change_line));
            if let Some(more) = local.dirty().checked_sub(CHANGES_SHOWN).filter(|more| *more > 0) {
                lines.push(Line::styled(format!("  … and {more} more: t lists them all"), DIM));
            }
        }
    }

    let remotes: &[RemoteInfo] = report.item.checkout.remotes();
    if !remotes.is_empty() {
        lines.push(Line::default());
        lines.push(Line::styled("remotes", LABEL));
        let name_w: usize = remotes.iter().map(|remote| remote.name.len()).max().unwrap_or(0);
        let place_w: usize = remotes.iter().map(|remote| remote.place.label().len()).max().unwrap_or(0);
        for remote in remotes {
            let marked: bool = place == Some(&remote.place);
            let lead: Span = Span::styled(if marked { CURSOR_MARK } else { "  " }, BEHIND);
            let name: String = format!("{:<name_w$}  {:<place_w$}  {}", remote.name, remote.place.label(), remote.role);
            lines.push(Line::from(vec![lead, Span::styled(name, if marked { BOLD } else { Style::new() })]));
            lines.push(Line::from(vec![Span::raw(URL_INDENT), Span::styled(remote.url.clone(), DIM)]));
            let mut fetched: Vec<Span> = vec![
                Span::raw(URL_INDENT),
                Span::styled("fetched ", LABEL),
                fetched_span(app.fetched_of(report, &remote.name), stale_after, now),
            ];
            match app.job(report, &remote.name) {
                Some(JobState::Failed(why)) => fetched.push(Span::styled(format!("  failed: {why}"), BAD)),
                Some(JobState::Skipped(Skip::Stopped)) => {}
                Some(JobState::Skipped(skip)) => fetched.push(Span::styled(format!("  passed over: its host is {skip}"), WARN)),
                Some(JobState::Queued) => fetched.push(Span::styled("  waiting", DIM)),
                Some(JobState::Running) => fetched.push(Span::styled("  being asked", AHEAD)),
                Some(JobState::Done(_)) | None => {}
            }
            lines.push(Line::from(fetched));
        }
    }

    if let Some(status) = report.standing()
        && !status.branches.is_empty()
    {
        lines.push(Line::default());
        lines.push(Line::styled("branches", LABEL));
        let name_w: usize = status.branches.iter().map(|branch| branch.name.len()).max().unwrap_or(0);
        for branch in &status.branches {
            let mut line: Vec<Span> = vec![
                Span::styled(if branch.head { "* " } else { "  " }, GOOD),
                Span::styled(format!("{:<name_w$}", branch.name), if branch.head { BOLD } else { Style::new() }),
            ];
            for against in &branch.against {
                line.push(Span::styled(format!("  {} ", against.remote), LABEL));
                let stale: bool = is_stale(app.fetched_of(report, &against.remote), stale_after, now);
                line.extend(standing_spans(against, stale));
            }
            lines.push(Line::from(line));
        }
    }

    for warning in &report.item.warnings {
        lines.push(Line::default());
        lines.push(Line::styled(warning.clone(), WARN));
    }
    Text::from(lines)
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        askpass::Question,
        state::State,
        sweep::{Event, Kind},
        tui::{
            app::{Action, Asked, DriftList},
            fake,
        },
    };
    use crossterm::event::{KeyCode, KeyEvent};
    use minitui::buffer_rows;
    use ratatui::{Terminal, backend::TestBackend};

    /// The frame as text, a line a row.
    fn render(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| draw(frame, app, fake::now())).unwrap();
        buffer_rows(term.backend().buffer())
    }

    fn press(app: &mut App, code: KeyCode) {
        _ = app.key(KeyEvent::from(code));
    }

    /// The first line that has `text`, without the blanks at its end.
    fn line_with<'s>(screen: &'s [String], text: &str) -> &'s str {
        screen.iter().find(|line| line.contains(text)).unwrap_or_else(|| panic!("no {text:?} in {screen:#?}")).trim_end()
    }

    #[test]
    fn the_table_and_the_pane_beside_it() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let screen = render(&mut app, 130, 20);
        assert_eq!(screen[0].trim_end(), format!(" gitter  {VERSION}  4 projects · 2 need attention · 1 hidden"));
        let table: Vec<&str> = screen[2..9].iter().map(|line| line.split("││").next().unwrap().trim_end()).collect();
        assert_eq!(
            table,
            [
                "│project    branch    local            forge    work    fetched    commit",
                "│gamma      master    +1 br            -        ↓4      1 h ago    9 d ago",
                "│── tools ──",
                "│alpha      main      clean            ok       ↑3 m    1 h ago    2 d ago",
                "│beta       main      2 changed        ↑1       -       1 h ago    1 d ago",
                "│── libs ──",
                "│epsilon    -         not cloned here  -        -       -          -",
            ]
        );

        // a marked project is counted at the top
        press(&mut app, KeyCode::Char(' '));
        assert!(render(&mut app, 130, 20)[0].trim_end().ends_with("1 hidden · 1 marked"));
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Home);
        let screen = render(&mut app, 130, 20);

        // the pane is the cursor's project, all its branches against all its remotes
        assert!(screen[1].contains("┌ gamma ─"), "{}", screen[1]);
        assert!(line_with(&screen, "/nowhere").contains("││path    /nowhere/gamma"));
        assert!(line_with(&screen, "git@").contains("git@git.example.org:alice/project.git"));
        assert!(line_with(&screen, "* master").contains("* master  origin ↓4"));
        assert!(line_with(&screen, "topic").contains("  topic   origin ↑2↓1"));
        // what it is doing and how old it is above the keys, which stay where they are
        assert!(screen[18].trim_end().ends_with("read just now"), "{}", screen[18]);
        assert!(screen[19].starts_with(" ? help") && !screen[19].contains("read"), "{}", screen[19]);
    }

    #[test]
    fn the_pane_goes_below_a_narrow_table_and_away_when_there_is_no_room() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let narrow = render(&mut app, 70, 30);
        assert!(narrow[1].starts_with("┌ projects ") && narrow[1].trim_end().ends_with('┐'));
        let pane: usize = narrow.iter().position(|line| line.starts_with("┌ gamma ")).expect("the pane");
        assert_eq!(pane, 30 - 2 - usize::from(DETAIL_H));

        let low = render(&mut app, 70, 12);
        assert!(!low.iter().any(|line| line.contains("┌ gamma ")), "{low:#?}");
        // and when it is closed
        press(&mut app, KeyCode::Char('d'));
        let closed = render(&mut app, 130, 14);
        assert!(!closed.iter().any(|line| line.contains("┌ gamma ")));
    }

    #[test]
    fn the_host_the_cursor_is_on_is_marked_in_the_pane() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        press(&mut app, KeyCode::Down);
        for _ in 0..5 {
            press(&mut app, KeyCode::Right);
        }
        let screen = render(&mut app, 130, 21);
        assert!(line_with(&screen, "backup  work").contains("▸ backup  work   mirror"));
        assert!(line_with(&screen, "origin  forge").contains("  origin  forge  sync"));
        assert!(line_with(&screen, "* main").contains("* main  origin ok  backup ↑3 m"));
    }

    #[test]
    fn what_has_changed_is_in_the_pane_and_all_of_it_in_a_list() {
        let config = fake::config();
        let state = State::default();
        let mut survey = fake::survey(&config);
        let local = &mut survey.reports[2].status.as_mut().unwrap().as_mut().unwrap().local;
        let untracked: Change = local.changes[1].clone();
        local.changes.extend((0..CHANGES_SHOWN).map(|i| Change { path: format!("more/{i}.txt"), ..untracked.clone() }));
        let mut app = App::new(&config, survey, &state);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);

        let screen = render(&mut app, 130, 40);
        assert!(line_with(&screen, "tree").contains("10 paths changed or untracked"));
        assert!(line_with(&screen, "src/lib.rs").contains("│   M src/lib.rs"));
        assert!(line_with(&screen, "notes.txt").contains("  ?? notes.txt"));
        assert!(line_with(&screen, "more/5.txt").contains("  ?? more/5.txt"));
        assert!(!screen.iter().any(|line| line.contains("more/6.txt")), "{screen:#?}");
        assert!(line_with(&screen, "… and").contains("… and 2 more: t lists them all"));

        press(&mut app, KeyCode::Char('t'));
        let screen = render(&mut app, 130, 40);
        assert!(line_with(&screen, "beta: ").contains("beta: 10 paths changed or untracked"));
        assert!(line_with(&screen, "more/7.txt").contains("?? more/7.txt"));
    }

    #[test]
    fn the_filter_has_a_line_of_its_own_and_says_how_many_it_leaves() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        press(&mut app, KeyCode::Char('/'));
        for c in "is:dirty".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let screen = render(&mut app, 130, 14);
        assert_eq!(screen[0].trim_end(), format!(" gitter  {VERSION}  1 of 4 projects · 2 need attention · 1 hidden"));
        assert!(screen[11].starts_with("filter > is:dirty") && screen[11].trim_end().ends_with("1 of 4"), "{}", screen[11]);
        assert!(screen[1].contains("┌ beta ─"));

        for c in "xx".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let none = render(&mut app, 130, 14);
        assert!(line_with(&none, "nothing").contains("nothing to list"));
    }

    #[test]
    fn a_fetch_shows_in_the_cells_the_heads_of_the_columns_and_the_log() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let job = |project: &'static str, remote: &str, state: JobState| Event::Job { project, remote: remote.to_string(), kind: Kind::Fetch, state };
        let jobs = match app.key(KeyEvent::from(KeyCode::Char('F'))) {
            Action::Fetch(jobs) => jobs,
            other => panic!("no fetch: {other:?}"),
        };
        app.begin_sweep(&jobs);
        app.sweep_event(Event::Host { host: "git.example.org".to_string(), state: HostState::Offline("no answer".to_string()) });
        app.sweep_event(job("alpha", "origin", JobState::Running));
        app.sweep_event(job("alpha", "backup", JobState::Queued));
        app.sweep_event(job("beta", "origin", JobState::Failed("bad object".to_string())));
        app.sweep_event(job("gamma", "origin", JobState::Skipped(Skip::Offline)));
        press(&mut app, KeyCode::Char('L'));
        press(&mut app, KeyCode::End);

        let screen = render(&mut app, 150, 34);
        assert!(line_with(&screen, "│project").contains("forge    work ⊘ "), "{}", line_with(&screen, "│project"));
        let alpha: &str = line_with(&screen, "│alpha");
        assert!(alpha.contains("⟳ ok") && alpha.contains("· ↑3 m"), "{alpha}");
        assert!(line_with(&screen, "│beta").contains("✗ ↑1"));
        assert!(line_with(&screen, "│gamma").contains("↓4"));
        assert!(screen[32].starts_with(" fetching 2/4 "), "{}", screen[32]);
        assert!(line_with(&screen, "┌ log").starts_with("┌ log "));
        assert!(line_with(&screen, "bad object").contains("ERROR: beta/origin: fetch failed: bad object"));
        // the pane of the cursor's project says why its remote was not asked
        assert!(screen[1].contains("┌ epsilon ─"));
        press(&mut app, KeyCode::Home);
        let screen = render(&mut app, 150, 34);
        assert!(line_with(&screen, "passed over").contains("passed over: its host is offline"));
    }

    #[test]
    fn what_ssh_asks_is_drawn_over_it_all_and_the_answer_not_shown() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let (reply, _answer) = std::sync::mpsc::channel();
        let question = Question { prompt: "Enter passphrase for key 'k':".to_string(), secret: true, notice: false };
        app.ask(Asked { question, reply });
        for c in "hunter2".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "ssh asks").contains("┌ ssh asks, and what is typed is not shown "));
        assert!(line_with(&screen, "Enter passphrase").contains("│ Enter passphrase for key 'k':"));
        assert!(!screen.iter().any(|line| line.contains("hunter2")), "{screen:#?}");
    }

    #[test]
    fn a_closer_look_is_drawn_over_it_all_and_scrolls() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let mut lines: Vec<(Mark, String)> = vec![(Mark::Heading, "not staged".to_string()), (Mark::Diff, "+a line added".to_string())];
        lines.extend((0..40).map(|i| (Mark::Diff, format!(" line {i}"))));
        lines.push((Mark::Note, "the last of it".to_string()));
        app.show(Ok(Page { title: "beta: what has changed in the work tree".to_string(), lines }));
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "┌ beta").contains("┌ beta: what has changed in the work tree ─"), "{screen:#?}");
        assert!(line_with(&screen, "a line added").contains("│ +a line added"));
        assert!(!screen.iter().any(|line| line.contains("the last of it")));
        press(&mut app, KeyCode::End);
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "the last").contains("the last of it"));
        press(&mut app, KeyCode::Esc);
        assert!(app.page.is_none());
    }

    #[test]
    fn the_groups_are_listed_to_be_changed_and_a_name_is_typed_over_them() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('G'));
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "┌ groups").contains("┌ groups ─"));
        assert!(line_with(&screen, "▸ tools").contains("│ ▸ tools  2 projects"), "{screen:#?}");
        assert!(line_with(&screen, "  libs").contains("│   libs   2 projects"), "{screen:#?}");
        press(&mut app, KeyCode::Char('r'));
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "rename the group").contains("┌ rename the group tools "), "{screen:#?}");
        assert!(screen.iter().any(|line| line.contains("tools") && !line.contains("rename") && !line.contains("projects")), "the name as it is, to be changed");
    }

    #[test]
    fn a_projects_form_has_its_name_its_group_and_its_remotes() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('e'));
        let screen = render(&mut app, 130, 30);
        assert!(line_with(&screen, "┌ change alpha").contains("┌ change alpha ─"), "{screen:#?}");
        for (label, value) in [("name", "alpha"), ("group", "tools"), ("hidden", "off the list"), ("remote", "origin"), ("remote", "backup"), ("new remote", "")] {
            assert!(screen.iter().any(|line| line.contains(label) && line.contains(value)), "{label} {value}: {screen:#?}");
        }
        assert!(line_with(&screen, "taken away").contains("A remote whose name is taken away is removed."));
    }

    #[test]
    fn the_branches_are_listed_with_what_each_follows() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let branch = |name: &str, current: bool, only_on: Option<&str>, upstream: Option<&str>, track: &str| Listed {
            name: name.to_string(),
            current,
            only_on: only_on.map(str::to_string),
            upstream: upstream.map(str::to_string),
            track: track.to_string(),
            committed: 0,
            subject: format!("the last of {name}"),
            merged: false,
        };
        let listed = vec![
            branch("master", true, None, Some("origin/master"), "[behind 4]"),
            branch("topic", false, None, None, ""),
            branch("theirs", false, Some("origin"), None, ""),
        ];
        app.show_branches(&config.projects[0], Ok(listed));
        let screen = render(&mut app, 130, 20);
        assert!(screen.iter().any(|line| line.contains(": branches ─")), "{screen:#?}");
        assert!(line_with(&screen, "* master").contains("▸ * master  origin/master [behind 4]  "), "{screen:#?}");
        assert!(line_with(&screen, "topic ").contains("    topic   follows nothing "), "{screen:#?}");
        assert!(line_with(&screen, "theirs").contains("    theirs  only on origin "), "{screen:#?}");
        assert!(line_with(&screen, "theirs").trim_end().contains("the last of theirs"));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('D'));
        assert!(render(&mut app, 130, 20).iter().any(|line| line.contains("delete topic, and the commits only it has?  Enter go")));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('n'));
        assert!(render(&mut app, 130, 20).iter().any(|line| line.contains("a new branch, from what is checked out")));
    }

    #[test]
    fn the_tags_are_listed_with_the_remotes_that_lack_them() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let tagged = |name: &str, id: &str| Tagged { name: name.to_string(), id: id.to_string(), made: 0, subject: format!("version {name}") };
        _ = app.show_tags(&config.projects[0], Ok(vec![tagged("v3", "3"), tagged("v2", "2"), tagged("v1", "1")]));
        let screen = render(&mut app, 130, 20);
        assert!(screen.iter().any(|line| line.contains(": 3 tags ─")), "{screen:#?}");
        assert!(line_with(&screen, "  v3 ").contains("not known on origin"), "{screen:#?}");

        let there = [("v1", "1"), ("v2", "x"), ("old", "0")].into_iter().map(|(name, id)| (name.to_string(), id.to_string())).collect();
        app.sweep_event(Event::Tags { project: "gamma", remote: "origin".to_string(), there });
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "  v3 ").contains("not on origin"), "{screen:#?}");
        assert!(line_with(&screen, "  v2 ").contains("another on origin"), "{screen:#?}");
        assert!(line_with(&screen, "  v1 ").contains("on every remote") && line_with(&screen, "  v1 ").contains("  version v1 "), "{screen:#?}");
        assert!(line_with(&screen, "  old ").contains("only on origin"), "{screen:#?}");
        press(&mut app, KeyCode::Char('p'));
        assert!(render(&mut app, 130, 20).iter().any(|line| line.contains("push 1 tag to origin?")));
    }

    #[test]
    fn remotes_that_differ_are_listed_with_which_side_has_them() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        let at = |name: &str, host: &str| (name.to_string(), format!("git@{host}:alice/gamma.git"));
        let ((origin, here), (_, written), (work, there)) = (at("origin", "example.com"), at("origin", "git.example.org"), at("work", "git.example.org"));
        let drifts = vec![
            Drift::Moved { name: origin, here, written },
            Drift::Unmade { name: work, url: there },
            Drift::Unwritten { name: "backup".to_string(), url: "/srv/git/gamma.git".to_string() },
        ];
        app.drift = Some(DriftList { project: &config.projects[0], drifts });
        let screen = render(&mut app, 140, 20);
        assert!(screen.iter().any(|line| line.contains("gamma: its remotes, here and in the configuration ─")), "{screen:#?}");
        assert!(line_with(&screen, "in the repository ").contains("  origin  in the repository          git@example.com:alice/gamma.git"), "{screen:#?}");
        assert!(line_with(&screen, "  in the configuration").contains("          in the configuration       git@git.example.org:alice/gamma.git"), "{screen:#?}");
        assert!(line_with(&screen, "only in the configuration").contains("  work    only in the configuration  git@git.example.org"), "{screen:#?}");
        assert!(line_with(&screen, "  backup ").contains("only in the repository     /srv/git/gamma.git"), "{screen:#?}");
    }

    #[test]
    fn the_help_is_drawn_over_it_all() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        press(&mut app, KeyCode::Char('?'));
        let screen = render(&mut app, 130, 30);
        assert!(line_with(&screen, "keys").contains("┌ keys "));
        assert!(line_with(&screen, "sync the project").contains(" y  "));
        // longer than the screen: the rest is a page down
        assert!(!screen.iter().any(|line| line.contains("never merged")));
        press(&mut app, KeyCode::End);
        let screen = render(&mut app, 130, 30);
        assert!(line_with(&screen, "never merged").contains("a mirror: pushed to, never merged from"));
    }

    /// The fake's reports with what a sync would find to do: gamma behind, alpha ahead, beta diverged.
    fn proposed<'a>(app: &mut App<'a>, key: char) {
        let jobs = match app.key(KeyEvent::from(KeyCode::Char(key))) {
            Action::Fetch(jobs) => jobs,
            other => panic!("no fetch first: {other:?}"),
        };
        app.begin_sweep(&jobs);
        app.sweep_event(Event::Finished);
    }

    #[test]
    fn a_plan_is_shown_before_anything_is_done() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        proposed(&mut app, 'Y');
        let screen = render(&mut app, 130, 34);
        assert!(line_with(&screen, "sync 3 projects").contains("┌ sync 3 projects "), "{screen:#?}");
        assert!(line_with(&screen, "fast-forward").contains("master: fast-forward 4 from origin"));
        assert!(line_with(&screen, "push 1").contains("main: push 1 to origin"));
        assert!(line_with(&screen, "to do").contains("2 to do"));
        assert!(line_with(&screen, "Enter go").contains("p with or without the pushes"));
        assert!(!screen.iter().any(|line| line.contains("backup")), "a mirror is not pushed to unasked");

        // everywhere: the mirror too
        press(&mut app, KeyCode::Esc);
        proposed(&mut app, 'P');
        let screen = render(&mut app, 130, 34);
        assert!(line_with(&screen, "push 3 projects").contains("┌ push 3 projects "), "{screen:#?}");
        assert!(line_with(&screen, "to backup").contains("main: push 3 to backup"));
    }

    #[test]
    fn a_clone_says_from_where_and_into_where_before_it_is_begun() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::survey(&config), &state);
        press(&mut app, KeyCode::End);
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "from").contains("from    origin  git@example.com:alice/epsilon.git"), "{screen:#?}");
        press(&mut app, KeyCode::Char('c'));
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "clone epsilon").contains("┌ clone epsilon "), "{screen:#?}");
        assert!(line_with(&screen, "into").contains("into /nowhere/epsilon"));
        assert!(line_with(&screen, "from origin").contains("from origin  git@example.com:alice/epsilon.git"));

        let Action::Clone(projects) = app.key(KeyEvent::from(KeyCode::Enter)) else { panic!("no go") };
        app.begin_clone(&projects);
        let clone = |state: JobState| Event::Job { project: "epsilon", remote: "origin".to_string(), kind: Kind::Clone, state };
        app.sweep_event(clone(JobState::Queued));
        app.sweep_event(clone(JobState::Running));
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "│epsilon").contains("⟳ being cloned"), "{screen:#?}");
        assert!(screen[18].starts_with(" cloning 0/1 "), "{}", screen[18]);
        app.sweep_event(clone(JobState::Failed("no such repository".to_string())));
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "│epsilon").contains("✗ not cloned here"), "{screen:#?}");
        assert!(line_with(&screen, "clone failed").contains("clone failed: no such repository"));
    }

    #[test]
    fn a_diverged_branch_is_asked_about() {
        let config = fake::config();
        let state = State::default();
        let mut app = App::new(&config, fake::diverged(&config), &state);
        proposed(&mut app, 'y');
        let screen = render(&mut app, 130, 30);
        assert!(line_with(&screen, "diverged").contains("┌ diverged "), "{screen:#?}");
        assert!(line_with(&screen, "rebase:").contains("▸ rebase: its commits onto the remote's"));
        assert!(line_with(&screen, "merge:").contains("  merge: the remote's side into it"));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        let screen = render(&mut app, 130, 30);
        assert!(line_with(&screen, "merge origin").contains("main: merge origin/main"), "{screen:#?}");
    }
}
