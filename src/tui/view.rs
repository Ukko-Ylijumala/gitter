// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The main view drawn: the table of projects with a column a host, the pane
of the project the cursor is on, the filter and the status line.
*/

use minitui::{Column, GridTable, HelpPopup, KeyHints, StatusBar, TableRow, pill};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Paragraph, Wrap},
};
use std::time::{Duration, SystemTime};

use super::app::{App, Col, Row, columns};
use crate::{
    config::Role,
    inventory::{Checkout, Place, RemoteInfo},
    paths::abbreviate_home,
    report::{NONE, Report, against, age, ago, committed},
    status::{Against, Branch, Standing, Status},
};

/* ===== consts ============================================================== */

static APP: &str = "gitter";
/// Cells between two columns of the table.
const GAP: u16 = 2;
/// The narrowest the pane beside the table may be; narrower, it goes below.
const DETAIL_MIN_W: u16 = 44;
/// The pane's height below the table, and the least height that has room for both.
const DETAIL_H: u16 = 12;
const STACK_MIN_H: u16 = 2 * DETAIL_H;
/// After a mirror's standing: it is pushed to, and nothing is waited from it.
static MIRROR_MARK: &str = " m";
/// Before a remote's URL, on the line under its name.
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
const LABEL: Style = Style::new().fg(Color::DarkGray);

static HINTS: &[(&str, &str)] = &[
    ("?", "help"),
    ("q", "quit"),
    ("/", "filter"),
    ("s", "sort"),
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

 /               filter; Enter keeps it, Esc drops it
                   a word: in the name, group, branch or path
                   is:dirty  is:attention  is:ahead  is:behind
                   is:diverged  is:lagging  is:missing  is:clean
                   g:GROUP  h:HOST  b:BRANCH
 s               sort by the column; again turns it round
 S               the order of the configuration
 !               only what needs attention
 g               under the groups, or not
 a               hidden and skipped projects too
 d  Enter        the project's pane
 r               look at the repositories again
 ?  F1           this help
 q  Ctrl-C       quit

 ok              the branch is where the remote's is
 ↑n              n commits here the remote lacks: to push
 ↓n              n commits there the branch lacks: to pull
 ↑n↓m            both: diverged
 absent          the remote has no such branch
 m               a mirror: pushed to, never merged from

 All of it as of the last fetch: nothing here asks a remote.";

/* ===== the frame =========================================================== */

/// One frame of the main view, as of `now`.
pub fn draw(frame: &mut Frame, app: &mut App, now: SystemTime) {
    let filter_rows: u16 = u16::from(app.filter.bar().is_shown());
    let [top, body, filter, bottom] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1), Constraint::Length(filter_rows), Constraint::Length(1)])
            .areas(frame.area());

    frame.render_widget(header(app), top);
    body_panes(frame, app, body, now);
    if filter_rows > 0 {
        let (listed, all, _) = app.counts();
        frame.render_widget(app.filter.bar().count(listed, all), filter);
    }
    frame.render_widget(status_bar(app, now), bottom);

    if let Some(scroll) = &mut app.help {
        frame.render_stateful_widget(HelpPopup::new(HELP).style(Color::Cyan), frame.area(), scroll);
    }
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
    Line::from(vec![pill(APP, BADGE), Span::raw(" "), Span::raw(parts.join(" · "))])
}

/// The bottom line: the last word, the keys, how old what is shown is.
fn status_bar<'a>(app: &'a App, now: SystemTime) -> StatusBar<'a> {
    let left: Line = match (app.toast.line(), app.reading) {
        (Some(line), _) => line,
        (None, true) => Line::from(pill("reading", BUSY)),
        (None, false) => Line::default(),
    };
    let right: Line = Line::from(Span::styled(format!("read {} ", ago(app.survey.taken, now)), DIM));
    StatusBar::new().left(left).hints(KeyHints::new(HINTS)).right(right)
}

/* ===== the table and the pane ============================================== */

fn body_panes(frame: &mut Frame, app: &mut App, body: Rect, now: SystemTime) {
    let columns: Vec<Column> = columns(&app.survey.places);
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
        let text: Text = detail(report, place, app.config.settings.stale_after, now);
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
    let mut cells: Vec<Line> = vec![Line::from(project.name.clone()), Line::from(report.branch_label()), Line::from(local)];
    cells.extend(app.survey.places.iter().map(|place| place_cell(report, head, place)));
    cells.push(match status {
        Some(status) => fetched_span(status, app.config.settings.stale_after, now).into(),
        None => Line::styled(NONE, DIM),
    });
    cells.push(match head {
        Some(head) => Line::from(ago(committed(head), now)),
        None => Line::styled(NONE, DIM),
    });

    let dim: bool = project.hidden || project.skip || matches!(report.item.checkout, Checkout::Missing);
    TableRow::new(cells).style(if dim { DIM } else { Style::new() })
}

/// When the project was last fetched, marked when what is shown is old.
fn fetched_span(status: &Status, stale_after: Duration, now: SystemTime) -> Span<'static> {
    match status.fetched {
        Some(when) if age(when, now) > stale_after => Span::styled(ago(when, now), WARN),
        Some(when) => Span::raw(ago(when, now)),
        None => Span::styled("never", WARN),
    }
}

