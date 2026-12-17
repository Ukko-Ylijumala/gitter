// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Many remotes asked at once, a host at a time asked first whether it is
there and whether it lets the user in.

The remotes are sorted by how they are reached ([Route]): each route is
opened once, and only then are its remotes fetched or pushed to, a few at
a time. A host that cannot be reached, or will not take a key without a
passphrase nobody is there to give, costs one try and not one per remote;
its remotes are passed over, which is no failure of theirs. What happens
is told as it happens ([Event]), to whoever shows it.

A [sync](Sweeper::sync) is the same with a part before it that needs no
remote: each project's branches are brought up to what was last fetched,
and what they are then ahead by is what is pushed.

A [clone](Sweeper::clone) is of projects that are not on this machine:
each from the first of its URLs, and then its other remotes, which the
clone only gave their names, are fetched.
*/

use std::{
    collections::{BTreeMap, HashMap},
    fmt::{self, Display as FmtDisplay, Formatter},
    path::Path,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use strum::Display;

use crate::{
    config::{Config, Project, Role},
    fetch::{Fetched, Limits, Refspec, clone, fetch, push, push_tags, tags},
    git::git,
    giturl::{RemoteUrl, Transport},
    net::{Endpoint, reach},
    par::par_map,
    report::Report,
    ssh::{Agent, Ask, Auth, Target, check, unlock},
    state::State,
    sync::{Act, Left, Plan, Step, Want, integrate, plan},
    tag::{There, read_remote},
};

/// How long the user gets to answer what ssh asks.
const ASK_PATIENCE: Duration = Duration::from_secs(180);
/// How long a host found there and open is taken to stay so, unasked.
const OPEN_FOR: Duration = Duration::from_secs(60);

/* ===== types =============================================================== */

/// What is asked of a remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Fetch,
    /// Push these branches.
    Push(Vec<Refspec>),
    /// Clone the project from it, and give the clone these other remotes: name and URL.
    Clone(Vec<(String, String)>),
    /// Ask it which tags it has.
    Tags,
    /// Push these tags, and ask it which it has then.
    PushTags(Vec<String>),
}

/// Which of them a job is, for whoever counts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display)]
#[strum(serialize_all = "lowercase")]
pub enum Kind {
    Fetch,
    Push,
    Clone,
    /// Asked which tags it has.
    Tags,
}

/// Why a project is not cloned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unclonable {
    /// Something is at its path.
    Here,
    /// The configuration does not want it on this machine.
    Skipped,
    /// The configuration does not say where from.
    NoUrl,
}

/// A remote to fetch, to push to, or to clone from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job<'a> {
    pub project: &'a Project,
    pub remote: String,
    pub url: String,
    pub op: Op,
}

/// How a remote is reached: what must be open before it is asked anything.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Route {
    /// By ssh: the host must be there and take a key.
    Ssh(Target),
    /// By another protocol: the host must be there.
    Net(Endpoint),
    /// A path on this machine.
    Local,
}

/// What is known of a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostState {
    /// Being asked whether it is there.
    Probing,
    /// There, and it lets the user in.
    Up,
    /// The user is being asked what ssh needs to know.
    Asking,
    /// Not reached, and why.
    Offline(String),
    /// Reached, but it does not let the user in, and why.
    Locked(String),
}

/// Why a remote was passed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display)]
#[strum(serialize_all = "lowercase")]
pub enum Skip {
    Offline,
    Locked,
    /// The run was called off before its turn.
    Stopped,
}

/// Where a job is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    /// Done, and the branches that brought or took.
    Done(String),
    Failed(String),
    Skipped(Skip),
}

