// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
One remote of one repository fetched, by git, within a time limit and
without a question: what ssh would ask has been asked before
([crate::ssh::unlock]), and a fetch that still needs to ask fails.
*/

use std::{
    env,
    path::Path,
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

use crate::{
    git::git,
    proc::{End, Finished, detached, run},
    ssh::{AGENT_ENV, Agent},
};

const GIT: &str = "git";
/// The ssh git runs: this, or what the repository's `core.sshCommand` says, or plain ssh.
const SSH_COMMAND_ENV: &str = "GIT_SSH_COMMAND";
const SSH_COMMAND_KEY: &str = "core.sshCommand";
const SSH: &str = "ssh";
/// What ssh writes when the host takes none of the keys.
static DENIED: &str = "Permission denied";
/// What git and ssh write when the host was not reached at all.
static UNREACHED: [&str; 7] = [
    "Could not resolve host",
    "Connection timed out",
    "Connection refused",
    "Network is unreachable",
    "No route to host",
    "Connection reset",
    "Connection closed by",
];

/// How a fetch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// The remote's side is as of now; what git said it brought, if anything.
    Done(String),
    /// The host takes none of the keys usable without a question.
    Denied,
    /// The host was not reached; what was said of it.
    Unreachable(String),
    /// git failed some other way; what it said.
    Failed(String),
    TimedOut,
    /// The run was called off.
    Stopped,
}

/// The limits of a fetch and what it runs with.
#[derive(Debug, Clone, Copy)]
pub struct Limits<'a> {
    pub connect_timeout: Duration,
    pub timeout: Duration,
    /// The agent whose keys ssh may use; none for the one the environment names.
    pub agent: Option<&'a Agent>,
    pub stop: Option<&'a AtomicBool>,
}

/// The ssh command for a fetch in `dir`: the user's own, told not to ask and not to wait long.
fn ssh_command(dir: &Path, connect_timeout: Duration) -> String {
    let own: String = env::var(SSH_COMMAND_ENV)
        .ok()
        .or_else(|| git(dir, &["config", "--get", SSH_COMMAND_KEY]).ok())
        .filter(|command| !command.trim().is_empty())
        .unwrap_or_else(|| SSH.to_string());
    format!("{own} -o BatchMode=yes -o ConnectTimeout={}", connect_timeout.as_secs().max(1))
}

/// Fetch `remote` into the repository at `dir`.
pub fn fetch(dir: &Path, remote: &str, limits: Limits) -> Fetched {
    let mut command = Command::new(GIT);
    command
        .arg("-C")
        .arg(dir)
        .args(["fetch", "--no-progress", remote])
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(SSH_COMMAND_ENV, ssh_command(dir, limits.connect_timeout));
    if let Some(agent) = limits.agent {
        command.env(AGENT_ENV, agent.socket());
    }
    match run(detached(&mut command), limits.timeout, limits.stop) {
        Ok(done) => classify(&done),
        Err(e) => Fetched::Failed(format!("cannot run {GIT}: {e}")),
    }
}

fn classify(done: &Finished) -> Fetched {
    match done.end {
        End::Exited(Some(0)) => Fetched::Done(brought(&done.stderr)),
        End::TimedOut => Fetched::TimedOut,
        End::Stopped => Fetched::Stopped,
        End::Exited(_) if done.stderr.contains(DENIED) => Fetched::Denied,
        End::Exited(_) => {
            let why: &str = done.stderr.lines().map(str::trim).find(|line| UNREACHED.iter().any(|word| line.contains(word))).unwrap_or("");
            match why.is_empty() {
                true => Fetched::Failed(reason(done)),
                false => Fetched::Unreachable(why.to_string()),
            }
        }
    }
}

/// Why git failed, in its words: the first line it marked fatal, else the last it wrote.
fn reason(done: &Finished) -> String {
    let fatal: Option<&str> = done.stderr.lines().find_map(|line| line.trim().strip_prefix("fatal: "));
    fatal.unwrap_or(done.last_word()).to_string()
}

/// What a fetch brought, from the lines git wrote of it: `main -> origin/main`, comma between.
fn brought(stderr: &str) -> String {
    let refs: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.split_once(" -> "))
        .filter_map(|(before, _)| before.split_whitespace().last())
        .collect();
    refs.join(", ")
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrepo::TestRepo;
    use tempfile::tempdir;

    const LIMITS: Limits = Limits { connect_timeout: Duration::from_secs(5), timeout: Duration::from_secs(60), agent: None, stop: None };

    fn ended(code: i32, stderr: &str) -> Finished {
        Finished { end: End::Exited(Some(code)), stdout: String::new(), stderr: stderr.to_string() }
    }

    #[test]
    fn what_another_clone_pushed_is_fetched() {
        let tmp = tempdir().unwrap();
        let origin = TestRepo::bare(&tmp.path().join("origin.git"));
        let url: String = origin.path().display().to_string();
        let (here, there) = (TestRepo::init(&tmp.path().join("here")), TestRepo::init(&tmp.path().join("there")));
        for repo in [&here, &there] {
            repo.remote("origin", &url);
        }
        here.work();
        here.git(&["push", "-q", "-u", "origin", "main"]);
        assert_eq!(fetch(there.path(), "origin", LIMITS), Fetched::Done("main".to_string()));
        assert_eq!(fetch(there.path(), "origin", LIMITS), Fetched::Done(String::new()), "nothing new");
        assert_eq!(git(there.path(), &["rev-parse", "origin/main"]).unwrap(), git(here.path(), &["rev-parse", "main"]).unwrap());
    }

    #[test]
    fn a_remote_that_is_not_there_fails_in_gits_words() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        repo.remote("origin", &tmp.path().join("gone.git").display().to_string());
        let Fetched::Failed(why) = fetch(repo.path(), "origin", LIMITS) else { panic!("it cannot have worked") };
        assert!(why.contains("does not appear to be a git repository"), "{why}");
        assert!(matches!(fetch(repo.path(), "nosuch", LIMITS), Fetched::Failed(_)));
    }

    #[test]
    fn what_git_said_of_a_fetch_that_failed() {
        let denied = "git@example.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";
        assert_eq!(classify(&ended(128, denied)), Fetched::Denied);
        let dns = "ssh: Could not resolve hostname example.com: Temporary failure in name resolution\nfatal: Could not read from remote repository.\n";
        assert_eq!(
            classify(&ended(128, dns)),
            Fetched::Unreachable("ssh: Could not resolve hostname example.com: Temporary failure in name resolution".to_string())
        );
        let https = "fatal: unable to access 'https://example.com/a.git/': Could not resolve host: example.com\n";
        assert!(matches!(classify(&ended(128, https)), Fetched::Unreachable(_)));
        assert_eq!(classify(&ended(128, "warning: odd\nfatal: bad object\n")), Fetched::Failed("bad object".to_string()));
        let brought_lines = "From example.com:alice/foo\n   1a2b3c4..5d6e7f8  main       -> origin/main\n * [new branch]      topic      -> origin/topic\n";
        assert_eq!(classify(&ended(0, brought_lines)), Fetched::Done("main, topic".to_string()));
    }

    #[test]
    fn the_users_own_ssh_is_told_not_to_ask() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        if env::var_os(SSH_COMMAND_ENV).is_none() {
            assert_eq!(ssh_command(repo.path(), Duration::from_secs(7)), "ssh -o BatchMode=yes -o ConnectTimeout=7");
        }
    }
}
