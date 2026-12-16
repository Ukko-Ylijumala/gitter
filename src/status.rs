// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Where a project stands: each of its branches against each of its remotes,
and what is in the work tree that no remote has.

All of it is read from the repository on disk. A remote's side is what the
last fetch left in `refs/remotes`, so it is as old as that fetch, and
[Status::fetched] says how old.
*/

use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    fmt::{self, Display, Formatter},
    fs,
    path::Path,
    time::SystemTime,
};
use strum::{Display as StrumDisplay, EnumIter, IntoEnumIterator};

use crate::{
    config::{Project, Role},
    git::{ahead_behind, git, git_dir},
    giturl::RemoteUrl,
    inventory::{RemoteInfo, role_of},
};

/// What `git for-each-ref` is asked for of each ref, tab between. The mark of the branch
/// checked out is a space for any other, so it is not last, where it would be trimmed off.
const REF_FORMAT: &str =
    "--format=%(HEAD)%09%(refname)%09%(objectname)%09%(upstream)%09%(upstream:remotename)%09%(committerdate:unix)";
/// How many fields that is.
const REF_FIELDS: usize = 6;
const HEADS: &str = "refs/heads/";
const REMOTES: &str = "refs/remotes/";
const STASH: &str = "refs/stash";
/// What `%(HEAD)` writes for the branch checked out.
const HEAD_MARK: &str = "*";
/// The file whose time is the time of the last fetch.
const FETCH_HEAD: &str = "FETCH_HEAD";
/// In a line of that file, between what was fetched and the URL it was fetched from.
const FETCHED_OF: &str = " of ";
/// In a line of `git status --porcelain=v2`, the fields before the path: of a path changed,
/// of one renamed or copied, and of one in conflict.
const ORDINARY_FIELDS: usize = 7;
const RENAMED_FIELDS: usize = 8;
const UNMERGED_FIELDS: usize = 9;
/// What that writes for the side of a path that has no change, and what both sides are of an untracked one.
const UNCHANGED: char = '.';
const UNTRACKED: char = '?';

/// A branch here against the same branch on a remote, as last fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    InSync,
    /// Commits here the remote lacks: to push.
    Ahead(u32),
    /// Commits there this branch lacks: to fast-forward.
    Behind(u32),
    /// Both: nothing to do without a decision.
    Diverged { ahead: u32, behind: u32 },
    /// The remote has no such branch, as far as the last fetch knew.
    Absent,
}

/// Something begun in the work tree and not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, StrumDisplay, EnumIter)]
#[strum(serialize_all = "kebab-case")]
pub enum Busy {
    Rebase,
    Merge,
    CherryPick,
    Revert,
    Bisect,
}

/// A branch against one remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Against {
    /// The remote's name.
    pub remote: String,
    /// What is done with the remote for this branch.
    pub role: Role,
    pub standing: Standing,
    /// What the branch is called on the remote.
    pub theirs: String,
}

impl Against {
    /// The ref here that holds the remote's side of the branch, as last fetched.
    pub fn tracking(&self) -> String {
        format!("{REMOTES}{}/{}", self.remote, self.theirs)
    }
}

/// A branch that is kept in sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    /// Whether it is the one checked out.
    pub head: bool,
    /// The remote it follows, if that is one of the repository's.
    pub upstream: Option<String>,
    /// When its last commit was made, in seconds since the epoch.
    pub committed: i64,
    /// Its standing against each remote that is not ignored.
    pub against: Vec<Against>,
}

/// What is here and on no remote, whatever is pushed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Local {
    /// The paths changed or untracked, in the order `git status` has them.
    pub changes: Vec<Change>,
    pub stashes: usize,
    pub busy: Option<Busy>,
}

/// A path `git status` has something to say of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// What is staged of it and what is not, a letter each as `git status --short` has them: a space for nothing.
    pub staged: char,
    pub unstaged: char,
    /// Whether it is left in conflict by a merge: the letters are then of our side and of theirs.
    pub unmerged: bool,
    pub path: String,
    /// The path it was renamed or copied from.
    pub from: Option<String>,
}

/// Where a project stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The branch checked out first, then the others kept in sync, by name.
    pub branches: Vec<Branch>,
    pub local: Local,
    /// When anything was last fetched; [None] if nothing ever was.
    pub fetched: Option<SystemTime>,
    /// The remotes that fetch was from, by name: the others are older than that.
    pub fetched_from: Vec<String>,
}

