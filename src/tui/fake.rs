// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
A configuration and a survey made up for the tests of the TUI: five
projects in every state the view tells apart, with no repository behind
any of them.

- `gamma`, in no group: `master` four commits behind `origin` on work,
  and a branch `topic` that has diverged;
- `alpha` in tools: in sync with `origin` on forge, its mirror `backup`
  on work three commits short;
- `beta` in tools: a path changed and one untracked, one commit to push
  to forge;
- `delta` in libs: hidden, in sync;
- `epsilon` in libs: not cloned here.
*/

use miniappkit::config::Layer;
use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

use crate::{
    config::{Config, Role},
    inventory::{Checkout, Item, Place, RemoteInfo},
    report::{Report, Survey},
    status::{Against, Branch, Change, Local, Standing, Status},
};

static CONFIG: &str = r#"
[host.forge]
match = ["example.com"]
[host.work]
match = ["git.example.org"]

[project.gamma]
path = "/nowhere/gamma"
[project.alpha]
path = "/nowhere/alpha"
group = "tools"
[project.beta]
path = "/nowhere/beta"
group = "tools"
[project.delta]
path = "/nowhere/delta"
group = "libs"
hidden = true
[project.epsilon]
path = "/nowhere/epsilon"
group = "libs"
url = "git@example.com:alice/epsilon.git"
"#;

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// The moment the survey was taken, in seconds since the epoch.
const TAKEN: u64 = 1_800_000_000;

/// When the made-up survey was taken: the `now` to draw it at.
pub fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(TAKEN)
}

pub fn config() -> Config {
    let file = PathBuf::from("config.toml");
    Config::from_layers(&[Layer { path: file.clone(), text: CONFIG.to_string() }], file).unwrap()
}

fn remote(name: &str, host: &str, label: &str, role: Role) -> RemoteInfo {
    RemoteInfo {
        name: name.to_string(),
        url: format!("git@{host}:alice/project.git"),
        place: Place::Host(label.to_string()),
        role,
    }
}

fn change(staged: char, unstaged: char, path: &str) -> Change {
    Change { staged, unstaged, unmerged: false, path: path.to_string(), from: None }
}

fn forge(role: Role) -> RemoteInfo {
    remote("origin", "example.com", "forge", role)
}

fn work(name: &str, role: Role) -> RemoteInfo {
    remote(name, "git.example.org", "work", role)
}

/// A branch whose last commit is `days` old, standing as `against` says of each remote.
fn branch(name: &str, head: bool, days: u64, against: &[(&RemoteInfo, Standing)]) -> Branch {
    Branch {
        name: name.to_string(),
        head,
        upstream: against.first().map(|(remote, _)| remote.name.clone()),
        committed: i64::try_from(TAKEN - days * DAY).unwrap(),
        against: against
            .iter()
            .map(|(remote, standing)| Against { remote: remote.name.clone(), role: remote.role, standing: *standing, theirs: name.to_string() })
            .collect(),
    }
}

fn ready<'a>(config: &'a Config, name: &str, remotes: Vec<RemoteInfo>, branches: Vec<Branch>, local: Local) -> Report<'a> {
    // an hour ago, from every remote
    let fetched_from: Vec<String> = remotes.iter().map(|remote| remote.name.clone()).collect();
    let checkout = Checkout::Ready { branch: branches.first().map(|branch| branch.name.clone()), remotes };
    let fetched: Option<SystemTime> = Some(now() - Duration::from_secs(HOUR));
    Report {
        item: Item { project: config.project(name).unwrap(), checkout, warnings: Vec::new() },
        status: Some(Ok(Status { branches, local, fetched, fetched_from })),
    }
}

/// The survey of [config]'s projects, as the module says they are.
pub fn survey(config: &Config) -> Survey<'_> {
    let (origin, backup) = (forge(Role::Sync), work("backup", Role::Mirror));
    let upstream = work("origin", Role::Sync);
    let clean = Local::default;
    let reports: Vec<Report> = vec![
        ready(
            config,
            "gamma",
            vec![upstream.clone()],
            vec![
                branch("master", true, 9, &[(&upstream, Standing::Behind(4))]),
                branch("topic", false, 30, &[(&upstream, Standing::Diverged { ahead: 2, behind: 1 })]),
            ],
            clean(),
        ),
        ready(
            config,
            "alpha",
            vec![origin.clone(), backup.clone()],
            vec![branch("main", true, 2, &[(&origin, Standing::InSync), (&backup, Standing::Ahead(3))])],
            clean(),
        ),
        ready(
            config,
            "beta",
            vec![origin.clone()],
            vec![branch("main", true, 1, &[(&origin, Standing::Ahead(1))])],
            Local { changes: vec![change(' ', 'M', "src/lib.rs"), change('?', '?', "notes.txt")], ..clean() },
        ),
        ready(config, "delta", vec![origin.clone()], vec![branch("main", true, 5, &[(&origin, Standing::InSync)])], clean()),
        Report {
            item: Item { project: config.project("epsilon").unwrap(), checkout: Checkout::Missing, warnings: Vec::new() },
            status: None,
        },
    ];
    let places: Vec<Place> = vec![Place::Host("forge".to_string()), Place::Host("work".to_string())];
    Survey { reports, places, taken: now() }
}

/// The same, with the branch checked out of the first project diverged from its remote.
pub fn diverged(config: &Config) -> Survey<'_> {
    let upstream = work("origin", Role::Sync);
    let mut survey = survey(config);
    let main = branch("main", true, 1, &[(&upstream, Standing::Diverged { ahead: 2, behind: 1 })]);
    survey.reports[0] = ready(config, "gamma", vec![upstream], vec![main], Local::default());
    survey
}