/// Something that happened in a sweep.
#[derive(Debug)]
pub enum Event<'a> {
    /// The host called `host` in the remotes' URLs is now in `state`.
    Host { host: String, state: HostState },
    Job { project: &'a str, remote: String, kind: Kind, state: JobState },
    /// A step of a sync that needs no remote was done, or was not: `what`, and why not.
    Did { project: &'a str, what: String, failed: Option<String> },
    /// Something a sync leaves as it is.
    Left(Left<'a>),
    /// A project read again after something of it changed.
    Read(Box<Report<'a>>),
    /// The tags a remote said it has.
    Tags { project: &'a str, remote: String, there: There },
    /// Something to tell the user that is none of the above.
    Note(String),
    /// The sweep is over.
    Finished,
}

/// What sweeps run with, kept from one to the next: an agent started here keeps its keys.
#[derive(Debug)]
pub struct Sweeper<'s> {
    state: &'s State,
    /// How the user is asked what ssh needs; none: nothing is asked.
    ask: Option<Ask<'s>>,
    /// Where an agent of this run's own may put its socket.
    run_dir: Option<&'s Path>,
    stop: &'s AtomicBool,
    /// The user's agent, looked for once.
    found: OnceLock<Option<Agent>>,
    /// The agent of this run's own, started when a key is to be kept and the user has none.
    started: OnceLock<Result<Agent, String>>,
    /// One question at a time.
    asking: Mutex<()>,
    /// The routes found open, and when.
    open: Mutex<HashMap<Route, Instant>>,
}

/// What one sweep works with.
struct Run<'a, 'e> {
    config: &'a Config,
    emit: &'e (dyn Fn(Event<'a>) + Sync),
    /// One at a time in a repository: two would be at each other's locks.
    repos: HashMap<&'a str, Mutex<()>>,
}

/* ===== planning ============================================================ */

impl Op {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Fetch => Kind::Fetch,
            Self::Push(_) => Kind::Push,
            Self::Clone(_) => Kind::Clone,
            Self::Tags => Kind::Tags,
            Self::PushTags(_) => Kind::Push,
        }
    }
}

impl FmtDisplay for Unclonable {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Here => "there is something at its path already",
            Self::Skipped => "the configuration skips it on this machine",
            Self::NoUrl => "the configuration has no url to clone it from",
        })
    }
}

/// The job that clones `project`: from the first of its URLs, the others the clone's other remotes.
pub fn clone_of(project: &Project) -> Result<Job<'_>, Unclonable> {
    let mut urls = project.urls.iter().map(|(name, url)| (name.clone(), url.clone()));
    match urls.next() {
        _ if project.skip => Err(Unclonable::Skipped),
        _ if project.path.exists() => Err(Unclonable::Here),
        None => Err(Unclonable::NoUrl),
        Some((remote, url)) => Ok(Job { project, remote, url, op: Op::Clone(urls.collect()) }),
    }
}

impl Route {
    pub fn of(url: &str) -> Self {
        let url: RemoteUrl = RemoteUrl::parse(url);
        match (Target::of(&url), &url.host, url.port()) {
            (Some(target), _, _) => Self::Ssh(target),
            (None, Some(host), Some(port)) if url.transport != Transport::Local => Self::Net(Endpoint { host: host.clone(), port }),
            _ => Self::Local,
        }
    }

    /// The host as the remotes' URLs name it; none for a path.
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::Ssh(target) => Some(&target.host),
            Self::Net(endpoint) => Some(&endpoint.host),
            Self::Local => None,
        }
    }
}

/**
The jobs that fetch the remotes of the projects of `reports`: every remote
that is not ignored, or of those only the one called `remote`.
*/
pub fn fetches<'a, 'r>(reports: impl IntoIterator<Item = &'r Report<'a>>, remote: Option<&str>) -> Vec<Job<'a>>
where
    'a: 'r,
{
    let mut jobs: Vec<Job> = Vec::new();
    for report in reports {
        for found in report.item.checkout.remotes() {
            if found.role != Role::Ignore && remote.is_none_or(|name| name == found.name) {
                jobs.push(Job { project: report.project(), remote: found.name.clone(), url: found.url.clone(), op: Op::Fetch });
            }
        }
    }
    jobs
}

/// The fetches that tell a sync as `want` has it what it needs to know: of the remotes it is about.
pub fn fetches_for<'a, 'r>(reports: impl IntoIterator<Item = &'r Report<'a>>, want: &Want) -> Vec<Job<'a>>
where
    'a: 'r,
{
    let mut jobs: Vec<Job> = Vec::new();
    for report in reports {
        for found in report.item.checkout.remotes().iter().filter(|found| want.takes(&found.name, found.role)) {
            jobs.push(Job { project: report.project(), remote: found.name.clone(), url: found.url.clone(), op: Op::Fetch });
        }
    }
    jobs
}

