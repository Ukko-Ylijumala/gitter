// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What the app remembers between runs, in a file of its own: when each
remote of each project was last fetched here. git keeps one such time for
a whole repository, and a remote that was not asked is as old as before
whatever the others are.

The file is the app's to rewrite, unlike the configuration. Two runs at
once each write what they know: the later time of a remote is kept.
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

/// Beside the file while it is written, and renamed over it when it is whole.
const PARTIAL: &str = "tmp";

/// What the file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// By project and remote: when it was last fetched, in seconds since the epoch.
    fetched: BTreeMap<String, BTreeMap<String, u64>>,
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

    /// Take from `other` what it knows later.
    fn merge(&mut self, other: Self) {
        for (project, remotes) in other.fetched {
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

    /// Write the memory to its file, with what another run has written there since.
    pub fn save(&self) -> Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut memory = self.memory();
        // one that cannot be read now is written over: this run read it when it began
        memory.merge(Memory::read(file).unwrap_or_default());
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
