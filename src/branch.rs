// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The branches of one repository, and which of them is checked out: the
ones it has, and the ones only a remote has, which become its own by
being switched to. Switching is git's: a work tree it would write over
is its to refuse, and nothing is forced.

A branch that is done with is deleted: one whose commits are all
somewhere else for the asking, and one that has commits of its own only
when that is said.
*/

use anyhow::{Result, bail};
use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, SystemTime},
};

use crate::git::git;

const HEADS: &str = "refs/heads/";
const REMOTES: &str = "refs/remotes/";
/// A branch a line: its ref, whether it is checked out, what it follows and how it stands to that, its last commit.
const FORMAT: &str = "--format=%(refname)%00%(HEAD)%00%(upstream:short)%00%(upstream:track)%00%(committerdate:unix)%00%(subject)";
/// The branches whose commits are all in what is checked out, a ref a line.
const MERGED: [&str; 3] = ["for-each-ref", "--merged=HEAD", "--format=%(refname)"];
/// What `%(upstream:track)` writes of a branch whose remote no longer has what it follows.
const GONE: &str = "[gone]";
/// What `%(HEAD)` writes for the branch checked out.
const HEAD_MARK: &str = "*";
/// What a remote calls the branch it has checked out: a pointer, not a branch.
const REMOTE_HEAD: &str = "HEAD";

/// A branch to choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    /// Whether it is the one checked out.
    pub current: bool,
    /// The remote it is on, of one the repository has no branch of its own for.
    pub only_on: Option<String>,
    /// What it follows, `origin/main`, and how it stands to that as git says it: `[ahead 2]`.
    pub upstream: Option<String>,
    pub track: String,
    /// When its last commit was made, in seconds since the epoch, and what that says.
    pub committed: i64,
    pub subject: String,
    /// Whether all its commits are in the branch checked out.
    pub merged: bool,
}

/// A branch to switch to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// One the repository has.
    Local(String),
    /// One a remote has: a branch of the same name here, which follows it.
    Tracking { name: String, remote: String },
    /// A new one, from what is checked out.
    New(String),
}

impl Listed {
    pub fn committed(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.committed.max(0).unsigned_abs())
    }

    /// Whether the remote no longer has the branch it follows: one that was merged there and deleted, mostly.
    pub fn gone(&self) -> bool {
        self.track == GONE
    }

    /**
    Whether it is done with, as far as can be told: not the one checked
    out, and either what it follows is gone, or it follows nothing and
    has no commit the one checked out lacks. One that follows a branch a
    remote still has is in use, whatever is merged where.
    */
    pub fn spent(&self) -> bool {
        !self.current && self.only_on.is_none() && (self.gone() || (self.upstream.is_none() && self.merged))
    }

    /// What switching to it is.
    pub fn target(&self) -> Target {
        match &self.only_on {
            Some(remote) => Target::Tracking { name: self.name.clone(), remote: remote.clone() },
            None => Target::Local(self.name.clone()),
        }
    }

    fn read(line: &str) -> Option<Self> {
        let mut fields = line.split('\0');
        let (name, head, upstream, track, committed, subject) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?, fields.next()?, fields.next()?);
        let (name, only_on): (&str, Option<&str>) = match (name.strip_prefix(HEADS), name.strip_prefix(REMOTES).and_then(|rest| rest.split_once('/'))) {
            (Some(name), _) => (name, None),
            (None, Some((remote, name))) if name != REMOTE_HEAD => (name, Some(remote)),
            _ => return None,
        };
        Some(Self {
            name: name.to_string(),
            current: head == HEAD_MARK,
            only_on: only_on.map(str::to_string),
            upstream: Some(upstream).filter(|upstream| !upstream.is_empty()).map(str::to_string),
            track: track.to_string(),
            committed: committed.parse().unwrap_or_default(),
            subject: subject.to_string(),
            merged: false,
        })
    }
}

impl Target {
    pub fn name(&self) -> &str {
        match self {
            Self::Local(name) | Self::New(name) | Self::Tracking { name, .. } => name,
        }
    }
}

/**
The branches of the repository at `dir`: its own, the one checked out
first and the rest by name, then those only a remote has, each under the
name it would have here.
*/
pub fn list(dir: &Path) -> Result<Vec<Listed>> {
    let listed: String = git(dir, &["for-each-ref", FORMAT, HEADS, REMOTES])?;
    // nothing is merged into a branch that has no commit yet
    let merged: String = git(dir, &[MERGED[0], MERGED[1], MERGED[2], HEADS]).unwrap_or_default();
    let merged: HashSet<&str> = merged.lines().filter_map(|name| name.strip_prefix(HEADS)).collect();
    let all: Vec<Listed> = listed.lines().filter_map(Listed::read).collect();
    let (mut own, elsewhere): (Vec<Listed>, Vec<Listed>) = all.into_iter().partition(|branch| branch.only_on.is_none());
    own.iter_mut().for_each(|branch| branch.merged = merged.contains(branch.name.as_str()));
    own.sort_by_key(|branch| !branch.current);
    let only: Vec<Listed> = elsewhere.into_iter().filter(|branch| !own.iter().any(|mine| mine.name == branch.name)).collect();
    own.extend(only);
    Ok(own)
}

