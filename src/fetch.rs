// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
One remote of one repository fetched, or pushed to, by git, within a
time limit and without a question: what ssh would ask has been asked
before ([crate::ssh::unlock]), and git that still needs to ask fails.

A push is never forced: one the remote will not take as it is fails.
A clone that does not end well leaves nothing where it was to be.
*/

use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

use crate::{
    git::{command as git_in, git},
    proc::{End, Finished, detached, run},
    ssh::{AGENT_ENV, Agent},
};

const GIT: &str = "git";
const HEADS: &str = "refs/heads/";
const TAGS: &str = "refs/tags/";
/// What a clone that was begun has at its place.
const GIT_DIR: &str = ".git";
/// In what git writes of a push: a ref the remote would not take.
static REJECTED: &str = "[rejected]";
static REMOTE_REJECTED: &str = "[remote rejected]";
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

/// How a fetch, or a push, ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// The remote's side is as of now; the branches git said it brought or took, if any.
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

/// A branch to push, and what it is called on the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refspec {
    pub branch: String,
    pub theirs: String,
}

/// The limits of a fetch or a push, and what it runs with.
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

/// git in `dir`, to talk to a remote within `limits`.
fn remote_git(dir: &Path, limits: Limits) -> Command {
    let mut command: Command = git_in(dir);
    command.env(SSH_COMMAND_ENV, ssh_command(dir, limits.connect_timeout));
    if let Some(agent) = limits.agent {
        command.env(AGENT_ENV, agent.socket());
    }
    command
}

fn ended(mut command: Command, limits: Limits) -> Fetched {
    match run(detached(&mut command), limits.timeout, limits.stop) {
        Ok(done) => classify(&done),
        Err(e) => Fetched::Failed(format!("cannot run {GIT}: {e}")),
    }
}

/**
Clone the repository at `url` into `dest`, where nothing is yet, its
remote there called `remote`. The directories above `dest` are made. One
killed for running out of time or being called off leaves what it had
begun behind, and that is taken away: `dest` is a repository whole, or it
is not there.
*/
pub fn clone(url: &str, remote: &str, dest: &Path, limits: Limits) -> Fetched {
    if dest.exists() {
        return Fetched::Failed(format!("there is something at {} already", dest.display()));
    }
    let Some(above) = dest.parent() else {
        return Fetched::Failed(format!("{} is no place for a repository", dest.display()));
    };
    if let Err(e) = fs::create_dir_all(above) {
        return Fetched::Failed(format!("cannot create {}: {e}", above.display()));
    }
    let mut command: Command = remote_git(above, limits);
    command.args(["clone", "--no-progress", "--origin", remote, "--", url]).arg(dest);
    let ended: Fetched = ended(command, limits);
    if matches!(ended, Fetched::TimedOut | Fetched::Stopped) && dest.join(GIT_DIR).exists() {
        _ = fs::remove_dir_all(dest);
    }
    match ended {
        // what git says of a clone that went well is not of branches brought
        Fetched::Done(_) => Fetched::Done(String::new()),
        other => other,
    }
}

/// Fetch `remote` into the repository at `dir`.
pub fn fetch(dir: &Path, remote: &str, limits: Limits) -> Fetched {
    let mut command: Command = remote_git(dir, limits);
    command.args(["fetch", "--no-progress", remote]);
    ended(command, limits)
}

/**
Push `refs` of the repository at `dir` to `remote`, as far as the remote
takes them without force: one it has commits for that the branch lacks
fails, and the others with it or not as git has it.
*/
pub fn push(dir: &Path, remote: &str, refs: &[Refspec], limits: Limits) -> Fetched {
    let mut command: Command = remote_git(dir, limits);
    command.args(["push", remote]);
    command.args(refs.iter().map(|spec| format!("{HEADS}{}:{HEADS}{}", spec.branch, spec.theirs)));
    ended(command, limits)
}

/**
Ask `remote` which tags it has, for the repository at `dir`: what it
wrote of them, to be [read](crate::tag::read_remote), or how the asking
ended instead.
*/
pub fn tags(dir: &Path, remote: &str, limits: Limits) -> Result<String, Fetched> {
    let mut command: Command = remote_git(dir, limits);
    command.args(["ls-remote", "--tags", "--refs", remote]);
    match run(detached(&mut command), limits.timeout, limits.stop) {
        Ok(done) if done.success() => Ok(done.stdout),
        Ok(done) => Err(classify(&done)),
        Err(e) => Err(Fetched::Failed(format!("cannot run {GIT}: {e}"))),
    }
}

/**
Push the tags `names` of the repository at `dir` to `remote`, without
force: one the remote has as something else fails, and is left as the
remote has it.
*/
pub fn push_tags(dir: &Path, remote: &str, names: &[String], limits: Limits) -> Fetched {
    let mut command: Command = remote_git(dir, limits);
    command.args(["push", remote]);
    command.args(names.iter().map(|name| format!("{TAGS}{name}:{TAGS}{name}")));
    ended(command, limits)
}