/// A line of `git for-each-ref`.
struct RefLine<'a> {
    name: &'a str,
    sha: &'a str,
    upstream: &'a str,
    upstream_remote: &'a str,
    committed: i64,
    head: bool,
}

impl Standing {
    /// By how many commits each side has that the other lacks.
    pub fn of(ahead: u32, behind: u32) -> Self {
        match (ahead, behind) {
            (0, 0) => Self::InSync,
            (ahead, 0) => Self::Ahead(ahead),
            (0, behind) => Self::Behind(behind),
            (ahead, behind) => Self::Diverged { ahead, behind },
        }
    }
}

impl Display for Standing {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InSync => f.write_str("ok"),
            Self::Ahead(n) => write!(f, "↑{n}"),
            Self::Behind(n) => write!(f, "↓{n}"),
            Self::Diverged { ahead, behind } => write!(f, "↑{ahead}↓{behind}"),
            Self::Absent => f.write_str("absent"),
        }
    }
}

impl Busy {
    /// What in the repository's own directory says this is under way.
    fn marks(self) -> &'static [&'static str] {
        match self {
            Self::Rebase => &["rebase-merge", "rebase-apply"],
            Self::Merge => &["MERGE_HEAD"],
            Self::CherryPick => &["CHERRY_PICK_HEAD"],
            Self::Revert => &["REVERT_HEAD"],
            Self::Bisect => &["BISECT_LOG"],
        }
    }
}

impl Branch {
    /// Whether it differs from a remote it is synced with: a mirror may lag.
    pub fn unsettled(&self) -> bool {
        self.against.iter().any(|against| against.role == Role::Sync && against.standing != Standing::InSync)
    }
}

impl Local {
    /// How many paths are changed or untracked.
    pub fn dirty(&self) -> usize {
        self.changes.len()
    }

    pub fn is_clean(&self) -> bool {
        self.changes.is_empty() && self.stashes == 0 && self.busy.is_none()
    }
}

impl Change {
    /**
    A line of `git status --porcelain=v2`: `1` a path changed, `2` one
    renamed or copied (its old path after a tab), `u` one in conflict,
    `?` one git does not track. The path is last and may have blanks in
    it; what is before it is a fixed count of fields for each.
    */
    fn parse(line: &str) -> Result<Self> {
        let parsed = || {
            let (kind, rest) = line.split_once(' ')?;
            let before: usize = match kind {
                "1" => ORDINARY_FIELDS,
                "2" => RENAMED_FIELDS,
                "u" => UNMERGED_FIELDS,
                "?" => return Some(Self { staged: UNTRACKED, unstaged: UNTRACKED, unmerged: false, path: rest.to_string(), from: None }),
                _ => return None,
            };
            let mut fields = rest.splitn(before + 1, ' ');
            let mut xy = fields.next()?.chars().map(|c| if c == UNCHANGED { ' ' } else { c });
            let (staged, unstaged): (char, char) = (xy.next()?, xy.next()?);
            let path: &str = fields.last()?;
            let (path, from): (&str, Option<&str>) = match (kind, path.split_once('\t')) {
                ("2", Some((path, from))) => (path, Some(from)),
                _ => (path, None),
            };
            Some(Self { staged, unstaged, unmerged: kind == "u", path: path.to_string(), from: from.map(str::to_string) })
        };
        parsed().with_context(|| format!("git status wrote {line:?}"))
    }

    /// Whether git does not track the path.
    pub fn untracked(&self) -> bool {
        self.staged == UNTRACKED
    }

    /// The path, after the one it was renamed or copied from if it was.
    pub fn paths(&self) -> String {
        match &self.from {
            Some(from) => format!("{from} -> {}", self.path),
            None => self.path.clone(),
        }
    }
}

/// As a line of `git status --short`.
impl Display for Change {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        write!(f, "{}{} {}", self.staged, self.unstaged, self.paths())
    }
}

impl Status {
    /// The branch checked out; none on a detached HEAD or before the first commit.
    pub fn head(&self) -> Option<&Branch> {
        self.branches.first().filter(|branch| branch.head)
    }

    /// The branches kept in sync that are not checked out.
    pub fn others(&self) -> impl Iterator<Item = &Branch> {
        self.branches.iter().filter(|branch| !branch.head)
    }

