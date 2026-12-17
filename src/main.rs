// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use gitter::{
    args::{Cli, Cmd, Which},
    askpass::{ASKPASS_ENV, carry},
    config::{Config, NewProject, OnDiverged, Project, Role, Urls, render_project, render_urls},
    edit::Files,
    git,
    inventory::{Checkout, Place},
    paths::{RunDir, abbreviate_home, state_file},
    report::{DETACHED, NONE, Report, Survey, ago, committed},
    scan::{ScanOpts, scan, sources},
    ssh::Ask,
    state::State,
    status::{Branch, Standing},
    sweep::{Event, HostState, Job, JobState, Kind, Sweeper, clone_of, fetches, fetches_for},
    sync::{Plan, Resolve, Want, plan},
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

/// The exit status of `status --check` when something needs attention, and of a sync that left something.
const EXIT_ATTENTION: u8 = 2;
/// The exit status when nothing failed, but not all was done: a host was offline or locked.
const EXIT_PARTIAL: u8 = 3;

/// How a run went, in numbers.
#[derive(Debug, Default)]
struct Tally {
    cloned: usize,
    fetched: usize,
    /// Steps done that needed no remote.
    moved: usize,
    pushed: usize,
    failed: usize,
    /// Things left as they are, each for its reason.
    left: usize,
    /// Remotes passed over: their hosts offline or locked.
    skipped: usize,
}

/// What a command that talks to remotes runs with.
struct Session {
    ask: Option<Ask<'static>>,
    run_dir: Option<RunDir>,
    stop: AtomicBool,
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
    let base: Config = Config::load(cli.config.as_deref())?;
    let (state, state_error): (State, Option<String>) = match State::open(state_file()) {
        Ok(state) => (state, None),
        Err(e) => (State::default(), Some(format!("{e:#}"))),
    };
    // what was toggled in the TUI counts wherever the configuration does
    let mut config: Config = base.clone();
    state.overlay(&mut config);
    let (config, state) = (&config, &state);
    if cli.cmd.is_some() && let Some(error) = &state_error {
        eprintln!("warning: {error}");
    }
    let no_prompt: bool = cli.no_prompt;
    match cli.cmd {
        // a pipe or a file gets the table: there is no terminal to draw on
        None if !stdout().is_terminal() => print_status(config, false, false, false),
        None if no_projects(config) => Ok(ExitCode::SUCCESS),
        None => tui::run(&base, state, state_error, no_prompt).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Status { all, branches, check }) => print_status(config, all, branches, check),
        Some(Cmd::Fetch { projects, all }) => fetch(config, state, &projects, all, no_prompt),
        Some(Cmd::Sync { which, mirrors, rebase, merge }) => {
            let resolve: Option<Resolve> = match (rebase, merge, config.settings.on_diverged) {
                (true, _, _) | (false, false, OnDiverged::Rebase) => Some(Resolve::Rebase),
                (_, true, _) | (false, false, OnDiverged::Merge) => Some(Resolve::Merge),
                (false, false, OnDiverged::Ask) => None,
            };
            sync(config, state, &which, Want { mirrors, resolve, ..Want::SYNC }, false, no_prompt)
        }
        Some(Cmd::Arrive { which }) => sync(config, state, &which, Want::ARRIVE, false, no_prompt),
        Some(Cmd::Leave { which }) => sync(config, state, &which, Want::LEAVE, true, no_prompt),
        Some(Cmd::Clone { which }) => clone(config, state, &which, no_prompt),
        Some(Cmd::Urls) => print_urls(config).map(|()| ExitCode::SUCCESS),
        Some(Cmd::List { all }) => list(config, all).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Scan { roots, owner, author, depth }) => {
            print_scan(config, &roots, &ScanOpts { depth, owners: owner, authors: author }).map(|()| ExitCode::SUCCESS)
        }
        Some(Cmd::Add { path, name, group, hidden }) => add(config, path.as_deref(), name, group, hidden).map(|()| ExitCode::SUCCESS),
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

/* ===== fetch and sync ====================================================== */

