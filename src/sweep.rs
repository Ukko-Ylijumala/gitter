// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Many remotes fetched at once, a host at a time asked first whether it is
there and whether it lets the user in.

The remotes are sorted by how they are reached ([Route]): each route is
opened once, and only then are its remotes fetched, a few at a time. A
host that cannot be reached, or will not take a key without a passphrase
nobody is there to give, costs one try and not one per remote; its
remotes are passed over, which is no failure of theirs. What happens is
told as it happens ([Event]), to whoever shows it.
*/

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime},
};
use strum::Display;

use crate::{
    config::{Config, Project, Role},
    fetch::{Fetched, Limits, fetch},
    giturl::{RemoteUrl, Transport},
    net::{Endpoint, reach},
    report::Report,
    ssh::{Agent, Ask, Auth, Target, check, unlock},
    state::State,
};

/// How long the user gets to answer what ssh asks.
const ASK_PATIENCE: Duration = Duration::from_secs(180);

/* ===== types =============================================================== */

/// A remote to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job<'a> {
    pub project: &'a Project,
    pub remote: String,
    pub url: String,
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
    /// Fetched, and what that brought.
    Done(String),
    Failed(String),
    Skipped(Skip),
}

/// Something that happened in a sweep.
#[derive(Debug)]
pub enum Event<'a> {
    /// The host called `host` in the remotes' URLs is now in `state`.
    Host { host: String, state: HostState },
    Job { project: &'a str, remote: String, state: JobState },
    /// A project read again after a fetch of one of its remotes.
    Read(Box<Report<'a>>),
    /// Something to tell the user that is none of the above.
    Note(String),
    /// The sweep is over.
    Finished,
}

/// What sweeps run with, kept from one to the next: an agent started here keeps its keys.
#[derive(Debug)]
pub struct Sweeper<'a> {
    config: &'a Config,
    state: &'a State,
    /// How the user is asked what ssh needs; none: nothing is asked.
    ask: Option<Ask<'a>>,
    /// Where an agent of this run's own may put its socket.
    run_dir: Option<&'a Path>,
    stop: &'a AtomicBool,
    /// The user's agent, looked for once.
    found: OnceLock<Option<Agent>>,
    /// The agent of this run's own, started when a key is to be kept and the user has none.
    started: OnceLock<Result<Agent, String>>,
    /// One question at a time.
    asking: Mutex<()>,
}

/* ===== planning ============================================================ */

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
pub fn plan<'a, 'r>(reports: impl IntoIterator<Item = &'r Report<'a>>, remote: Option<&str>) -> Vec<Job<'a>>
where
    'a: 'r,
{
    let mut jobs: Vec<Job> = Vec::new();
    for report in reports {
        for found in report.item.checkout.remotes() {
            if found.role != Role::Ignore && remote.is_none_or(|name| name == found.name) {
                jobs.push(Job { project: report.project(), remote: found.name.clone(), url: found.url.clone() });
            }
        }
    }
    jobs
}

/* ===== the sweep =========================================================== */

