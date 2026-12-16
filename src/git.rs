// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What is asked of git, by running it: the program a person's own shell
runs, so its configuration, its URL rewrites and its idea of a repository
are theirs. Only questions answered from the repository on disk here;
nothing in this module reaches a remote.
*/

use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The program run.
const GIT: &str = "git";
/// What `git remote -v` writes after the URL a remote is fetched from.
const FETCH_MARK: &str = " (fetch)";

/// A remote of a repository, as git has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    /// The URL it is fetched from, after git's own rewrites (`insteadOf`).
    pub url: String,
}

/**
Run git in `dir` and return what it wrote, without the closing newline.
Messages in English whatever the locale, since some are read; nothing to
read from, so a question git would ask fails instead of waiting.
*/
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0").output().with_context(|| format!("cannot run {GIT}"))?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// git to be run in `dir`: in English, and with nobody to ask.
pub fn command(dir: &Path) -> Command {
    let mut command = Command::new(GIT);
    command.arg("-C").arg(dir).env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    command
}

/// The top directory of the work tree `dir` is in.
pub fn toplevel(dir: &Path) -> Result<PathBuf> {
    git(dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

/// The remotes of the repository at `dir`, in git's order.
pub fn remotes(dir: &Path) -> Result<Vec<Remote>> {
    let listed: String = git(dir, &["remote", "-v"])?;
    Ok(listed.lines().filter_map(fetch_remote).collect())
}

/// The remote a line of `git remote -v` names, if it is its fetch line.
fn fetch_remote(line: &str) -> Option<Remote> {
    let (name, rest) = line.split_once('\t')?;
    let url: &str = rest.strip_suffix(FETCH_MARK)?;
    Some(Remote { name: name.to_string(), url: url.to_string() })
}

/// The branch checked out at `dir`; [None] for a detached HEAD.
pub fn current_branch(dir: &Path) -> Option<String> {
    git(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().filter(|branch| !branch.is_empty())
}

/// The remote the branch `branch` is set to follow, if any.
pub fn upstream_remote(dir: &Path, branch: &str) -> Option<String> {
    git(dir, &["config", "--get", &format!("branch.{branch}.remote")]).ok().filter(|remote| !remote.is_empty())
}

/// The repository's own directory (`.git`, or wherever a work tree keeps it).
pub fn git_dir(dir: &Path) -> Result<PathBuf> {
    git(dir, &["rev-parse", "--absolute-git-dir"]).map(PathBuf::from)
}

/// How many commits `ours` has that `theirs` lacks, and the other way around.
pub fn ahead_behind(dir: &Path, ours: &str, theirs: &str) -> Result<(u32, u32)> {
    let counted: String = git(dir, &["rev-list", "--left-right", "--count", &format!("{ours}...{theirs}")])?;
    let both = || -> Option<(u32, u32)> {
        let (ahead, behind) = counted.split_once(char::is_whitespace)?;
        Some((ahead.trim().parse().ok()?, behind.trim().parse().ok()?))
    };
    both().with_context(|| format!("git rev-list --left-right --count wrote {counted:?}"))
}

/// The name commits are made under at `dir`, by git's configuration.
pub fn user_name(dir: &Path) -> Option<String> {
    git(dir, &["config", "--get", "user.name"]).ok().filter(|name| !name.is_empty())
}

/**
How many commits on any branch of the repository at `dir` are by one of
`authors`, and how many there are. An author is a text found in the
commit's `Name <email>` in any case, so a name covers every address it
was used with.
*/
pub fn commit_share(dir: &Path, authors: &[String]) -> Result<(u64, u64)> {
    let total: u64 = count_commits(dir, &[])?;
    if authors.is_empty() || total == 0 {
        return Ok((0, total));
    }
    let by: Vec<String> = authors.iter().map(|author| format!("--author={author}")).collect();
    let mut filter: Vec<&str> = vec!["--fixed-strings", "--regexp-ignore-case"];
    filter.extend(by.iter().map(String::as_str));
    Ok((count_commits(dir, &filter)?, total))
}

fn count_commits(dir: &Path, filter: &[&str]) -> Result<u64> {
    let mut args: Vec<&str> = vec!["rev-list", "--count", "--all"];
    args.extend(filter);
    let counted: String = git(dir, &args)?;
    counted.trim().parse().with_context(|| format!("git rev-list --count wrote {counted:?}"))
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrepo::TestRepo;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn remotes_as_git_lists_them() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        repo.remote("origin", "git@example.com:alice/foo.git");
        repo.remote("backup", "https://example.org/alice/foo.git");
        let found = remotes(repo.path()).unwrap();
        assert_eq!(found, [
            Remote { name: "backup".into(), url: "https://example.org/alice/foo.git".into() },
            Remote { name: "origin".into(), url: "git@example.com:alice/foo.git".into() },
        ]);
    }

    #[test]
    fn branch_and_toplevel() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        assert_eq!(current_branch(repo.path()).as_deref(), Some("main"));
        assert_eq!(upstream_remote(repo.path(), "main"), None);
        let sub = repo.path().join("src");
        fs::create_dir(&sub).unwrap();
        assert_eq!(toplevel(&sub).unwrap().canonicalize().unwrap(), repo.path().canonicalize().unwrap());
        assert!(toplevel(tmp.path()).is_err());
    }

    #[test]
    fn share_of_the_commits() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        assert_eq!(commit_share(repo.path(), &["Alice".to_string()]).unwrap(), (0, 0));
        repo.commit("Alice Example", "alice@example.com");
        repo.commit("Alice Example", "alice@example.org");
        repo.commit("Bob Example", "bob@example.com");
        assert_eq!(commit_share(repo.path(), &["alice example".to_string()]).unwrap(), (2, 3));
        assert_eq!(commit_share(repo.path(), &["alice@example.org".to_string(), "Bob".to_string()]).unwrap(), (2, 3));
        assert_eq!(commit_share(repo.path(), &[]).unwrap(), (0, 3));
    }
}