impl Tally {
    /// The numbers in words, those that are nothing left out.
    fn summary(&self) -> String {
        let counted = [
            (self.cloned, "cloned"),
            (self.fetched, "fetched"),
            (self.moved, "updated here"),
            (self.pushed, "pushed"),
            (self.failed, "failed"),
            (self.left, "left as they are"),
            (self.skipped, "passed over (their hosts offline or locked)"),
        ];
        let parts: Vec<String> = counted.iter().filter(|(n, _)| *n > 0).map(|(n, word)| format!("{n} {word}")).collect();
        if parts.is_empty() { "nothing to do".to_string() } else { parts.join(", ") }
    }

    /// The exit status they come to: a failure before something left, that before a host not reached.
    fn exit(&self) -> ExitCode {
        match (self.failed, self.left, self.skipped) {
            (0, 0, 0) => ExitCode::SUCCESS,
            (0, 0, _) => ExitCode::from(EXIT_PARTIAL),
            (0, _, _) => ExitCode::from(EXIT_ATTENTION),
            _ => ExitCode::FAILURE,
        }
    }
}

impl Session {
    /// ssh asks on the terminal, if there is one and it may.
    fn new(no_prompt: bool) -> Self {
        let ask: Option<Ask> = (!no_prompt && stdin().is_terminal()).then_some(Ask::Terminal);
        Self { ask, run_dir: ask.and_then(|_| RunDir::create().ok()), stop: AtomicBool::new(false) }
    }

    fn sweeper<'s>(&'s self, state: &'s State) -> Sweeper<'s> {
        Sweeper::new(state, self.ask, self.run_dir.as_ref().map(RunDir::path), &self.stop)
    }
}

/// Whether the configuration has every project of `names`; which it lacks, if not.
fn known(config: &Config, names: &[String]) -> Result<()> {
    match names.iter().find(|name| config.project(name).is_none()) {
        Some(unknown) => bail!("no project {unknown:?} in {}", config.file.display()),
        None => Ok(()),
    }
}

/// The projects a command is of: those named, else all that are not skipped, nor hidden unless `all`.
fn chosen<'a>(config: &'a Config, names: &[String], all: bool) -> Result<Vec<Report<'a>>> {
    known(config, names)?;
    let wanted = |report: &Report| match names.is_empty() {
        true => !report.project().skip && (all || !report.project().hidden),
        false => names.contains(&report.project().name),
    };
    Ok(Survey::take(config, true).reports.into_iter().filter(wanted).collect())
}

/// Say what happened in a line, and count it.
fn told(config: &Config, tally: &Mutex<Tally>, event: Event) {
    let mut tally = tally.lock().unwrap_or_else(PoisonError::into_inner);
    match event {
        Event::Host { host, state: HostState::Offline(why) } => println!("{host}: offline ({why}){}", host_note(config, &host)),
        Event::Host { host, state: HostState::Locked(why) } => println!("{host}: locked ({why})"),
        Event::Host { host, state: HostState::Asking } => println!("{host}: asking for what ssh needs"),
        Event::Job { project, remote, kind: Kind::Fetch, state: JobState::Done(brought) } => {
            tally.fetched += 1;
            match brought.is_empty() {
                true => println!("{project}/{remote}: nothing new"),
                false => println!("{project}/{remote}: {brought}"),
            }
        }
        Event::Job { project, remote, kind: Kind::Push, state: JobState::Done(took) } => {
            tally.pushed += 1;
            match took.is_empty() {
                true => println!("{project}/{remote}: had it all"),
                false => println!("{project}/{remote}: pushed {took}"),
            }
        }
        Event::Job { project, remote, kind: Kind::Clone, state: JobState::Done(_) } => {
            tally.cloned += 1;
            println!("{project}: cloned from {remote}");
        }
        Event::Job { project, remote, kind, state: JobState::Failed(why) } => {
            tally.failed += 1;
            println!("{project}/{remote}: {kind} FAILED: {why}");
        }
        Event::Job { state: JobState::Skipped(_), .. } => tally.skipped += 1,
        Event::Did { project, what, failed: None } => {
            tally.moved += 1;
            println!("{project}: {what}");
        }
        Event::Did { project, what, failed: Some(why) } => {
            tally.failed += 1;
            println!("{project}: {what}: FAILED: {why}");
        }
        Event::Left(left) => {
            tally.left += 1;
            println!("{}: left: {left}", left.project.name);
        }
        Event::Note(note) => eprintln!("warning: {note}"),
        Event::Host { .. } | Event::Job { .. } | Event::Read(_) | Event::Finished => {}
    }
}