    /// Whether anything here is not where its remotes are: work that another machine would not get.
    pub fn needs_attention(&self) -> bool {
        !self.local.is_clean() || self.branches.iter().any(Branch::unsettled)
    }
}

/**
Where `project` stands against `remotes`, which are its own as the
inventory found them.

The branches are those the configuration names, or every branch that
follows one of the remotes; the branch checked out is always among them,
since new work on it is work nothing else has.
*/
pub fn status(project: &Project, remotes: &[RemoteInfo]) -> Result<Status> {
    let dir: &Path = &project.path;
    let listed: String = git(dir, &["for-each-ref", REF_FORMAT, HEADS, REMOTES, STASH])?;
    let refs: Vec<RefLine> = listed.lines().filter_map(RefLine::read).collect();
    let tracking: HashMap<&str, &str> =
        refs.iter().filter(|line| line.name.starts_with(REMOTES)).map(|line| (line.name, line.sha)).collect();
    let names: Vec<&str> = remotes.iter().map(|remote| remote.name.as_str()).collect();

    let mut branches: Vec<Branch> = Vec::new();
    for line in &refs {
        let Some(name) = line.name.strip_prefix(HEADS) else { continue };
        let upstream: Option<&str> = Some(line.upstream_remote).filter(|remote| names.contains(remote));
        let kept: bool = match &project.branches {
            Some(wanted) => wanted.iter().any(|wanted| wanted == name),
            None => upstream.is_some(),
        };
        if !(kept || line.head) {
            continue;
        }

        let mut against: Vec<Against> = Vec::with_capacity(names.len());
        for remote in &names {
            let role: Role = role_of(project, remote, upstream, &names);
            if role == Role::Ignore {
                continue;
            }
            // what the branch is called there: as its upstream says, or as it is here
            let prefix: String = format!("{REMOTES}{remote}/");
            let theirs: &str = match upstream == Some(remote) {
                true => line.upstream.strip_prefix(prefix.as_str()).unwrap_or(name),
                false => name,
            };
            let standing: Standing = match tracking.get(format!("{prefix}{theirs}").as_str()) {
                None => Standing::Absent,
                Some(sha) if *sha == line.sha => Standing::InSync,
                Some(sha) => {
                    let (ahead, behind) = ahead_behind(dir, line.sha, sha)?;
                    Standing::of(ahead, behind)
                }
            };
            against.push(Against { remote: remote.to_string(), role, standing, theirs: theirs.to_string() });
        }
        branches.push(Branch {
            name: name.to_string(),
            head: line.head,
            upstream: upstream.map(str::to_string),
            committed: line.committed,
            against,
        });
    }
    // for-each-ref lists by name: the branch checked out goes first
    branches.sort_by_key(|branch| !branch.head);

    // paths as they are written, not with what is not ASCII in them escaped
    let changed: String = git(dir, &["-c", "core.quotePath=false", "status", "--porcelain=v2", "--untracked-files=normal"])?;
    let changes: Vec<Change> = changed.lines().map(Change::parse).collect::<Result<_>>()?;
    let stashes: usize = match refs.iter().any(|line| line.name == STASH) {
        true => {
            let counted: String = git(dir, &["rev-list", "--walk-reflogs", "--count", STASH])?;
            counted.trim().parse().with_context(|| format!("git rev-list --count wrote {counted:?}"))?
        }
        false => 0,
    };
    let own = git_dir(dir)?;
    let busy: Option<Busy> = Busy::iter().find(|busy| busy.marks().iter().any(|mark| own.join(mark).exists()));
    let fetch_head = own.join(FETCH_HEAD);
    let fetched: Option<SystemTime> = fs::metadata(&fetch_head).and_then(|meta| meta.modified()).ok();
    let fetched_from: Vec<String> = fetched_from(&fs::read_to_string(&fetch_head).unwrap_or_default(), remotes);

    Ok(Status { branches, local: Local { changes, stashes, busy }, fetched, fetched_from })
}