fn classify(done: &Finished) -> Fetched {
    match done.end {
        End::Exited(Some(0)) => Fetched::Done(brought(&done.stderr)),
        End::TimedOut => Fetched::TimedOut,
        End::Stopped => Fetched::Stopped,
        End::Exited(_) if done.stderr.contains(DENIED) => Fetched::Denied,
        End::Exited(_) if done.stderr.contains(REJECTED) => Fetched::Failed("rejected: the remote has commits this lacks".to_string()),
        End::Exited(_) if done.stderr.contains(REMOTE_REJECTED) => {
            let line: &str = done.stderr.lines().find(|line| line.contains(REMOTE_REJECTED)).unwrap_or("").trim();
            Fetched::Failed(line.trim_start_matches("! ").to_string())
        }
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
    use crate::testrepo::{Rig, TestRepo};
    use tempfile::tempdir;

    const LIMITS: Limits = Limits { connect_timeout: Duration::from_secs(5), timeout: Duration::from_secs(60), agent: None, stop: None };

    fn exited(code: i32, stderr: &str) -> Finished {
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
    fn a_clone_is_whole_or_not_there() {
        let rig = Rig::new();
        let url: String = rig.origin.path().display().to_string();
        let dest = rig.here.path().with_file_name("deep").join("down").join("foo");
        assert_eq!(clone(&url, "forge", &dest, LIMITS), Fetched::Done(String::new()));
        assert_eq!(git(&dest, &["rev-parse", "main"]).unwrap(), rig.here.rev("main"));
        assert_eq!(git(&dest, &["config", "--get", "branch.main.remote"]).unwrap(), "forge", "the branch follows it");

        let Fetched::Failed(why) = clone(&url, "origin", &dest, LIMITS) else { panic!("over what is there") };
        assert!(why.contains("already"), "{why}");
        let gone = dest.with_file_name("gone");
        let nowhere: String = rig.origin.path().with_file_name("nowhere.git").display().to_string();
        assert!(matches!(clone(&nowhere, "origin", &gone, LIMITS), Fetched::Failed(_)));
        assert!(!gone.exists());
        // called off before it began: nothing is left of it
        let stop = AtomicBool::new(true);
        assert_eq!(clone(&url, "origin", &gone, Limits { stop: Some(&stop), ..LIMITS }), Fetched::Stopped);
        assert!(!gone.exists());
    }

    #[test]
    fn a_push_is_taken_or_fails_and_is_never_forced() {
        let rig = Rig::new();
        let main = [Refspec { branch: "main".to_string(), theirs: "main".to_string() }];
        assert_eq!(push(rig.here.path(), "origin", &main, LIMITS), Fetched::Done(String::new()), "nothing the remote lacks");
        rig.here.work();
        rig.here.git(&["branch", "-q", "topic"]);
        let both = [main[0].clone(), Refspec { branch: "topic".to_string(), theirs: "wip".to_string() }];
        assert_eq!(push(rig.here.path(), "origin", &both, LIMITS), Fetched::Done("main, topic".to_string()));
        assert_eq!(rig.origin.rev("main"), rig.here.rev("main"));
        assert_eq!(rig.origin.rev("wip"), rig.here.rev("topic"), "under the name it has there");

        // the other machine pushed meanwhile, and nothing here knows
        rig.there.git(&["pull", "-q", "origin", "main"]);
        rig.pushed_there(1);
        rig.here.work();
        let theirs: String = rig.origin.rev("main");
        assert_eq!(
            push(rig.here.path(), "origin", &main, LIMITS),
            Fetched::Failed("rejected: the remote has commits this lacks".to_string())
        );
        assert_eq!(rig.origin.rev("main"), theirs);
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
        assert_eq!(classify(&exited(128, denied)), Fetched::Denied);
        let dns = "ssh: Could not resolve hostname example.com: Temporary failure in name resolution\nfatal: Could not read from remote repository.\n";
        assert_eq!(
            classify(&exited(128, dns)),
            Fetched::Unreachable("ssh: Could not resolve hostname example.com: Temporary failure in name resolution".to_string())
        );
        let https = "fatal: unable to access 'https://example.com/a.git/': Could not resolve host: example.com\n";
        assert!(matches!(classify(&exited(128, https)), Fetched::Unreachable(_)));
        assert_eq!(classify(&exited(128, "warning: odd\nfatal: bad object\n")), Fetched::Failed("bad object".to_string()));
        let brought_lines = "From example.com:alice/foo\n   1a2b3c4..5d6e7f8  main       -> origin/main\n * [new branch]      topic      -> origin/topic\n";
        assert_eq!(classify(&exited(0, brought_lines)), Fetched::Done("main, topic".to_string()));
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
