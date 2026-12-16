// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use gitter::{
    args::{Cli, Cmd},
    askpass::{ASKPASS_ENV, carry},
    config::{Config, NewProject, Project, Role, append_project, render_project},
    git,
    inventory::{Checkout, Place},
    paths::{RunDir, abbreviate_home, state_file},
    report::{DETACHED, NONE, Report, Survey, ago, committed},
    scan::{ScanOpts, scan},
    ssh::Ask,
    state::State,
    status::Branch,
    sweep::{Event, HostState, Job, JobState, Sweeper, plan},
    tui,
};
use miniutils::simple_tabulate;
use std::{
    env,
    io::{IsTerminal, stdin, stdout},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Mutex, PoisonError, atomic::AtomicBool},
    time::SystemTime,
};

/// The exit status of `status --check` when something needs attention.
const EXIT_ATTENTION: u8 = 2;
/// The exit status when nothing failed, but not all was done: a host was offline or locked.
const EXIT_PARTIAL: u8 = 3;

/// How a `fetch` went, in numbers.
#[derive(Debug, Default)]
struct Tally {
    fetched: usize,
    failed: usize,
    skipped: usize,
}

fn main() -> ExitCode {
    // run by ssh to ask something: only the messenger of the run that started it
    if let Some(socket) = env::var_os(ASKPASS_ENV) {
        return carry(&socket, env::args_os().nth(1));
    }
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
        // a pipe or a file gets the table: there is no terminal to draw on
        None if !stdout().is_terminal() => print_status(&config, false, false, false),
        None if no_projects(&config) => Ok(ExitCode::SUCCESS),
        None => tui::run(&config, cli.no_prompt).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Status { all, branches, check }) => print_status(&config, all, branches, check),
        Some(Cmd::Fetch { projects, all }) => fetch(&config, &projects, all, cli.no_prompt),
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

/// What is said after a table: how many projects it left out, and what could not be borne out or read.
fn footnotes(config: &Config, survey: &Survey) {
    let unlisted: usize = config.projects.len() - survey.reports.len();
    if unlisted > 0 {
        println!("{unlisted} hidden or skipped (--all lists them)");
    }
    for report in &survey.reports {
        for warning in &report.item.warnings {
            eprintln!("warning: {warning}");
        }
        if let Some(Err(e)) = &report.status {
            eprintln!("warning: {}: {e:#}", report.project().name);
        }
    }
}

/* ===== list ================================================================ */

/// `gitter list`: the projects, and each one's remotes under the hosts they are on.
fn list(config: &Config, all: bool) -> Result<()> {
    if no_projects(config) {
        return Ok(());
    }
    let survey = Survey::take(config, all);

    let mut headers: Vec<&str> = vec!["project", "group", "branch"];
    headers.extend(survey.places.iter().map(Place::label));
    headers.extend(["notes", "path"]);
    let rows: Vec<Vec<String>> = survey.reports.iter().map(|report| row(report, &survey.places)).collect();
    for line in simple_tabulate(rows, Some(&headers)) {
        println!("{line}");
    }
    println!();
    footnotes(config, &survey);
    Ok(())
}

fn row(report: &Report, places: &[Place]) -> Vec<String> {
    let project: &Project = report.project();
    let branch: String = match &report.item.checkout {
        Checkout::Ready { branch: Some(branch), .. } => branch.clone(),
        Checkout::Ready { branch: None, .. } => DETACHED.to_string(),
        _ => NONE.to_string(),
    };
    let notes: Vec<&str> = report.notes();
    let mut row: Vec<String> = vec![project.name.clone(), project.group.clone().unwrap_or_else(|| NONE.to_string()), branch];
    row.extend(places.iter().map(|place| remotes_cell(report, place)));
    row.push(if notes.is_empty() { NONE.to_string() } else { notes.join(", ") });
    row.push(abbreviate_home(&project.path));
    row
}

/// The remotes of a project in `place`: the name, and its role unless it is synced.
fn remotes_cell(report: &Report, place: &Place) -> String {
    let here: Vec<String> = report
        .remotes_in(place)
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
    let survey = Survey::take(config, all);
    let places: &[Place] = &survey.places;

    let mut headers: Vec<&str> = vec!["project", "branch", "local"];
    headers.extend(places.iter().map(Place::label));
    headers.extend(["fetched", "last commit"]);
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(survey.reports.len());
    for report in &survey.reports {
        rows.push(status_row(report, places, survey.taken));
        if branches && let Some(status) = report.standing() {
            rows.extend(status.others().map(|branch| branch_row(report, branch, places, survey.taken)));
        }
    }
    for line in simple_tabulate(rows, Some(&headers)) {
        println!("{line}");
    }

    let attention: usize = survey.attention();
    println!("\n{} projects, {attention} not where their remotes are", survey.reports.len());
    footnotes(config, &survey);
    Ok(if check && attention > 0 { ExitCode::from(EXIT_ATTENTION) } else { ExitCode::SUCCESS })
}

