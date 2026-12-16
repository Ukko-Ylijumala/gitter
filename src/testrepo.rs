// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

//! Throwaway repositories for the tests, made by git itself and blind to
//! the configuration of whoever runs them.

use miniappkit::config::Layer;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use tempfile::{TempDir, tempdir};

use crate::{config::Config, report::Report};

/// Who makes the commits of the tests.
const NAME: &str = "Alice Example";
const EMAIL: &str = "alice@example.com";

/// How many commits the tests have made, for telling them apart.
static COMMITS: AtomicUsize = AtomicUsize::new(0);

/// A repository in a directory of the test's.
pub(crate) struct TestRepo {
    path: PathBuf,
}

impl TestRepo {
    /// A new repository at `path`, on a branch `main`, with no commits.
    pub(crate) fn init(path: &Path) -> Self {
        fs::create_dir_all(path).unwrap();
        let repo = Self { path: path.to_path_buf() };
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn remote(&self, name: &str, url: &str) {
        self.git(&["remote", "add", name, url]);
    }

    /// A bare repository at `path`, to be a remote of others.
    pub(crate) fn bare(path: &Path) -> Self {
        fs::create_dir_all(path).unwrap();
        let repo = Self { path: path.to_path_buf() };
        repo.git(&["init", "-q", "--bare", "-b", "main"]);
        repo
    }

    /// One more empty commit on the branch checked out, by nobody in particular.
    pub(crate) fn work(&self) {
        self.commit(NAME, EMAIL);
    }

    /// A commit that makes `file` say `text`.
    pub(crate) fn change(&self, file: &str, text: &str) {
        fs::write(self.path.join(file), text).unwrap();
        self.git(&["add", file]);
        self.work();
    }

    /// The commit `name` is, in full.
    pub(crate) fn rev(&self, name: &str) -> String {
        let out = Command::new("git").arg("-C").arg(&self.path).args(["rev-parse", name]).output().unwrap();
        assert!(out.status.success(), "no {name} in {}", self.path.display());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /**
    Commits made here by git on its own, as a rebase or a merge makes
    them, are by somebody too, signed by nobody, and whatever whoever
    runs the tests has told git of rebases is not heard.
    */
    pub(crate) fn settle(&self) {
        for (key, value) in [("user.name", NAME), ("user.email", EMAIL), ("commit.gpgsign", "false"), ("rebase.autoStash", "false")] {
            self.git(&["config", key, value]);
        }
    }

    /**
    An empty commit by the author given. Each has a message of its own:
    two alike made within a second on the same parent would be one commit.
    */
    pub(crate) fn commit(&self, name: &str, email: &str) {
        let (name, email) = (format!("user.name={name}"), format!("user.email={email}"));
        let message: String = format!("commit {}", COMMITS.fetch_add(1, Ordering::Relaxed));
        self.git(&["-c", &name, "-c", &email, "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", &message]);
    }

    pub(crate) fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.path)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

/**
A project `foo` as two machines have it: `here`, on `main`, which follows
`origin` and has a second remote `backup`; and `there`, another clone of
the origin. All four are level, with one commit.
*/
pub(crate) struct Rig {
    pub(crate) here: TestRepo,
    pub(crate) there: TestRepo,
    pub(crate) origin: TestRepo,
    pub(crate) backup: TestRepo,
    pub(crate) config: Config,
    _tmp: TempDir,
}

impl Rig {
    pub(crate) fn new() -> Self {
        Self::with("")
    }

    /// The same, with `extra` lines in the project's table.
    pub(crate) fn with(extra: &str) -> Self {
        let tmp = tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        let (origin, backup) = (TestRepo::bare(&at("origin.git")), TestRepo::bare(&at("backup.git")));
        let (here, there) = (TestRepo::init(&at("foo")), TestRepo::init(&at("there")));
        for repo in [&here, &there] {
            repo.settle();
            repo.remote("origin", &origin.path().display().to_string());
        }
        here.remote("backup", &backup.path().display().to_string());
        here.change("README", "one\n");
        here.git(&["push", "-q", "-u", "origin", "main"]);
        here.git(&["push", "-q", "backup", "main"]);
        there.git(&["pull", "-q", "origin", "main"]);
        there.git(&["branch", "-q", "--set-upstream-to=origin/main", "main"]);

        let text: String = format!("[project.foo]\npath = \"{}\"\n{extra}", here.path().display());
        let file = PathBuf::from("config.toml");
        let config = Config::from_layers(&[Layer { path: file.clone(), text }], file).unwrap();
        Self { here, there, origin, backup, config, _tmp: tmp }
    }

    /// The other machine makes `commits` and pushes them to the origin.
    pub(crate) fn pushed_there(&self, commits: usize) {
        (0..commits).for_each(|_| self.there.work());
        self.there.git(&["push", "-q", "origin", "main"]);
    }

    /// What every remote has now is known here.
    pub(crate) fn fetch(&self) {
        self.here.git(&["fetch", "-q", "--all", "--prune"]);
    }

    /// The project as it stands here.
    pub(crate) fn report(&self) -> Report<'_> {
        Report::of(&self.config, &self.config.projects[0])
    }
}
