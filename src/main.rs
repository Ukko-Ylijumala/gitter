// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use gitter::{
    args::{Cli, Cmd},
    config::{Config, NewProject, Project, Role, append_project, render_project},
    git,
    inventory::{Checkout, Item, Place, columns, survey},
    par::par_map,
    paths::abbreviate_home,
    scan::{ScanOpts, scan},
    status::{Branch, Status, status},
};
use miniutils::simple_tabulate;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime},
};
use timesince::DurationFormat;

/// A cell with nothing in it.
const NONE: &str = "-";
/// The exit status of `status --check` when something needs attention.
const EXIT_ATTENTION: u8 = 2;

/// A project as `status` shows it: what is at its path, and where that stands.
struct Report<'a> {
    item: Item<'a>,
    /// [None] for a project that is not a repository here.
    status: Option<Result<Status>>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let config: Config = Config::load(cli.config.as_deref())?;
    match cli.cmd {
        // the TUI's place, once there is one
        None => print_status(&config, false, false, false),
        Some(Cmd::Status { all, branches, check }) => print_status(&config, all, branches, check),
        Some(Cmd::List { all }) => list(&config, all).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Scan { roots, owner, author, depth }) => {
            print_scan(&config, &roots, &ScanOpts { depth, owners: owner, authors: author }).map(|()| ExitCode::SUCCESS)
        }
        Some(Cmd::Add { path, name, group, hidden }) => {
            add(&config, path.as_deref(), name, group, hidden).map(|()| ExitCode::SUCCESS)
        }
    }
}

/// Says so when the configuration has no projects, and how to get some.
fn no_projects(config: &Config) -> bool {
    if config.projects.is_empty() {
        println!("no projects in {}", config.file.display());
        println!("`gitter scan DIR >> FILE` writes them from the repositories under DIR, `gitter add` adds one");
    }
    config.projects.is_empty()
}

/// The projects to show, each looked at; a skipped one is not looked at, shown or not.
fn look<'a>(config: &'a Config, all: bool) -> Vec<Item<'a>> {
    let shown: Vec<&Project> = config.projects.iter().filter(|project| all || !(project.hidden || project.skip)).collect();
    par_map(&shown, |project| match project.skip {
        true => Item { project, checkout: Checkout::Missing, warnings: Vec::new() },
        false => survey(config, project),
    })
}

/// What is said after a table: how many projects it left out, and what the configuration has wrong.
fn footnotes(config: &Config, items: &[&Item]) {
    let unlisted: usize = config.projects.len() - items.len();
    if unlisted > 0 {
        println!("{unlisted} hidden or skipped (--all lists them)");
    }
    for warning in items.iter().flat_map(|item| &item.warnings) {
        eprintln!("warning: {warning}");
    }
}

/// Why a project has no branch to show, or its flags: what the notes of both tables share.
fn notes(item: &Item) -> Vec<&'static str> {
    let project: &Project = item.project;
    let mut notes: Vec<&str> = Vec::new();
    match &item.checkout {
        Checkout::Missing if !project.skip => notes.push("not cloned here"),
        Checkout::Broken(_) => notes.push("not a repository"),
        _ => {}
    }
    for (flag, note) in [(project.skip, "skipped"), (project.hidden, "hidden"), (project.hold, "held")] {
        if flag {
            notes.push(note);
        }
    }
    notes
}

/* ===== list ================================================================ */

/// `gitter list`: the projects, and each one's remotes under the hosts they are on.
fn list(config: &Config, all: bool) -> Result<()> {
    if no_projects(config) {
        return Ok(());
    }
    let items: Vec<Item> = look(config, all);
    let places: Vec<Place> = columns(config, &items);

    let mut headers: Vec<&str> = vec!["project", "group", "branch"];
    headers.extend(places.iter().map(Place::label));
    headers.extend(["notes", "path"]);
    let rows: Vec<Vec<String>> = items.iter().map(|item| row(item, &places)).collect();
    for line in simple_tabulate(rows, Some(&headers)) {
        println!("{line}");
    }
    println!();
    footnotes(config, &items.iter().collect::<Vec<_>>());
    Ok(())
}

