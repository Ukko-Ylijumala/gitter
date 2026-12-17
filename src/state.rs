// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What the app remembers between runs, in a file of its own:

- when each remote of each project was last fetched here. git keeps one
  such time for a whole repository, and a remote that was not asked is as
  old as before whatever the others are;
- what was toggled in the TUI: a project held, a remote given another
  role. These are [laid over](State::overlay) the configuration when it
  is read, so the configuration file stays as its owner wrote it.

The file is the app's to rewrite, unlike the configuration. Two runs at
once each write what they know: the later time of a remote is kept, and
of a toggle the one written last.
*/

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use crate::config::{Config, Role};

/// Beside the file while it is written, and renamed over it when it is whole.
const PARTIAL: &str = "tmp";

/// What the file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// By project and remote: when it was last fetched, in seconds since the epoch.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fetched: BTreeMap<String, BTreeMap<String, u64>>,
    /// By project: whether it is held, whatever the configuration says.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    hold: BTreeMap<String, bool>,
    /// By project and remote: the role it was given here.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    role: BTreeMap<String, BTreeMap<String, Role>>,
}

/// The memory of this run and the file it is kept in.
#[derive(Debug, Default)]
pub struct State {
    /// None: nothing is read or written, and the memory lasts as long as the run.
    file: Option<PathBuf>,
    memory: Mutex<Memory>,
}

impl Memory {
    fn read(file: &Path) -> Result<Self> {
        match fs::read_to_string(file) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("{}: not what was written there", file.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", file.display())),
        }
    }

    /// Take from `other` the times of fetches that it knows later.
    fn merge_fetched(&mut self, other: &Self) {
        for (project, remotes) in &other.fetched {
            let (project, remotes) = (project.clone(), remotes.clone());
            let known: &mut BTreeMap<String, u64> = self.fetched.entry(project).or_default();
            for (remote, when) in remotes {
                let at: &mut u64 = known.entry(remote).or_default();
                *at = (*at).max(when);
            }
        }
    }
}

impl State {
    /**
    The memory in `file`; empty when there is no file yet. A file that
    cannot be read is an error, and not written over: see what is wrong
    with it first.
    */
    pub fn open(file: Option<PathBuf>) -> Result<Self> {
        let memory: Memory = match &file {
            Some(file) => Memory::read(file)?,
            None => Memory::default(),
        };
        Ok(Self { file, memory: Mutex::new(memory) })
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When `remote` of `project` was last fetched by this app.
    pub fn fetched(&self, project: &str, remote: &str) -> Option<SystemTime> {
        let secs: u64 = *self.memory().fetched.get(project)?.get(remote)?;
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }

    /// `remote` of `project` was fetched at `when`.
    pub fn record_fetch(&self, project: &str, remote: &str, when: SystemTime) {
        let secs: u64 = when.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
        self.memory().fetched.entry(project.to_string()).or_default().insert(remote.to_string(), secs);
    }

    /// Whether `project` is held or let go here, whatever the configuration says; none if neither.
    pub fn hold(&self, project: &str) -> Option<bool> {
        self.memory().hold.get(project).copied()
    }

    /// Hold `project`, or let it go, and write that down now.
    pub fn set_hold(&self, project: &str, hold: bool) -> Result<()> {
        self.write(|memory| _ = memory.hold.insert(project.to_string(), hold))
    }

    /// The role `remote` of `project` was given here, if it was.
    pub fn role(&self, project: &str, remote: &str) -> Option<Role> {
        self.memory().role.get(project)?.get(remote).copied()
    }

    /// Give `remote` of `project` a role, or with none take back the one given here; written down now.
    pub fn set_role(&self, project: &str, remote: &str, role: Option<Role>) -> Result<()> {
        self.write(|memory| {
            let roles: &mut BTreeMap<String, Role> = memory.role.entry(project.to_string()).or_default();
            match role {
                Some(role) => _ = roles.insert(remote.to_string(), role),
                None => _ = roles.remove(remote),
            }
            if roles.is_empty() {
                memory.role.remove(project);
            }
        })
    }

    /// What is remembered of the project `old` is of `new` from now on: it was renamed.
    pub fn rename_project(&self, old: &str, new: &str) -> Result<()> {
        self.write(|memory| {
            if let Some(times) = memory.fetched.remove(old) {
                memory.fetched.insert(new.to_string(), times);
            }
            if let Some(hold) = memory.hold.remove(old) {
                memory.hold.insert(new.to_string(), hold);
            }
            if let Some(roles) = memory.role.remove(old) {
                memory.role.insert(new.to_string(), roles);
            }
        })
    }

    /// What is remembered of `old`, a remote of `project`, is of `new` from now on; of none, forgotten.
    pub fn rename_remote(&self, project: &str, old: &str, new: Option<&str>) -> Result<()> {
        self.write(|memory| {
            let time: Option<u64> = memory.fetched.get_mut(project).and_then(|times| times.remove(old));
            let role: Option<Role> = memory.role.get_mut(project).and_then(|roles| roles.remove(old));
            if let Some(new) = new {
                if let Some(time) = time {
                    memory.fetched.entry(project.to_string()).or_default().insert(new.to_string(), time);
                }
                if let Some(role) = role {
                    memory.role.entry(project.to_string()).or_default().insert(new.to_string(), role);
                }
            }
            memory.fetched.retain(|_, times| !times.is_empty());
            memory.role.retain(|_, roles| !roles.is_empty());
        })
    }

    /// Lay what was toggled here over `config`: a project of the memory that it does not have is passed by.
    pub fn overlay(&self, config: &mut Config) {
        let memory = self.memory();
        for project in &mut config.projects {
            if let Some(hold) = memory.hold.get(&project.name) {
                project.hold = *hold;
            }
            for (remote, role) in memory.role.get(&project.name).into_iter().flatten() {
                project.remote.insert(remote.clone(), *role);
            }
        }
    }

    /// Write the memory to its file, with what another run has written there since.
    pub fn save(&self) -> Result<()> {
        self.write(|_| {})
    }

    /**
    Make `change` to what the file holds now, and write it: the toggles
    as another run left them there, the times the later of the two.
    */
    fn write(&self, change: impl FnOnce(&mut Memory)) -> Result<()> {
        let mut memory = self.memory();
        let Some(file) = &self.file else {
            change(&mut memory);
            return Ok(());
        };
        // one that cannot be read now is written over: this run read it when it began
        let mut disk: Memory = Memory::read(file).unwrap_or_else(|_| memory.clone());
        disk.merge_fetched(&memory);
        change(&mut disk);
        *memory = disk;
        let text: String = toml::to_string(&*memory).context("cannot write the state down")?;
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir).with_context(|| format!("cannot make {}", dir.display()))?;
        }
        let partial: PathBuf = file.with_extension(PARTIAL);
        fs::write(&partial, text).with_context(|| format!("cannot write {}", partial.display()))?;
        fs::rename(&partial, file).with_context(|| format!("cannot write {}", file.display()))
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use miniappkit::config::Layer;
    use tempfile::tempdir;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn remembered_from_one_run_to_the_next() {
        let dir = tempdir().unwrap();
        let file: PathBuf = dir.path().join("deep/state.toml");
        let state = State::open(Some(file.clone())).unwrap();
        assert_eq!(state.fetched("foo", "origin"), None);
        state.record_fetch("foo", "origin", at(100));
        state.record_fetch("foo", "backup", at(50));
        assert_eq!(state.fetched("foo", "origin"), Some(at(100)));
        state.save().unwrap();

        let next = State::open(Some(file.clone())).unwrap();
        assert_eq!((next.fetched("foo", "origin"), next.fetched("foo", "backup")), (Some(at(100)), Some(at(50))));
        assert_eq!(next.fetched("bar", "origin"), None);
        assert!(!file.with_extension(PARTIAL).exists());
    }