/**
Which of `remotes` the last fetch was from, by what it left in
`FETCH_HEAD`: every line there ends in ` of <URL>`, the URL without the
user and the closing `.git`.
*/
fn fetched_from(fetch_head: &str, remotes: &[RemoteInfo]) -> Vec<String> {
    let from: Vec<RemoteUrl> =
        fetch_head.lines().filter_map(|line| line.rsplit_once(FETCHED_OF)).map(|(_, url)| RemoteUrl::parse(url)).collect();
    let same = |a: &RemoteUrl, b: &RemoteUrl| a.host == b.host && a.path == b.path;
    remotes
        .iter()
        .filter(|remote| from.iter().any(|url| same(url, &RemoteUrl::parse(&remote.url))))
        .map(|remote| remote.name.clone())
        .collect()
}

impl<'a> RefLine<'a> {
    fn read(line: &'a str) -> Option<Self> {
        let fields: Vec<&str> = line.split('\t').collect();
        let [head, name, sha, upstream, upstream_remote, committed] = fields[..] else {
            debug_assert_eq!(fields.len(), REF_FIELDS, "{line:?}");
            return None;
        };
        Some(Self {
            name,
            sha,
            upstream,
            upstream_remote,
            committed: committed.parse().unwrap_or_default(),
            head: head == HEAD_MARK,
        })
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        inventory::{Checkout, survey},
        testrepo::TestRepo,
    };
    use miniappkit::config::Layer;
    use std::path::PathBuf;
    use tempfile::{TempDir, tempdir};

    /// A repository with one commit on `main`, pushed to the remote `origin` it follows.
    fn pushed(tmp: &TempDir) -> TestRepo {
        let origin = TestRepo::bare(&tmp.path().join("origin.git"));
        let repo = TestRepo::init(&tmp.path().join("foo"));
        repo.remote("origin", &origin.path().display().to_string());
        repo.work();
        repo.git(&["push", "-q", "-u", "origin", "main"]);
        repo
    }

    fn status_of(repo: &TestRepo, extra: &str) -> Status {
        let text = format!("[project.foo]\npath = \"{}\"\n{extra}", repo.path().display());
        let file = PathBuf::from("config.toml");
        let config = Config::from_layers(&[Layer { path: file.clone(), text }], file).unwrap();
        let item = survey(&config, &config.projects[0]);
        assert!(matches!(item.checkout, Checkout::Ready { .. }));
        status(item.project, item.checkout.remotes()).unwrap()
    }

    fn standing(status: &Status, branch: &str, remote: &str) -> Standing {
        let branch = status.branches.iter().find(|b| b.name == branch).unwrap();
        branch.against.iter().find(|a| a.remote == remote).unwrap().standing
    }

    #[test]
    fn pushed_and_clean_needs_nothing() {
        let tmp = tempdir().unwrap();
        let repo = pushed(&tmp);
        let status = status_of(&repo, "");
        let head = status.head().unwrap();
        assert_eq!((head.name.as_str(), head.upstream.as_deref()), ("main", Some("origin")));
        assert_eq!(head.against, [Against { remote: "origin".into(), role: Role::Sync, standing: Standing::InSync, theirs: "main".into() }]);
        assert!(head.committed > 0);
        assert!(status.local.is_clean() && !status.needs_attention());
    }

    #[test]
    fn ahead_behind_and_both() {
        let tmp = tempdir().unwrap();
        let repo = pushed(&tmp);
        repo.work();
        repo.work();
        assert_eq!(standing(&status_of(&repo, ""), "main", "origin"), Standing::Ahead(2));
        assert!(status_of(&repo, "").needs_attention());

        repo.git(&["push", "-q"]);
        repo.git(&["reset", "-q", "--hard", "HEAD~2"]);
        assert_eq!(standing(&status_of(&repo, ""), "main", "origin"), Standing::Behind(2));

        repo.work();
        assert_eq!(standing(&status_of(&repo, ""), "main", "origin"), Standing::Diverged { ahead: 1, behind: 2 });
    }

    #[test]
    fn a_mirror_may_lag_and_an_ignored_remote_is_not_there() {
        let tmp = tempdir().unwrap();
        let repo = pushed(&tmp);
        let mirror = TestRepo::bare(&tmp.path().join("mirror.git"));
        let old = TestRepo::bare(&tmp.path().join("old.git"));
        repo.remote("mirror", &mirror.path().display().to_string());
        repo.remote("old", &old.path().display().to_string());
        repo.git(&["push", "-q", "mirror", "main"]);
        repo.work();
        repo.git(&["push", "-q", "origin", "main"]);

        let status = status_of(&repo, "remote.old = \"ignore\"\n");
        let head = status.head().unwrap();
        assert_eq!(head.against.iter().map(|a| (a.remote.as_str(), a.role)).collect::<Vec<_>>(), [
            ("mirror", Role::Mirror),
            ("origin", Role::Sync)
        ]);
        assert_eq!(standing(&status, "main", "mirror"), Standing::Ahead(1));
        assert!(!status.needs_attention());

        // the same remote synced with is one to push to
        assert!(status_of(&repo, "remote.old = \"ignore\"\nremote.mirror = \"sync\"\n").needs_attention());
    }