/**
`gitter fetch`: every remote of the projects fetched, a line each as it
ends. A host that is not there, or that nobody may be asked a passphrase
for, is said once, and its remotes passed over.
*/
fn fetch(config: &Config, state: &State, names: &[String], all: bool, no_prompt: bool) -> Result<ExitCode> {
    if no_projects(config) {
        return Ok(ExitCode::SUCCESS);
    }
    let reports: Vec<Report> = chosen(config, names, all)?;
    let jobs: Vec<Job> = fetches(&reports, None);
    if jobs.is_empty() {
        println!("nothing to fetch");
        return Ok(ExitCode::SUCCESS);
    }
    let session = Session::new(no_prompt);
    let tally: Mutex<Tally> = Mutex::new(Tally::default());
    session.sweeper(state).run(config, jobs, &|event| told(config, &tally, event));

    let tally: Tally = tally.into_inner().unwrap_or_else(PoisonError::into_inner);
    println!("\n{}", tally.summary());
    Ok(tally.exit())
}

/**
`gitter sync`, `arrive` and `leave`: the remotes `want` is about are
fetched, then the projects brought level with them as far as it goes, a
line for each thing done and each thing left. When `leaving`, what is
still only on this machine afterwards is listed, and counts as left.
*/
fn sync(config: &Config, state: &State, which: &Which, want: Want, leaving: bool, no_prompt: bool) -> Result<ExitCode> {
    if no_projects(config) {
        return Ok(ExitCode::SUCCESS);
    }
    let reports: Vec<Report> = chosen(config, &which.projects, which.all)?;
    // one asked for by name is pushed though it is held
    let want = Want { held: !which.projects.is_empty(), ..want };
    let session = Session::new(no_prompt);
    let sweeper: Sweeper = session.sweeper(state);
    let tally: Mutex<Tally> = Mutex::new(Tally::default());

    let jobs: Vec<Job> = fetches_for(&reports, &want);
    if !jobs.is_empty() {
        sweeper.run(config, jobs, &|event| told(config, &tally, event));
    }
    let projects: Vec<&Project> = reports.iter().filter(|report| report.status.is_some()).map(Report::project).collect();
    if which.dry_run {
        return Ok(would(config, &projects, &want));
    }
    sweeper.sync(config, &projects, &want, &|event| told(config, &tally, event));

    let mut tally: Tally = tally.into_inner().unwrap_or_else(PoisonError::into_inner);
    println!("\n{}", tally.summary());
    if leaving {
        tally.left = tally.left.max(only_here(config, &projects));
    }
    Ok(tally.exit())
}

/// What a sync would do, as the projects stand, and nothing done.
fn would(config: &Config, projects: &[&Project], want: &Want) -> ExitCode {
    let (mut steps, mut left): (usize, usize) = (0, 0);
    for project in projects {
        let plan: Plan = plan(&Report::of(config, project), want);
        for step in &plan.steps {
            println!("{}: would: {step}", project.name);
        }
        for item in &plan.left {
            println!("{}: left: {item}", project.name);
        }
        steps += plan.steps.len();
        left += plan.left.len();
    }
    println!("\n{steps} to do, {left} left as they are; nothing was done");
    if left > 0 { ExitCode::from(EXIT_ATTENTION) } else { ExitCode::SUCCESS }
}