impl<'a> Sweeper<'a> {
    pub fn new(config: &'a Config, state: &'a State, ask: Option<Ask<'a>>, run_dir: Option<&'a Path>, stop: &'a AtomicBool) -> Self {
        Self { config, state, ask, run_dir, stop, found: OnceLock::new(), started: OnceLock::new(), asking: Mutex::new(()) }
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
    pub fn run(&self, jobs: Vec<Job<'a>>, emit: &(dyn Fn(Event<'a>) + Sync)) {
        let mut routes: BTreeMap<Route, Vec<Job>> = BTreeMap::new();
        let mut repos: HashMap<&str, Mutex<()>> = HashMap::new();
        for job in jobs {
            emit(Event::Job { project: &job.project.name, remote: job.remote.clone(), state: JobState::Queued });
            repos.entry(&job.project.name).or_default();
            routes.entry(Route::of(&job.url)).or_default().push(job);
        }
        thread::scope(|scope| {
            for (route, jobs) in routes {
                let repos = &repos;
                scope.spawn(move || self.route(&route, jobs, repos, emit));
            }
        });
        if let Err(e) = self.state.save() {
            emit(Event::Note(format!("the times of these fetches will not be remembered: {e:#}")));
        }
        emit(Event::Finished);
    }

    /// The jobs of one route: opened once, then a few at a time.
    fn route(&self, route: &Route, jobs: Vec<Job<'a>>, repos: &HashMap<&str, Mutex<()>>, emit: &(dyn Fn(Event<'a>) + Sync)) {
        if let Err(skip) = self.open(route, emit) {
            for job in jobs {
                emit(Event::Job { project: &job.project.name, remote: job.remote, state: JobState::Skipped(skip) });
            }
            return;
        }
        let workers: usize = self.config.settings.jobs_per_host.min(jobs.len());
        let queue = Mutex::new(jobs.into_iter());
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let next: Option<Job> = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                        let Some(job) = next else { break };
                        self.one(job, repos, emit);
                    }
                });
            }
        });
    }

    /// Whether what is on `route` can be fetched: its host there, and letting the user in.
    fn open(&self, route: &Route, emit: &(dyn Fn(Event<'a>) + Sync)) -> Result<(), Skip> {
        let Some(host) = route.host() else { return Ok(()) };
        let tell = |state: HostState| emit(Event::Host { host: host.to_string(), state });
        let offline = |why: String| {
            tell(HostState::Offline(why));
            Err(Skip::Offline)
        };
        let locked = |why: &str| {
            tell(HostState::Locked(why.to_string()));
            Err(Skip::Locked)
        };
        let connect: Duration = self.config.settings.connect_timeout;

        tell(HostState::Probing);
        let endpoint: Endpoint = match route {
            Route::Ssh(target) => target.endpoint(),
            Route::Net(endpoint) => endpoint.clone(),
            Route::Local => return Ok(()),
        };
        if let Err(why) = reach(&endpoint, connect) {
            return offline(why.to_string());
        }
        let Route::Ssh(target) = route else {
            tell(HostState::Up);
            return Ok(());
        };

        let stop: Option<&AtomicBool> = Some(self.stop);
        let first: Auth = check(target, connect, self.agent(), stop);
        let auth: Auth = match (&first, self.ask) {
            (Auth::Denied | Auth::HostKey, Some(ask)) => {
                tell(HostState::Asking);
                let _turn = self.asking.lock().unwrap_or_else(PoisonError::into_inner);
                match self.keeper() {
                    Ok(agent) => unlock(target, ask, agent, self.config.settings.key_lifetime, connect, ASK_PATIENCE, stop),
                    Err(why) => return locked(&why),
                }
            }
            (Auth::Denied, None) => return locked("a key needs its passphrase, and nothing is asked"),
            (Auth::HostKey, None) => return locked("the host's key is not known, and nothing is asked"),
            _ => first,
        };
        match auth {
            Auth::Ok => {
                tell(HostState::Up);
                Ok(())
            }
            Auth::Denied => locked("the host takes none of the keys"),
            Auth::HostKey => locked("the host's key is not trusted"),
            Auth::Failed(why) => offline(why),
        }
    }

    /// One remote fetched, and its project read again.
    fn one(&self, job: Job<'a>, repos: &HashMap<&str, Mutex<()>>, emit: &(dyn Fn(Event<'a>) + Sync)) {
        let project: &'a Project = job.project;
        let tell = |state: JobState| emit(Event::Job { project: &project.name, remote: job.remote.clone(), state });
        // two fetches into one repository would be at each other's locks
        let _repo = repos.get(project.name.as_str()).map(|repo| repo.lock().unwrap_or_else(PoisonError::into_inner));
        if self.stopped() {
            return tell(JobState::Skipped(Skip::Stopped));
        }
        tell(JobState::Running);
        let settings = &self.config.settings;
        let limits = Limits {
            connect_timeout: settings.connect_timeout,
            timeout: settings.fetch_timeout,
            agent: self.agent(),
            stop: Some(self.stop),
        };
        match fetch(&project.path, &job.remote, limits) {
            Fetched::Done(brought) => {
                self.state.record_fetch(&project.name, &job.remote, SystemTime::now());
                tell(JobState::Done(brought));
                emit(Event::Read(Box::new(Report::of(self.config, project))));
            }
            Fetched::Denied => tell(JobState::Failed("permission denied".to_string())),
            Fetched::Unreachable(why) | Fetched::Failed(why) => tell(JobState::Failed(why)),
            Fetched::TimedOut => tell(JobState::Failed(format!("no end after {} s", settings.fetch_timeout.as_secs()))),
            Fetched::Stopped => tell(JobState::Skipped(Skip::Stopped)),
        }
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{report::Survey, status::Standing, testrepo::TestRepo};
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
        Sweeper::new(config, state, None, None, &stop).run(plan(&survey.reports, None), &|event| {
            let line: String = match event {
                Event::Host { host, state } => format!("host {host}: {state:?}"),
                Event::Job { project, remote, state } => format!("{project}/{remote}: {state:?}"),
                Event::Read(report) => format!("read {}", report.project().name),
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
        assert_eq!(names(plan(&survey.reports, None)), ["backup", "origin"]);
        assert_eq!(names(plan(&survey.reports, Some("origin"))), ["origin"]);
        assert!(plan(&survey.reports, Some("old")).is_empty());
    }
}