    #[test]
    fn the_branches_kept() {
        let tmp = tempdir().unwrap();
        let repo = pushed(&tmp);
        repo.git(&["branch", "local-only"]);
        repo.git(&["checkout", "-q", "-b", "side"]);
        repo.work();
        repo.git(&["push", "-q", "-u", "origin", "side"]);
        repo.git(&["checkout", "-q", "-b", "fresh"]);
        repo.work();

        // the one checked out though it follows nothing, then those that follow a remote
        let status = status_of(&repo, "");
        assert_eq!(status.branches.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["fresh", "main", "side"]);
        assert_eq!(status.head().unwrap().upstream, None);
        assert_eq!(standing(&status, "fresh", "origin"), Standing::Absent);
        assert!(status.needs_attention());
        assert_eq!(status.others().count(), 2);

        let named = status_of(&repo, "branches = [\"local-only\", \"side\"]\n");
        assert_eq!(named.branches.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["fresh", "local-only", "side"]);
        assert_eq!(standing(&named, "local-only", "origin"), Standing::Absent);
    }

    #[test]
    fn what_is_only_here() {
        let tmp = tempdir().unwrap();
        let repo = pushed(&tmp);
        fs::write(repo.path().join("new.txt"), "new\n").unwrap();
        fs::write(repo.path().join("more.txt"), "more\n").unwrap();
        let status = status_of(&repo, "");
        assert_eq!((status.local.dirty(), status.local.stashes, status.local.busy), (2, 0, None));
        assert!(status.needs_attention());

        repo.git(&["add", "new.txt"]);
        repo.git(&["-c", "user.name=Alice Example", "-c", "user.email=alice@example.com", "stash", "-q"]);
        let status = status_of(&repo, "");
        assert_eq!((status.local.dirty(), status.local.stashes, status.local.busy), (1, 1, None));

        fs::write(repo.path().join(".git/MERGE_HEAD"), "").unwrap();
        assert_eq!(status_of(&repo, "").local.busy, Some(Busy::Merge));
    }

    #[test]
    fn each_path_changed_is_told_as_git_status_tells_it() {
        let tmp = tempdir().unwrap();
        let repo = pushed(&tmp);
        for name in ["kept.txt", "old name.txt", "gone.txt"] {
            fs::write(repo.path().join(name), format!("{name}: a line or two\nto know it by\n")).unwrap();
        }
        repo.git(&["add", "."]);
        repo.git(&["-c", "user.name=Alice Example", "-c", "user.email=alice@example.com", "commit", "-q", "-m", "more"]);

        fs::write(repo.path().join("kept.txt"), "staged\n").unwrap();
        repo.git(&["add", "kept.txt"]);
        fs::write(repo.path().join("kept.txt"), "and changed again\n").unwrap();
        repo.git(&["mv", "old name.txt", "new name.txt"]);
        fs::remove_file(repo.path().join("gone.txt")).unwrap();
        fs::write(repo.path().join("päivä.txt"), "new\n").unwrap();

        let changes: Vec<String> = status_of(&repo, "").local.changes.iter().map(Change::to_string).collect();
        assert_eq!(changes, [" D gone.txt", "MM kept.txt", "R  old name.txt -> new name.txt", "?? päivä.txt"]);
        assert!(Change::parse("x of a kind not known").is_err());
    }

    #[test]
    fn before_the_first_commit_and_detached() {
        let tmp = tempdir().unwrap();
        let unborn = TestRepo::init(&tmp.path().join("unborn"));
        let status = status_of(&unborn, "");
        assert!(status.branches.is_empty() && status.head().is_none() && status.fetched.is_none());

        let repo = pushed(&tmp);
        repo.git(&["checkout", "-q", "--detach"]);
        let status = status_of(&repo, "");
        assert!(status.head().is_none());
        assert_eq!(status.others().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["main"]);
    }
}
