// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

//! Throwaway repositories for the tests, made by git itself and blind to
//! the configuration of whoever runs them.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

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

    /// An empty commit by the author given.
    pub(crate) fn commit(&self, name: &str, email: &str) {
        let (name, email) = (format!("user.name={name}"), format!("user.email={email}"));
        self.git(&["-c", &name, "-c", &email, "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "a commit"]);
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