    #[test]
    fn two_runs_at_once_keep_the_later_time_of_each() {
        let dir = tempdir().unwrap();
        let file: PathBuf = dir.path().join("state.toml");
        let (one, other) = (State::open(Some(file.clone())).unwrap(), State::open(Some(file.clone())).unwrap());
        one.record_fetch("foo", "origin", at(100));
        one.record_fetch("bar", "origin", at(10));
        other.record_fetch("foo", "origin", at(90));
        other.record_fetch("foo", "backup", at(95));
        one.save().unwrap();
        other.save().unwrap();
        let read = State::open(Some(file)).unwrap();
        assert_eq!(read.fetched("foo", "origin"), Some(at(100)));
        assert_eq!((read.fetched("foo", "backup"), read.fetched("bar", "origin")), (Some(at(95)), Some(at(10))));
    }

    #[test]
    fn what_was_toggled_is_laid_over_the_configuration() {
        let dir = tempdir().unwrap();
        let file: PathBuf = dir.path().join("state.toml");
        let text = "[project.foo]\npath = \"/nowhere/foo\"\nhold = true\nremote.origin = \"sync\"\n[project.bar]\npath = \"/nowhere/bar\"\n";
        let config = || {
            let path = PathBuf::from("config.toml");
            Config::from_layers(&[Layer { path: path.clone(), text: text.to_string() }], path).unwrap()
        };
        let state = State::open(Some(file.clone())).unwrap();
        state.set_hold("foo", false).unwrap();
        state.set_hold("gone", true).unwrap();
        state.set_role("foo", "backup", Some(Role::Ignore)).unwrap();
        state.set_role("bar", "origin", Some(Role::Mirror)).unwrap();
        state.set_role("bar", "origin", None).unwrap();
        assert_eq!((state.hold("foo"), state.hold("bar")), (Some(false), None));
        assert_eq!((state.role("foo", "backup"), state.role("bar", "origin")), (Some(Role::Ignore), None));

        // written at once, and there for the next run
        let mut laid = config();
        State::open(Some(file.clone())).unwrap().overlay(&mut laid);
        let (foo, bar) = (laid.project("foo").unwrap(), laid.project("bar").unwrap());
        assert!(!foo.hold && !bar.hold);
        assert_eq!(foo.remote.get("origin"), Some(&Role::Sync), "what the file says and nothing here gainsays");
        assert_eq!(foo.remote.get("backup"), Some(&Role::Ignore));
        assert!(bar.remote.is_empty(), "a role taken back is the configuration's again");

        // a toggle of another run is not lost to a save of this one's times
        let other = State::open(Some(file.clone())).unwrap();
        other.set_hold("bar", true).unwrap();
        state.record_fetch("foo", "origin", at(7));
        state.save().unwrap();
        let read = State::open(Some(file)).unwrap();
        assert_eq!((read.hold("bar"), read.fetched("foo", "origin")), (Some(true), Some(at(7))));
    }

    #[test]
    fn no_file_and_a_file_of_something_else() {
        let nowhere = State::open(None).unwrap();
        nowhere.record_fetch("foo", "origin", at(1));
        assert!(nowhere.save().is_ok() && nowhere.fetched("foo", "origin").is_some());

        let dir = tempdir().unwrap();
        let file: PathBuf = dir.path().join("state.toml");
        fs::write(&file, "fetched = 3\n").unwrap();
        let error = State::open(Some(file)).unwrap_err();
        assert!(format!("{error:#}").contains("not what was written there"), "{error:#}");
    }
}