fn row(item: &Item, places: &[Place]) -> Vec<String> {
    let project: &Project = item.project;
    let branch: String = match &item.checkout {
        Checkout::Ready { branch: Some(branch), .. } => branch.clone(),
        Checkout::Ready { branch: None, .. } => "(detached)".to_string(),
        _ => NONE.to_string(),
    };
    let notes: Vec<&str> = notes(item);
    let mut row: Vec<String> = vec![project.name.clone(), project.group.clone().unwrap_or_else(|| NONE.to_string()), branch];
    row.extend(places.iter().map(|place| cell(item, place)));
    row.push(if notes.is_empty() { NONE.to_string() } else { notes.join(", ") });
    row.push(abbreviate_home(&project.path));
    row
}

/// The remotes of `item` in `place`: the name, and its role unless it is synced.
fn cell(item: &Item, place: &Place) -> String {
    let here: Vec<String> = item
        .checkout
        .remotes()
        .iter()
        .filter(|remote| remote.place == *place)
        .map(|remote| match remote.role {
            Role::Sync => remote.name.clone(),
            role => format!("{} ({role})", remote.name),
        })
        .collect();
    if here.is_empty() { NONE.to_string() } else { here.join(", ") }
}

/* ===== status ============================================================== */

/**
`gitter status`: a row a project, the branch checked out against each
remote under the host it is on, and what is in the work tree. As of the
last fetch: nothing here asks a remote.
*/
fn print_status(config: &Config, all: bool, branches: bool, check: bool) -> Result<ExitCode> {
    if no_projects(config) {
        return Ok(ExitCode::SUCCESS);
    }
    let items: Vec<Item> = look(config, all);
    let places: Vec<Place> = columns(config, &items);
    let reports: Vec<Report> = par_map(&items, |item| Report {
        item: item.clone(),
        status: match &item.checkout {
            Checkout::Ready { remotes, .. } => Some(status(item.project, remotes)),
            _ => None,
        },
    });

    let now = SystemTime::now();
    let mut headers: Vec<&str> = vec!["project", "branch", "local"];
    headers.extend(places.iter().map(Place::label));
    headers.extend(["fetched", "last commit"]);
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(reports.len());
    for report in &reports {
        rows.push(report.row(&places, now));
        if branches && let Some(Ok(status)) = &report.status {
            rows.extend(status.others().map(|branch| report.branch_row(branch, &places, now)));
        }
    }
    for line in simple_tabulate(rows, Some(&headers)) {
        println!("{line}");
    }

    let attention: usize = reports.iter().filter(|report| report.needs_attention()).count();
    println!("\n{} projects, {attention} not where their remotes are", reports.len());
    footnotes(config, &items.iter().collect::<Vec<_>>());
    for report in &reports {
        if let Some(Err(e)) = &report.status {
            eprintln!("warning: {}: {e:#}", report.item.project.name);
        }
    }
    Ok(if check && attention > 0 { ExitCode::from(EXIT_ATTENTION) } else { ExitCode::SUCCESS })
}