/// A project's row: the branch checked out.
fn status_row(report: &Report, places: &[Place], now: SystemTime) -> Vec<String> {
    let head: Option<&Branch> = report.head();
    let (fetched, committed): (String, String) = match report.standing() {
        Some(status) => (
            status.fetched.map_or_else(|| "never".to_string(), |when| ago(when, now)),
            head.map_or_else(|| NONE.to_string(), |head| ago(committed(head), now)),
        ),
        None => (NONE.to_string(), NONE.to_string()),
    };
    let mut row: Vec<String> = vec![report.project().name.clone(), report.branch_label(), report.local_label()];
    row.extend(places.iter().map(|place| report.cell(head, place)));
    row.extend([fetched, committed]);
    row
}

/// The row of a branch that is not checked out, under its project's.
fn branch_row(report: &Report, branch: &Branch, places: &[Place], now: SystemTime) -> Vec<String> {
    let mut row: Vec<String> = vec![String::new(), branch.name.clone(), String::new()];
    row.extend(places.iter().map(|place| report.cell(Some(branch), place)));
    row.extend([String::new(), ago(committed(branch), now)]);
    row
}

/* ===== fetch =============================================================== */

/**
`gitter fetch`: every remote of the projects fetched, a line each as it
ends. A host that is not there, or that nobody may be asked a passphrase
for, is said once, and its remotes passed over.
*/
fn fetch(config: &Config, names: &[String], all: bool, no_prompt: bool) -> Result<ExitCode> {
    if no_projects(config) {
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(unknown) = names.iter().find(|name| config.project(name).is_none()) {
        bail!("no project {unknown:?} in {}", config.file.display());
    }
    let survey = Survey::take(config, true);
    let wanted = |report: &&Report| match names.is_empty() {
        true => !report.project().skip && (all || !report.project().hidden),
        false => names.contains(&report.project().name),
    };
    let jobs: Vec<Job> = plan(survey.reports.iter().filter(wanted), None);
    if jobs.is_empty() {
        println!("nothing to fetch");
        return Ok(ExitCode::SUCCESS);
    }

    // ssh asks on the terminal, if there is one and it may
    let ask: Option<Ask> = (!no_prompt && stdin().is_terminal()).then_some(Ask::Terminal);
    let run_dir: Option<RunDir> = ask.and_then(|_| RunDir::create().ok());
    let state: State = State::open(state_file()).unwrap_or_else(|e| {
        eprintln!("warning: {e:#}");
        State::default()
    });
    let stop = AtomicBool::new(false);
    let tally: Mutex<Tally> = Mutex::new(Tally::default());
    let sweeper = Sweeper::new(config, &state, ask, run_dir.as_ref().map(RunDir::path), &stop);
    sweeper.run(jobs, &|event| {
        let mut tally = tally.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            Event::Host { host, state: HostState::Offline(why) } => println!("{host}: offline ({why}){}", host_note(config, &host)),
            Event::Host { host, state: HostState::Locked(why) } => println!("{host}: locked ({why})"),
            Event::Host { host, state: HostState::Asking } => println!("{host}: asking for what ssh needs"),
            Event::Job { project, remote, state: JobState::Done(brought) } => {
                tally.fetched += 1;
                match brought.is_empty() {
                    true => println!("{project}/{remote}: nothing new"),
                    false => println!("{project}/{remote}: {brought}"),
                }
            }
            Event::Job { project, remote, state: JobState::Failed(why) } => {
                tally.failed += 1;
                println!("{project}/{remote}: FAILED: {why}");
            }
            Event::Job { state: JobState::Skipped(_), .. } => tally.skipped += 1,
            Event::Note(note) => eprintln!("warning: {note}"),
            Event::Host { .. } | Event::Job { .. } | Event::Read(_) | Event::Finished => {}
        }
    });

    let Tally { fetched, failed, skipped } = tally.into_inner().unwrap_or_else(PoisonError::into_inner);
    print!("\n{fetched} fetched, {failed} failed");
    match skipped {
        0 => println!(),
        _ => println!(", {skipped} passed over (their hosts offline or locked)"),
    }
    Ok(match (failed, skipped) {
        (0, 0) => ExitCode::SUCCESS,
        (0, _) => ExitCode::from(EXIT_PARTIAL),
        _ => ExitCode::FAILURE,
    })
}

/// The word the configuration has for when `host` cannot be reached, as it is said after the reason.
fn host_note(config: &Config, host: &str) -> String {
    let note: Option<&String> = config.label_of(host).and_then(|label| config.hosts.get(label)).and_then(|host| host.note.as_ref());
    note.map_or_else(String::new, |note| format!(": {note}"))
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