/// Check `target` out in the repository at `dir`, as far as git will.
pub fn switch(dir: &Path, target: &Target) -> Result<()> {
    match target {
        Target::Local(name) => git(dir, &["switch", "--quiet", name])?,
        Target::Tracking { name, remote } => git(dir, &["switch", "--quiet", "--create", name, "--track", &format!("{remote}/{name}")])?,
        Target::New(name) if name.is_empty() => bail!("a branch needs a name"),
        Target::New(name) => git(dir, &["switch", "--quiet", "--create", name])?,
    };
    Ok(())
}

/**
Delete the branch `name` of the repository at `dir`. Without `force`
only as far as git will: one with commits that are neither in what it
follows nor in what is checked out stays. With it, those commits go
with the branch.
*/
pub fn delete(dir: &Path, name: &str, force: bool) -> Result<()> {
    let how: &[&str] = if force { &["--delete", "--force"] } else { &["--delete"] };
    git(dir, &[&["branch", "--quiet"], how, &[name]].concat())?;
    Ok(())
}

/* ===== tests =============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{git::current_branch, testrepo::Rig};
    use std::fs;

    fn names(listed: &[Listed]) -> Vec<(&str, bool, Option<&str>)> {
        listed.iter().map(|branch| (branch.name.as_str(), branch.current, branch.only_on.as_deref())).collect()
    }

    #[test]
    fn its_own_branches_first_then_what_only_a_remote_has() {
        let rig = Rig::new();
        rig.here.git(&["branch", "topic"]);
        rig.there.git(&["switch", "-q", "-c", "theirs"]);
        rig.there.work();
        rig.there.git(&["push", "-q", "origin", "theirs"]);
        rig.fetch();
        rig.here.work();

        let listed = list(rig.here.path()).unwrap();
        assert_eq!(names(&listed), [("main", true, None), ("topic", false, None), ("theirs", false, Some("origin"))]);
        assert_eq!((listed[0].upstream.as_deref(), listed[0].track.as_str()), (Some("origin/main"), "[ahead 1]"));
        assert_eq!(listed[2].target(), Target::Tracking { name: "theirs".to_string(), remote: "origin".to_string() });
    }

    #[test]
    fn a_branch_done_with_is_deleted_and_one_with_commits_of_its_own_only_when_told() {
        let rig = Rig::new();
        let dir = rig.here.path();
        // one with nothing of its own, one with a commit only it has, one whose remote branch is gone
        rig.here.git(&["branch", "empty"]);
        switch(dir, &Target::New("topic".to_string())).unwrap();
        rig.here.work();
        switch(dir, &Target::New("pushed".to_string())).unwrap();
        rig.here.git(&["push", "-q", "-u", "origin", "pushed"]);
        switch(dir, &Target::Local("main".to_string())).unwrap();
        rig.there.git(&["push", "-q", "origin", "--delete", "pushed"]);
        rig.fetch();

        let listed = list(dir).unwrap();
        let of = |name: &str| listed.iter().find(|branch| branch.name == name).unwrap();
        assert_eq!((of("empty").merged, of("topic").merged, of("pushed").gone()), (true, false, true));
        let spent: Vec<&str> = listed.iter().filter(|branch| branch.spent()).map(|branch| branch.name.as_str()).collect();
        assert_eq!(spent, ["empty", "pushed"], "not the one checked out, which follows a branch that is there");

        delete(dir, "empty", false).unwrap();
        let refused = delete(dir, "topic", false).unwrap_err();
        assert!(format!("{refused:#}").contains("not fully merged"), "{refused:#}");
        delete(dir, "topic", true).unwrap();
        assert!(delete(dir, "main", true).is_err(), "the one checked out stays");
        let left: Vec<String> = list(dir).unwrap().into_iter().map(|branch| branch.name).collect();
        assert_eq!(left, ["main", "pushed"]);
    }

    #[test]
    fn switching_is_gits_and_what_it_would_write_over_stays() {
        let rig = Rig::new();
        let dir = rig.here.path();
        switch(dir, &Target::New("topic".to_string())).unwrap();
        assert_eq!(current_branch(dir).as_deref(), Some("topic"));
        rig.here.change("README", "theirs\n");
        switch(dir, &Target::Local("main".to_string())).unwrap();
        assert_eq!(current_branch(dir).as_deref(), Some("main"));

        // a change here that the other branch's file would be written over
        fs::write(dir.join("README"), "mine\n").unwrap();
        let refused = switch(dir, &Target::Local("topic".to_string())).unwrap_err();
        assert!(format!("{refused:#}").contains("would be overwritten"), "{refused:#}");
        assert_eq!((current_branch(dir).as_deref(), fs::read_to_string(dir.join("README")).unwrap().as_str()), (Some("main"), "mine\n"));
        assert!(switch(dir, &Target::New("main".to_string())).is_err(), "there is one already");

        // one only the remote has: a branch here that follows it
        fs::write(dir.join("README"), "one\n").unwrap();
        rig.there.git(&["switch", "-q", "-c", "theirs"]);
        rig.there.work();
        rig.there.git(&["push", "-q", "origin", "theirs"]);
        rig.fetch();
        switch(dir, &Target::Tracking { name: "theirs".to_string(), remote: "origin".to_string() }).unwrap();
        let listed = list(dir).unwrap();
        assert_eq!((listed[0].name.as_str(), listed[0].current, listed[0].upstream.as_deref()), ("theirs", true, Some("origin/theirs")));
    }
}