/// Where the branch checked out stands against the project's remotes in `place`.
fn place_cell(report: &Report, head: Option<&Branch>, place: &Place) -> Line<'static> {
    let mut spans: Vec<Span> = Vec::new();
    for remote in report.remotes_in(place) {
        if !spans.is_empty() {
            spans.push(Span::raw(", "));
        }
        match head.map(|head| against(head, &remote.name)) {
            Some(Some(against)) => spans.extend(standing_spans(against)),
            Some(None) => spans.push(Span::styled(Role::Ignore.to_string(), DIM)),
            // no branch to compare: the remote is there all the same
            None => spans.push(Span::styled(remote.name.clone(), DIM)),
        }
    }
    if spans.is_empty() { Line::styled(NONE, DIM) } else { Line::from(spans) }
}

/// A standing in its colour; a mirror's fainter, and marked.
fn standing_spans(against: &Against) -> Vec<Span<'static>> {
    let style: Style = match against.standing {
        Standing::InSync => GOOD,
        Standing::Ahead(_) => AHEAD,
        Standing::Behind(_) => BEHIND,
        Standing::Diverged { .. } => BAD.add_modifier(Modifier::BOLD),
        Standing::Absent => ABSENT,
    };
    match against.role {
        Role::Mirror => vec![
            Span::styled(against.standing.to_string(), style.add_modifier(Modifier::DIM)),
            Span::styled(MIRROR_MARK, DIM),
        ],
        _ => vec![Span::styled(against.standing.to_string(), style)],
    }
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

/// All there is to say of the project of `report`; the remotes in `place` marked.
fn detail(report: &Report, place: Option<&Place>, stale_after: Duration, now: SystemTime) -> Text<'static> {
    let project = report.project();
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
            if let Some(url) = &project.url {
                lines.push(labelled("from", [Span::raw(url.clone())]));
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
        if local.dirty > 0 {
            tree.push(format!("{} changed or untracked", plural(local.dirty, "path")));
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
        lines.push(labelled("fetched", [fetched_span(status, stale_after, now)]));
    }

    let remotes: &[RemoteInfo] = report.item.checkout.remotes();
    if !remotes.is_empty() {
        lines.push(Line::default());
        lines.push(Line::styled("remotes", LABEL));
        let name_w: usize = remotes.iter().map(|remote| remote.name.len()).max().unwrap_or(0);
        let place_w: usize = remotes.iter().map(|remote| remote.place.label().len()).max().unwrap_or(0);
        for remote in remotes {
            let marked: bool = place == Some(&remote.place);
            let lead: Span = Span::styled(if marked { "▸ " } else { "  " }, BEHIND);
            let name: String = format!("{:<name_w$}  {:<place_w$}  {}", remote.name, remote.place.label(), remote.role);
            lines.push(Line::from(vec![lead, Span::styled(name, if marked { BOLD } else { Style::new() })]));
            lines.push(Line::from(vec![Span::raw(URL_INDENT), Span::styled(remote.url.clone(), DIM)]));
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
                line.extend(standing_spans(against));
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
    use crate::tui::fake;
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
        let mut app = App::new(&config, fake::survey(&config));
        let screen = render(&mut app, 130, 20);
        assert_eq!(screen[0].trim_end(), " gitter  4 projects · 2 need attention · 1 hidden");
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

        // the pane is the cursor's project, all its branches against all its remotes
        assert!(screen[1].contains("┌ gamma ─"), "{}", screen[1]);
        assert!(line_with(&screen, "/nowhere").contains("││path    /nowhere/gamma"));
        assert!(line_with(&screen, "git@").contains("git@git.example.org:alice/project.git"));
        assert!(line_with(&screen, "* master").contains("* master  origin ↓4"));
        assert!(line_with(&screen, "topic").contains("  topic   origin ↑2↓1"));
        assert!(screen[19].contains("? help") && screen[19].trim_end().ends_with("read just now"), "{}", screen[19]);
    }

    #[test]
    fn the_pane_goes_below_a_narrow_table_and_away_when_there_is_no_room() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        let narrow = render(&mut app, 70, 30);
        assert!(narrow[1].starts_with("┌ projects ") && narrow[1].trim_end().ends_with('┐'));
        let pane: usize = narrow.iter().position(|line| line.starts_with("┌ gamma ")).expect("the pane");
        assert_eq!(pane, 30 - 1 - usize::from(DETAIL_H));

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
        let mut app = App::new(&config, fake::survey(&config));
        press(&mut app, KeyCode::Down);
        for _ in 0..5 {
            press(&mut app, KeyCode::Right);
        }
        let screen = render(&mut app, 130, 20);
        assert!(line_with(&screen, "backup  work").contains("▸ backup  work   mirror"));
        assert!(line_with(&screen, "origin  forge").contains("  origin  forge  sync"));
        assert!(line_with(&screen, "* main").contains("* main  origin ok  backup ↑3 m"));
    }

    #[test]
    fn the_filter_has_a_line_of_its_own_and_says_how_many_it_leaves() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        press(&mut app, KeyCode::Char('/'));
        for c in "is:dirty".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let screen = render(&mut app, 130, 14);
        assert_eq!(screen[0].trim_end(), " gitter  1 of 4 projects · 2 need attention · 1 hidden");
        assert!(screen[12].starts_with("filter > is:dirty") && screen[12].trim_end().ends_with("1 of 4"), "{}", screen[12]);
        assert!(screen[1].contains("┌ beta ─"));

        for c in "xx".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let none = render(&mut app, 130, 14);
        assert!(line_with(&none, "nothing").contains("nothing to list"));
    }

    #[test]
    fn the_help_is_drawn_over_it_all() {
        let config = fake::config();
        let mut app = App::new(&config, fake::survey(&config));
        press(&mut app, KeyCode::Char('?'));
        let screen = render(&mut app, 130, 40);
        assert!(line_with(&screen, "keys").contains("┌ keys "));
        assert!(line_with(&screen, "never merged").contains("a mirror: pushed to, never merged from"));
    }
}