impl Report<'_> {
    /// Whether the project has work no remote has, or cannot be told.
    fn needs_attention(&self) -> bool {
        match &self.status {
            Some(Ok(status)) => status.needs_attention(),
            Some(Err(_)) => true,
            None => matches!(self.item.checkout, Checkout::Broken(_)),
        }
    }

    /// The project's row: the branch checked out.
    fn row(&self, places: &[Place], now: SystemTime) -> Vec<String> {
        let name: String = self.item.project.name.clone();
        let Some(Ok(status)) = &self.status else {
            let mut notes: Vec<&str> = notes(&self.item);
            if self.status.is_some() {
                notes.push("unreadable");
            }
            return self.cells(name, NONE.to_string(), notes.join(", "), None, places, NONE.to_string(), NONE.to_string());
        };
        let head: Option<&Branch> = status.head();
        let branch: String = match (head, &self.item.checkout) {
            (Some(head), _) => head.name.clone(),
            (None, Checkout::Ready { branch: Some(unborn), .. }) => format!("{unborn} (no commits)"),
            (None, _) => "(detached)".to_string(),
        };
        let fetched: String = status.fetched.map_or_else(|| "never".to_string(), |when| ago(when, now));
        let committed: String = head.map_or_else(|| NONE.to_string(), |head| ago(committed(head), now));
        self.cells(name, branch, self.local(status), head, places, fetched, committed)
    }

    /// The row of a branch that is not checked out, under its project's.
    fn branch_row(&self, branch: &Branch, places: &[Place], now: SystemTime) -> Vec<String> {
        let none = String::new;
        self.cells(none(), branch.name.clone(), none(), Some(branch), places, none(), ago(committed(branch), now))
    }

    #[allow(clippy::too_many_arguments)]
    fn cells(
        &self,
        project: String,
        branch_name: String,
        local: String,
        branch: Option<&Branch>,
        places: &[Place],
        fetched: String,
        committed: String,
    ) -> Vec<String> {
        let mut row: Vec<String> = vec![project, branch_name, local];
        row.extend(places.iter().map(|place| self.cell(branch, place)));
        row.extend([fetched, committed]);
        row
    }

    /// Where `branch` stands against the remotes in `place`.
    fn cell(&self, branch: Option<&Branch>, place: &Place) -> String {
        let here: Vec<String> = self
            .item
            .checkout
            .remotes()
            .iter()
            .filter(|remote| remote.place == *place)
            .filter_map(|remote| {
                let branch: &Branch = branch?;
                Some(match branch.against.iter().find(|against| against.remote == remote.name) {
                    Some(against) if against.role == Role::Sync => against.standing.to_string(),
                    Some(against) => format!("{} ({})", against.standing, against.role),
                    None => Role::Ignore.to_string(),
                })
            })
            .collect();
        if here.is_empty() { NONE.to_string() } else { here.join(", ") }
    }

    /// What is in the work tree and on no remote, and how many other branches are out of sync.
    fn local(&self, status: &Status) -> String {
        let mut parts: Vec<String> = Vec::new();
        if status.local.dirty > 0 {
            parts.push(format!("{} changed", status.local.dirty));
        }
        if status.local.stashes > 0 {
            parts.push(format!("{} stashed", status.local.stashes));
        }
        if let Some(busy) = status.local.busy {
            parts.push(format!("in a {busy}"));
        }
        let others: usize = status.others().filter(|branch| branch.unsettled()).count();
        if others > 0 {
            parts.push(format!("+{others} br"));
        }
        parts.extend(notes(&self.item).into_iter().map(str::to_string));
        if parts.is_empty() { "clean".to_string() } else { parts.join(", ") }
    }
}

/// When the last commit of `branch` was made.
fn committed(branch: &Branch) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(branch.committed.max(0).unsigned_abs())
}

/// How long before `now` `when` was: `25 min ago`.
fn ago(when: SystemTime, now: SystemTime) -> String {
    DurationFormat::AGO.format(now.duration_since(when).unwrap_or_default())
}

/* ===== scan ================================================================ */

/**
`gitter scan`: the projects found, as text for the configuration file on
stdout, and what was found, on stderr so that it stays out of a file the
text is redirected into.
*/
fn print_scan(config: &Config, roots: &[PathBuf], opts: &ScanOpts) -> Result<()> {
    let scanned = scan(config, roots, opts)?;
    for (i, (name, project)) in scanned.new.iter().enumerate() {
        if i > 0 {
            println!();
        }
        print!("{}", render_project(name, project)?);
    }
    let hidden: usize = scanned.new.iter().filter(|(_, project)| project.hidden).count();
    eprintln!(
        "{} new ({hidden} mostly by others, written hidden), {} already in {}, {} without a remote of the owners asked for",
        scanned.new.len(),
        scanned.known,
        config.file.display(),
        scanned.foreign,
    );
    Ok(())
}

/* ===== add ================================================================= */

/// `gitter add`: one more project at the end of the configuration file.
fn add(config: &Config, dir: Option<&Path>, name: Option<String>, group: Option<String>, hidden: bool) -> Result<()> {
    let dir: &Path = dir.unwrap_or(Path::new("."));
    let top: PathBuf = git::toplevel(dir).with_context(|| format!("{}: not in a git repository", dir.display()))?;
    let name: String = match name {
        Some(name) => name,
        None => top
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| anyhow!("{}: no directory name to call the project by, give a --name", top.display()))?,
    };
    if config.project(&name).is_some() {
        bail!("there is a project {name:?} already: give this one another --name");
    }
    let same = |project: &&Project| project.path.canonicalize().is_ok_and(|path| top.canonicalize().is_ok_and(|top| path == top));
    if let Some(project) = config.projects.iter().find(same) {
        bail!("{} is already the project {:?}", top.display(), project.name);
    }

    let project = NewProject { path: abbreviate_home(&top), group, hidden };
    append_project(&config.file, &name, &project)?;
    println!("added {name:?} ({}) to {}", project.path, config.file.display());
    Ok(())
}