/// The jobs that do the pushes among `steps`, the branches for one remote of a project in one job.
fn pushes<'a>(report: &Report<'a>, steps: &[Step<'a>]) -> Vec<Job<'a>> {
    let mut jobs: Vec<Job> = Vec::new();
    for step in steps.iter().filter(|step| step.act == Act::Push) {
        let spec = Refspec { branch: step.branch.clone(), theirs: step.theirs.clone() };
        if let Some(Job { op: Op::Push(specs), .. }) = jobs.iter_mut().find(|job| job.remote == step.remote) {
            specs.push(spec);
        } else if let Some(found) = report.item.checkout.remotes().iter().find(|found| found.name == step.remote) {
            jobs.push(Job { project: step.project, remote: step.remote.clone(), url: found.url.clone(), op: Op::Push(vec![spec]) });
        }
    }
    jobs
}

/* ===== the sweep =========================================================== */

impl<'s> Sweeper<'s> {
    pub fn new(state: &'s State, ask: Option<Ask<'s>>, run_dir: Option<&'s Path>, stop: &'s AtomicBool) -> Self {
        Self {
            state,
            ask,
            run_dir,
            stop,
            found: OnceLock::new(),
            started: OnceLock::new(),
            asking: Mutex::new(()),
            open: Mutex::new(HashMap::new()),
        }
    }

    /// The agent the programs are to use, if it is not simply the one the environment names.
    fn agent(&self) -> Option<&Agent> {
        self.started.get().and_then(|started| started.as_ref().ok()).or_else(|| self.found.get_or_init(Agent::find).as_ref())
    }

    /// An agent to keep a key in: the user's, else one started now.
    fn keeper(&self) -> Result<&Agent, String> {
        if let Some(agent) = self.agent() {
            return Ok(agent);
        }
        let start = || match self.run_dir {
            Some(dir) => Agent::start(dir).map_err(|e| format!("no ssh agent, and none could be started: {e:#}")),
            None => Err("no ssh agent to keep a key in".to_string()),
        };
        self.started.get_or_init(start).as_ref().map_err(String::clone)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /**
    Run `jobs` to their ends, telling `emit` what happens. Returns when
    all are done, passed over or, the run called off, left.
    */
    pub fn run<'a>(&self, config: &'a Config, jobs: Vec<Job<'a>>, emit: &(dyn Fn(Event<'a>) + Sync)) {
        self.routes(config, jobs, emit);
        emit(Event::Finished);
    }

    /**
    Bring the `projects` and their remotes level, as far as `want` goes
    and as they stand by what was last fetched: a sync that is to know
    what the remotes have now comes after a [run](Self::run) of their
    [fetches]. What needs no remote is done first, each project by itself;
    then what each is ahead by is pushed.
    */
    pub fn sync<'a>(&self, config: &'a Config, projects: &[&'a Project], want: &Want, emit: &(dyn Fn(Event<'a>) + Sync)) {
        let jobs: Vec<Job> = par_map(projects, |project| self.settle(config, project, want, emit)).into_iter().flatten().collect();
        self.routes(config, jobs, emit);
        emit(Event::Finished);
    }

    /**
    Clone the `projects` that can be ([clone_of]), each from the first of
    its URLs; then fetch the other remotes of those that were, so that
    where their branches stand against them is known too.
    */
    pub fn clone<'a>(&self, config: &'a Config, projects: &[&'a Project], emit: &(dyn Fn(Event<'a>) + Sync)) {
        let jobs: Vec<Job> = projects.iter().filter_map(|project| clone_of(project).ok()).collect();
        let cloned: Vec<(&'a Project, String)> = jobs.iter().map(|job| (job.project, job.remote.clone())).collect();
        self.routes(config, jobs, emit);

        let mut others: Vec<Job> = Vec::new();
        for (project, from) in cloned {
            let report: Report = Report::of(config, project);
            others.extend(fetches([&report], None).into_iter().filter(|job| job.remote != from));
        }
        if !others.is_empty() && !self.stopped() {
            self.routes(config, others, emit);
        }
        emit(Event::Finished);
    }

    /// The part of a project's sync that needs no remote; the pushes that are to follow it.
    fn settle<'a>(&self, config: &'a Config, project: &'a Project, want: &Want, emit: &(dyn Fn(Event<'a>) + Sync)) -> Vec<Job<'a>> {
        let mut report: Report = Report::of(config, project);
        let first: Plan = plan(&report, want);
        let mut moved: bool = false;
        for step in first.steps.iter().filter(|step| step.act != Act::Push) {
            if self.stopped() {
                break;
            }
            let failed: Option<String> = integrate(step).err();
            moved |= failed.is_none();
            let what: String = if failed.is_none() { step.done() } else { step.to_string() };
            emit(Event::Did { project: &project.name, what, failed });
        }
        if moved {
            report = Report::of(config, project);
        }
        // as it stands now: nothing is pushed on the strength of a step that may not have gone through
        let left: Vec<Left> = plan(&report, &Want { resolve: None, ..want.clone() }).left;
        let jobs: Vec<Job> = match self.stopped() {
            true => Vec::new(),
            false => pushes(&report, &plan(&report, &Want { pull: false, resolve: None, ..want.clone() }).steps),
        };
        if moved {
            emit(Event::Read(Box::new(report)));
        }
        left.into_iter().for_each(|left| emit(Event::Left(left)));
        jobs
    }

    /// The jobs sorted by how their remotes are reached, and each route's done by itself.
    fn routes<'a>(&self, config: &'a Config, jobs: Vec<Job<'a>>, emit: &(dyn Fn(Event<'a>) + Sync)) {
        let mut run = Run { config, emit, repos: HashMap::new() };
        let mut routes: BTreeMap<Route, Vec<Job>> = BTreeMap::new();
        let fetching: bool = jobs.iter().any(|job| matches!(job.op, Op::Fetch | Op::Clone(_)));
        for job in jobs {
            run.tell(&job, JobState::Queued);
            run.repos.entry(&job.project.name).or_default();
            routes.entry(Route::of(&job.url)).or_default().push(job);
        }
        let run = &run;
        thread::scope(|scope| {
            for (route, jobs) in routes {
                scope.spawn(move || self.route(run, &route, jobs));
            }
        });
        if fetching && let Err(e) = self.state.save() {
            emit(Event::Note(format!("the times of these fetches will not be remembered: {e:#}")));
        }
    }

    /// The jobs of one route: opened once, then a few at a time.
    fn route<'a>(&self, run: &Run<'a, '_>, route: &Route, jobs: Vec<Job<'a>>) {
        if let Err(skip) = self.open(run, route) {
            for job in jobs {
                run.tell(&job, JobState::Skipped(skip));
            }
            return;
        }
        let workers: usize = run.config.settings.jobs_per_host.min(jobs.len());
        let queue = Mutex::new(jobs.into_iter());
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let next: Option<Job> = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                        let Some(job) = next else { break };
                        self.one(run, job);
                    }
                });
            }
        });
    }

    /// Whether `route` was found open a moment ago.
    fn is_open(&self, route: &Route) -> bool {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.get(route).is_some_and(|when| when.elapsed() < OPEN_FOR)
    }

    /// Whether what is on `route` can be asked: its host there, and letting the user in.
    fn open(&self, run: &Run, route: &Route) -> Result<(), Skip> {
        let Some(host) = route.host() else { return Ok(()) };
        let tell = |state: HostState| (run.emit)(Event::Host { host: host.to_string(), state });
        let up = || {
            self.open.lock().unwrap_or_else(PoisonError::into_inner).insert(route.clone(), Instant::now());
            tell(HostState::Up);
            Ok(())
        };
        let offline = |why: String| {
            tell(HostState::Offline(why));
            Err(Skip::Offline)
        };
        let locked = |why: &str| {
            tell(HostState::Locked(why.to_string()));
            Err(Skip::Locked)
        };
        let settings = &run.config.settings;
        let connect: Duration = settings.connect_timeout;
        if self.is_open(route) {
            return up();
        }

        tell(HostState::Probing);
        let endpoint: Endpoint = match route {
            Route::Ssh(target) => target.endpoint(),
            Route::Net(endpoint) => endpoint.clone(),
            Route::Local => return Ok(()),
        };
        if let Err(why) = reach(&endpoint, connect) {
            return offline(why.to_string());
        }
        let Route::Ssh(target) = route else { return up() };

        let stop: Option<&AtomicBool> = Some(self.stop);
        let first: Auth = check(target, connect, self.agent(), stop);
        let auth: Auth = match (&first, self.ask) {
            (Auth::Denied | Auth::HostKey, Some(ask)) => {
                tell(HostState::Asking);
                let _turn = self.asking.lock().unwrap_or_else(PoisonError::into_inner);
                match self.keeper() {
                    Ok(agent) => unlock(target, ask, agent, settings.key_lifetime, connect, ASK_PATIENCE, stop),
                    Err(why) => return locked(&why),
                }
            }
            (Auth::Denied, None) => return locked("a key needs its passphrase, and nothing is asked"),
            (Auth::HostKey, None) => return locked("the host's key is not known, and nothing is asked"),
            _ => first,
        };
        match auth {
            Auth::Ok => up(),
            Auth::Denied => locked("the host takes none of the keys"),
            Auth::HostKey => locked("the host's key is not trusted"),
            Auth::Failed(why) => offline(why),
        }
    }

    /// One remote fetched, pushed to or cloned from, and its project read again.
    fn one<'a>(&self, run: &Run<'a, '_>, job: Job<'a>) {
        let project: &'a Project = job.project;
        let _repo = run.repos.get(project.name.as_str()).map(|repo| repo.lock().unwrap_or_else(PoisonError::into_inner));
        if self.stopped() {
            return run.tell(&job, JobState::Skipped(Skip::Stopped));
        }
        run.tell(&job, JobState::Running);
        let settings = &run.config.settings;
        let timeout: Duration = match job.op {
            Op::Fetch | Op::Tags => settings.fetch_timeout,
            Op::Push(_) | Op::PushTags(_) => settings.push_timeout,
            Op::Clone(_) => settings.clone_timeout,
        };
        let limits = Limits { connect_timeout: settings.connect_timeout, timeout, agent: self.agent(), stop: Some(self.stop) };
        let ended: Fetched = match &job.op {
            Op::Fetch => fetch(&project.path, &job.remote, limits),
            Op::Push(specs) => push(&project.path, &job.remote, specs, limits),
            Op::Clone(others) => {
                let ended: Fetched = clone(&job.url, &job.remote, &project.path, limits);
                if matches!(ended, Fetched::Done(_)) {
                    for (name, url) in others {
                        if let Err(e) = git(&project.path, &["remote", "add", name, url]) {
                            (run.emit)(Event::Note(format!("{}: cloned, but without its remote {name}: {e:#}", project.name)));
                        }
                    }
                }
                ended
            }
            Op::Tags => self.tags_there(run, &job, limits),
            Op::PushTags(names) => match push_tags(&project.path, &job.remote, names, limits) {
                // what it has now is what it says, not what was sent
                Fetched::Done(took) => match self.tags_there(run, &job, limits) {
                    Fetched::Done(_) => Fetched::Done(took),
                    other => other,
                },
                other => other,
            },
        };
        match ended {
            Fetched::Done(branches) => {
                if matches!(job.op, Op::Fetch | Op::Clone(_)) {
                    self.state.record_fetch(&project.name, &job.remote, SystemTime::now());
                }
                run.tell(&job, JobState::Done(branches));
                if !matches!(job.op, Op::Tags | Op::PushTags(_)) {
                    (run.emit)(Event::Read(Box::new(Report::of(run.config, project))));
                }
            }
            Fetched::Denied => run.tell(&job, JobState::Failed("permission denied".to_string())),
            Fetched::Unreachable(why) | Fetched::Failed(why) => run.tell(&job, JobState::Failed(why)),
            Fetched::TimedOut => run.tell(&job, JobState::Failed(format!("no end after {} s", timeout.as_secs()))),
            Fetched::Stopped => run.tell(&job, JobState::Skipped(Skip::Stopped)),
        }
    }
}