/// List what the projects have that no remote they are synced with has; how many have any.
fn only_here(config: &Config, projects: &[&Project]) -> usize {
    let mut lines: Vec<String> = Vec::new();
    for project in projects {
        let report = Report::of(config, project);
        let Some(status) = report.standing().filter(|status| status.needs_attention()) else { continue };
        let mut parts: Vec<String> = Vec::new();
        for (n, word) in [(status.local.dirty(), "changed"), (status.local.stashes, "stashed")] {
            if n > 0 {
                parts.push(format!("{n} {word}"));
            }
        }
        if let Some(busy) = status.local.busy {
            parts.push(format!("in a {busy}"));
        }
        for branch in &status.branches {
            let behind = branch.against.iter().filter(|against| against.role == Role::Sync && against.standing != Standing::InSync);
            parts.extend(behind.map(|against| format!("{} {} on {}", branch.name, against.standing, against.remote)));
        }
        lines.push(format!("  {}: {}", project.name, parts.join(", ")));
    }
    match lines.is_empty() {
        true => println!("nothing is only on this machine"),
        false => println!("still only on this machine:\n{}", lines.join("\n")),
    }
    lines.len()
}

/* ===== clone =============================================================== */

/**
`gitter clone`: the projects named, or all that are not on this machine,
cloned from where the configuration says, each with all the remotes it
names. One that cannot be is said, and counts as left.
*/
fn clone(config: &Config, state: &State, which: &Which, no_prompt: bool) -> Result<ExitCode> {
    if no_projects(config) {
        return Ok(ExitCode::SUCCESS);
    }
    known(config, &which.projects)?;
    let asked = |project: &&Project| match which.projects.is_empty() {
        true => !project.skip && (which.all || !project.hidden) && !project.path.exists(),
        false => which.projects.contains(&project.name),
    };
    let mut tally = Tally::default();
    let mut projects: Vec<&Project> = Vec::new();
    for project in config.projects.iter().filter(asked) {
        match clone_of(project) {
            Ok(job) => {
                if which.dry_run {
                    println!("{}: would: clone from {} ({}) into {}", project.name, job.remote, job.url, abbreviate_home(&project.path));
                }
                projects.push(project);
            }
            Err(why) => {
                tally.left += 1;
                println!("{}: left: {why}", project.name);
            }
        }
    }
    if which.dry_run {
        println!("\n{} to clone, {} left as they are; nothing was done", projects.len(), tally.left);
        return Ok(tally.exit());
    }
    if projects.is_empty() && tally.left == 0 {
        println!("every project is on this machine");
        return Ok(ExitCode::SUCCESS);
    }

    let tally: Mutex<Tally> = Mutex::new(tally);
    if !projects.is_empty() {
        let session = Session::new(no_prompt);
        session.sweeper(state).clone(config, &projects, &|event| told(config, &tally, event));
    }
    let tally: Tally = tally.into_inner().unwrap_or_else(PoisonError::into_inner);
    println!("\n{}", tally.summary());
    Ok(tally.exit())
}

/**
`gitter urls`: for each project that is here, the URLs of its remotes as
a `[project.*]` table, unless the configuration has them so already. For
a file the configuration includes: what it says of a project itself goes
over that.
*/
fn print_urls(config: &Config) -> Result<()> {
    let (mut written, mut same): (usize, usize) = (0, 0);
    for project in config.projects.iter().filter(|project| !project.skip && project.path.exists()) {
        let Ok(remotes) = git::remotes(&project.path) else { continue };
        let Some(urls) = sources(&project.path, &remotes) else { continue };
        if urls.clone().named() == project.urls {
            same += 1;
            continue;
        }
        if written > 0 {
            println!();
        }
        print!("{}", render_urls(&project.name, &urls)?);
        written += 1;
    }
    eprintln!("URLs written for {written}; {same} more have theirs in {} already", config.file.display());
    Ok(())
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

    let url: Option<Urls> = sources(&top, &git::remotes(&top)?);
    let project = NewProject { path: abbreviate_home(&top), group, hidden, url };
    let mut files = Files::open(config)?;
    files.add_project(&name, &project)?;
    files.save()?;
    println!("added {name:?} ({}) to {}", project.path, config.file.display());
    Ok(())
}