impl Sweeper<'_> {
    /// The remote of `job` asked which tags it has, and what it said told.
    fn tags_there<'a>(&self, run: &Run<'a, '_>, job: &Job<'a>, limits: Limits) -> Fetched {
        match tags(&job.project.path, &job.remote, limits) {
            Ok(listed) => {
                (run.emit)(Event::Tags { project: &job.project.name, remote: job.remote.clone(), there: read_remote(&listed) });
                Fetched::Done(String::new())
            }
            Err(ended) => ended,
        }
    }
}

impl<'a> Run<'a, '_> {
    /// Say where `job` is.
    fn tell(&self, job: &Job<'a>, state: JobState) {
        (self.emit)(Event::Job { project: &job.project.name, remote: job.remote.clone(), kind: job.op.kind(), state });
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        report::Survey,
        status::Standing,
        sync::Resolve,
        testrepo::{Rig, TestRepo},
    };
    use miniappkit::config::Layer;
    use std::path::PathBuf;
    use tempfile::{TempDir, tempdir};

    fn config_of(text: String) -> Config {
        let file = PathBuf::from("config.toml");
        Config::from_layers(&[Layer { path: file.clone(), text }], file).unwrap()
    }

    /// A port of this machine that nothing listens on: a privileged one whose service nobody runs.
    const CLOSED_PORT: u16 = 1;

    /// Run a sweep of every remote of `config`'s projects; what it told, in words.
    fn sweep(config: &Config, state: &State) -> Vec<String> {
        let stop = AtomicBool::new(false);
        let told: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let survey = Survey::take(config, true);
        Sweeper::new(state, None, None, &stop).run(config, fetches(&survey.reports, None), &|event| {
            let line: String = match event {
                Event::Host { host, state } => format!("host {host}: {state:?}"),
                Event::Job { project, remote, state, .. } => format!("{project}/{remote}: {state:?}"),
                Event::Did { project, what, failed } => format!("{project}: {what}: {failed:?}"),
                Event::Left(left) => format!("{}: left: {left}", left.project.name),
                Event::Read(report) => format!("read {}", report.project().name),
                Event::Tags { project, remote, there } => format!("{project}/{remote}: {} tags", there.len()),
                Event::Note(note) => format!("note {note}"),
                Event::Finished => "finished".to_string(),
            };
            told.lock().unwrap().push(line);
        });
        told.into_inner().unwrap()
    }

    /// `foo` and `bar` cloned from an origin each, and something pushed to both origins from elsewhere.
    fn two_behind(tmp: &TempDir) -> Config {
        let mut text = String::new();
        for name in ["foo", "bar"] {
            let origin = TestRepo::bare(&tmp.path().join(format!("{name}.git")));
            let url: String = origin.path().display().to_string();
            let (here, there) = (TestRepo::init(&tmp.path().join(name)), TestRepo::init(&tmp.path().join(format!("{name}-there"))));
            for repo in [&here, &there] {
                repo.remote("origin", &url);
            }
            there.work();
            there.git(&["push", "-q", "-u", "origin", "main"]);
            here.git(&["pull", "-q", "origin", "main"]);
            here.git(&["branch", "-q", "--set-upstream-to=origin/main", "main"]);
            there.work();
            there.git(&["push", "-q", "origin", "main"]);
            text.push_str(&format!("[project.{name}]\npath = \"{}\"\n", here.path().display()));
        }
        config_of(text)
    }

    #[test]
    fn a_remote_says_which_tags_it_has_and_takes_the_ones_it_lacks() {
        let rig = Rig::new();
        rig.here.git(&["tag", "v1"]);
        // not one with a message: git may be set to send those along with what they are of
        rig.here.git(&["tag", "v2"]);
        let (state, stop) = (State::default(), AtomicBool::new(false));
        let url: String = rig.origin.path().display().to_string();
        // what the origin said it has, each time it said
        let said = |op: Op| -> Vec<Vec<String>> {
            let seen: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
            let job = Job { project: &rig.config.projects[0], remote: "origin".to_string(), url: url.clone(), op };
            Sweeper::new(&state, None, None, &stop).run(&rig.config, vec![job], &|event| {
                if let Event::Tags { there, .. } = event {
                    let mut names: Vec<String> = there.into_keys().collect();
                    names.sort_unstable();
                    seen.lock().unwrap().push(names);
                }
            });
            seen.into_inner().unwrap()
        };
        assert_eq!(said(Op::Tags), [Vec::<String>::new()]);
        assert_eq!(said(Op::PushTags(vec!["v1".to_string()])), [["v1"]]);
        assert_eq!(said(Op::PushTags(vec!["v2".to_string()])), [["v1", "v2"]]);
        assert!(state.fetched("foo", "origin").is_none(), "nothing was fetched");
    }

    #[test]
    fn every_remote_is_fetched_and_its_project_read_again() {
        let tmp = tempdir().unwrap();
        let config = two_behind(&tmp);
        let state = State::open(Some(tmp.path().join("state.toml"))).unwrap();
        let behind = |config: &Config| -> Vec<Standing> {
            Survey::take(config, true).reports.iter().map(|report| report.head().unwrap().against[0].standing).collect()
        };
        assert_eq!(behind(&config), [Standing::InSync, Standing::InSync], "as far as the last fetch knew");

        let told = sweep(&config, &state);
        for name in ["foo", "bar"] {
            let of_it: Vec<&str> = told.iter().filter(|line| line.contains(name)).map(String::as_str).collect();
            assert_eq!(
                of_it,
                [
                    format!("{name}/origin: Queued"),
                    format!("{name}/origin: Running"),
                    format!("{name}/origin: Done(\"main\")"),
                    format!("read {name}"),
                ]
            );
        }
        assert_eq!(told.last().map(String::as_str), Some("finished"));
        assert!(!told.iter().any(|line| line.starts_with("host") || line.starts_with("note")), "{told:#?}");
        assert_eq!(behind(&config), [Standing::Behind(1), Standing::Behind(1)]);

        // remembered, and the file written
        assert!(state.fetched("foo", "origin").is_some() && state.fetched("foo", "backup").is_none());
        assert!(State::open(Some(tmp.path().join("state.toml"))).unwrap().fetched("bar", "origin").is_some());
    }

    #[test]
    fn a_host_that_is_not_there_costs_one_try_and_fails_nothing() {
        let tmp = tempdir().unwrap();
        let port: u16 = CLOSED_PORT;
        let mut text = String::new();
        for name in ["foo", "bar", "baz"] {
            let repo = TestRepo::init(&tmp.path().join(name));
            repo.remote("origin", &format!("ssh://git@127.0.0.1:{port}/alice/{name}.git"));
            repo.remote("web", &format!("https://127.0.0.1:{port}/alice/{name}.git"));
            text.push_str(&format!("[project.{name}]\npath = \"{}\"\n", repo.path().display()));
        }
        let config = config_of(text);
        let told = sweep(&config, &State::default());

        let hosts: Vec<&String> = told.iter().filter(|line| line.starts_with("host")).collect();
        assert_eq!(hosts.len(), 4, "asked once by ssh and once by https: {told:#?}");
        assert_eq!(hosts.iter().filter(|line| line.as_str() == "host 127.0.0.1: Offline(\"connection refused\")").count(), 2);
        for name in ["foo", "bar", "baz"] {
            for remote in ["origin", "web"] {
                assert!(told.contains(&format!("{name}/{remote}: Skipped(Offline)")), "{told:#?}");
            }
        }
        assert!(!told.iter().any(|line| line.contains("Running") || line.contains("Failed")), "{told:#?}");
    }

    #[test]
    fn how_a_remote_is_reached() {
        let target = |user: &str, host: &str| Target { user: Some(user.to_string()), host: host.to_string(), port: None };
        assert_eq!(Route::of("git@example.com:alice/foo.git"), Route::Ssh(target("git", "example.com")));
        assert_eq!(Route::of("https://example.com/alice/foo.git"), Route::Net(Endpoint { host: "example.com".to_string(), port: 443 }));
        assert_eq!(Route::of("/srv/git/foo.git"), Route::Local);
        assert_eq!(Route::of("git@example.com:alice/foo.git"), Route::of("git@example.com:bob/bar.git"), "one host, one route");
        assert_eq!((Route::of("../foo").host(), Route::of("git://example.com/foo").host()), (None, Some("example.com")));
    }

    #[test]
    fn only_the_remote_asked_for_and_none_that_is_ignored() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        for name in ["origin", "backup", "old"] {
            repo.remote(name, &format!("git@example.com:alice/{name}.git"));
        }
        let config = config_of(format!("[project.foo]\npath = \"{}\"\nremote.old = \"ignore\"\n", repo.path().display()));
        let survey = Survey::take(&config, true);
        let names = |jobs: Vec<Job>| -> Vec<String> { jobs.into_iter().map(|job| job.remote).collect() };
        assert_eq!(names(fetches(&survey.reports, None)), ["backup", "origin"]);
        assert_eq!(names(fetches(&survey.reports, Some("origin"))), ["origin"]);
        assert!(fetches(&survey.reports, Some("old")).is_empty());
    }

    /// What a run told, in words, the readings left out.
    fn told_by(run: impl FnOnce(&(dyn Fn(Event) + Sync))) -> Vec<String> {
        let told: Mutex<Vec<String>> = Mutex::new(Vec::new());
        run(&|event| {
            let line: String = match event {
                Event::Job { remote, kind, state: JobState::Done(branches), .. } => format!("{kind} {remote}: {branches}"),
                Event::Job { remote, kind, state: JobState::Failed(why), .. } => format!("{kind} {remote} FAILED: {why}"),
                Event::Did { what, failed: None, .. } => what,
                Event::Did { what, failed: Some(why), .. } => format!("{what} FAILED: {why}"),
                Event::Left(left) => format!("left: {left}"),
                Event::Finished => "finished".to_string(),
                _ => return,
            };
            told.lock().unwrap().push(line);
        });
        told.into_inner().unwrap()
    }

    fn synced(rig: &Rig, want: &Want) -> Vec<String> {
        let (state, stop) = (State::default(), AtomicBool::new(false));
        let sweeper = Sweeper::new(&state, None, None, &stop);
        let projects: Vec<&Project> = rig.config.projects.iter().collect();
        told_by(|emit| sweeper.sync(&rig.config, &projects, want, emit))
    }

    #[test]
    fn a_sync_brings_what_is_there_here_and_what_is_here_everywhere() {
        let rig = Rig::new();
        rig.pushed_there(2);
        rig.here.git(&["checkout", "-q", "-b", "topic"]);
        rig.here.work();
        rig.here.git(&["push", "-q", "-u", "origin", "topic"]);
        rig.here.work();
        rig.here.git(&["checkout", "-q", "main"]);
        rig.fetch();

        // to the remotes it is synced with: the mirror is not touched
        let told = synced(&rig, &Want::SYNC);
        assert_eq!(told, ["main: fast-forwarded 2 from origin", "push origin: topic", "finished"]);
        assert_eq!(rig.here.rev("main"), rig.there.rev("main"));
        assert_eq!(rig.origin.rev("topic"), rig.here.rev("topic"));
        assert_ne!(rig.backup.rev("main"), rig.here.rev("main"));

        // and to the mirror when asked: both branches in one push
        assert_eq!(synced(&rig, &Want::LEAVE), ["push backup: main, topic", "finished"]);
        assert_eq!(rig.backup.rev("main"), rig.here.rev("main"));
        assert_eq!(rig.backup.rev("topic"), rig.here.rev("topic"));
        assert_eq!(synced(&rig, &Want::LEAVE), ["finished"], "level: nothing to do");
        assert!(!rig.report().needs_attention());
    }

    #[test]
    fn what_a_sync_does_not_do_is_said_and_nothing_is_pushed_on_a_step_that_failed() {
        let rig = Rig::new();
        rig.there.change("README", "theirs\n");
        rig.there.git(&["push", "-q", "origin", "main"]);
        rig.here.change("README", "mine\n");
        rig.fetch();
        let diverged = "left: main on origin: diverged: a rebase or a merge is yours to choose";
        assert_eq!(synced(&rig, &Want::SYNC), [diverged, "finished"]);

        let (mine, theirs): (String, String) = (rig.here.rev("main"), rig.origin.rev("main"));
        let told = synced(&rig, &Want { resolve: Some(Resolve::Rebase), ..Want::SYNC });
        assert!(told[0].starts_with("main: rebase onto origin/main FAILED: ") && told[0].ends_with("(taken back)"), "{told:?}");
        assert_eq!(told[1..], [diverged, "finished"]);
        assert_eq!((rig.here.rev("main"), rig.origin.rev("main")), (mine, theirs));
    }

    #[test]
    fn a_rebase_that_goes_through_is_pushed() {
        let rig = Rig::new();
        rig.pushed_there(1);
        rig.here.change("notes", "mine\n");
        rig.fetch();
        let told = synced(&rig, &Want { resolve: Some(Resolve::Rebase), mirrors: true, ..Want::SYNC });
        assert_eq!(told, ["main: rebased onto origin/main", "push backup: main", "push origin: main", "finished"]);
        assert_eq!(rig.origin.rev("main"), rig.here.rev("main"));
        assert_eq!(rig.here.rev("main~1"), rig.there.rev("main"));
    }

    #[test]
    fn a_project_that_is_not_here_is_cloned_with_all_its_remotes() {
        let rig = Rig::new();
        rig.here.work();
        rig.here.git(&["push", "-q", "origin", "main"]);
        let tmp = tempdir().unwrap();
        let (origin, backup) = (rig.origin.path().display(), rig.backup.path().display());
        let config = config_of(format!(
            "[project.foo]\npath = \"{0}/src/foo\"\nurl = {{ origin = \"{origin}\", backup = \"{backup}\" }}\n\
             [project.here]\npath = \"{0}\"\nurl = \"{origin}\"\n\
             [project.nowhere]\npath = \"{0}/nowhere\"\n\
             [project.unwanted]\npath = \"{0}/unwanted\"\nurl = \"{origin}\"\nskip = true\n",
            tmp.path().display()
        ));
        let why = |name: &str| clone_of(config.project(name).unwrap()).err();
        assert_eq!(
            (why("foo"), why("here"), why("nowhere"), why("unwanted")),
            (None, Some(Unclonable::Here), Some(Unclonable::NoUrl), Some(Unclonable::Skipped))
        );

        let state = State::open(Some(tmp.path().join("state.toml"))).unwrap();
        let stop = AtomicBool::new(false);
        let projects: Vec<&Project> = config.projects.iter().collect();
        let told = told_by(|emit| Sweeper::new(&state, None, None, &stop).clone(&config, &projects, emit));
        assert_eq!(told, ["clone origin: ", "fetch backup: main", "finished"]);

        // as the other machine has it: on main, which follows origin, a commit ahead of the mirror
        let report = Report::of(&config, config.project("foo").unwrap());
        let head = report.head().expect("a branch checked out");
        let standings: Vec<(&str, Role, Standing)> = head.against.iter().map(|a| (a.remote.as_str(), a.role, a.standing)).collect();
        assert_eq!(standings, [("backup", Role::Mirror, Standing::Ahead(1)), ("origin", Role::Sync, Standing::InSync)]);
        assert_eq!(git(&config.projects[0].path, &["rev-parse", "main"]).unwrap(), rig.here.rev("main"));
        assert!(state.fetched("foo", "origin").is_some() && state.fetched("foo", "backup").is_some());
        assert!(!tmp.path().join("nowhere").exists() && !tmp.path().join("unwanted").exists());
    }

    #[test]
    fn a_sync_called_off_pushes_nothing() {
        let rig = Rig::new();
        rig.here.work();
        let (state, stop) = (State::default(), AtomicBool::new(true));
        let sweeper = Sweeper::new(&state, None, None, &stop);
        let projects: Vec<&Project> = rig.config.projects.iter().collect();
        assert_eq!(told_by(|emit| sweeper.sync(&rig.config, &projects, &Want::SYNC, emit)), ["finished"]);
        assert_ne!(rig.origin.rev("main"), rig.here.rev("main"));
    }
}
