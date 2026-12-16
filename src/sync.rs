// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What bringing a project and its remotes level takes, and the part of it
that needs no remote.

A [plan] is made from where the project stands as of the last fetch: each
branch is brought up to the remotes it is synced with, then pushed where
it is ahead. Nothing is ever forced, and nothing is decided for the user:

- a branch behind is fast-forwarded, and only that;
- a branch ahead is pushed, and a push the remote will not take fails;
- a branch that has diverged is left as it is unless a rebase or a merge
  was chosen for it, and one that ends in conflicts is taken back;
- a mirror is pushed to and never merged from.

What is not done is said, with the reason ([Left]).
*/

use std::{
    fmt::{self, Display, Formatter},
    path::Path,
};
use strum::Display as StrumDisplay;

use crate::{
    config::{Project, Role},
    git::{ahead_behind, command},
    report::Report,
    status::{Against, Branch, Busy, Standing},
};

const HEADS: &str = "refs/heads/";
const REMOTES: &str = "refs/remotes/";
/// What git is to open when it wants a message written: nothing, the message stands.
const NO_EDITOR: &str = "true";
/// How lines of git's begin that say why it failed, the first found being the reason.
static TELLING: [&str; 3] = ["CONFLICT", "error: ", "fatal: "];

/* ===== types =============================================================== */

/// What is done to a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, StrumDisplay)]
#[strum(serialize_all = "kebab-case")]
pub enum Act {
    FastForward,
    Rebase,
    Merge,
    Push,
}

/// How a branch that has diverged from its remote is brought together with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, StrumDisplay)]
#[strum(serialize_all = "lowercase")]
pub enum Resolve {
    Rebase,
    Merge,
}

/// What is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    /// Bring the branches up to their remotes.
    pub pull: bool,
    /// Push what the remotes lack.
    pub push: bool,
    /// Push to the mirrors too.
    pub mirrors: bool,
    /// Push a project that is held, too: it was asked for by name.
    pub held: bool,
    /// Only this remote, whatever its role.
    pub remote: Option<String>,
    /// What to do with the branch checked out where it has diverged; none leaves it.
    pub resolve: Option<Resolve>,
}

/// One thing to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step<'a> {
    pub project: &'a Project,
    pub branch: String,
    /// Whether the branch is the one checked out.
    pub head: bool,
    pub remote: String,
    /// What the branch is called on the remote.
    pub theirs: String,
    pub act: Act,
    /// How many commits it moves, where that is known beforehand.
    pub commits: Option<u32>,
}

/// Why something is left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Both sides have commits the other lacks, and what to do was not chosen.
    Diverged,
    /// The same, of a branch that is not checked out: there is no work tree to do it in.
    DivergedElsewhere,
    /// The mirror has commits the branch lacks, and a mirror is not merged from.
    MirrorHasMore,
    /// The branch follows a branch the remote no longer has.
    Gone,
    /// The project is held: nothing of it is pushed.
    Held,
    /// Something is under way in the work tree.
    Busy(Busy),
}

/// Something that is not done, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left<'a> {
    pub project: &'a Project,
    /// The branch, and the remote it is about; empty for the whole project.
    pub branch: String,
    pub remote: String,
    pub why: Why,
}

/// What a sync of a project would do, and what it would leave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan<'a> {
    /// In the order they are done: a branch brought up before it is pushed.
    pub steps: Vec<Step<'a>>,
    pub left: Vec<Left<'a>>,
}

/* ===== words =============================================================== */

impl Want {
    /// Fast-forward, and push to the remotes synced with.
    pub const SYNC: Self = Self { pull: true, push: true, mirrors: false, held: false, remote: None, resolve: None };
    /// Fast-forward only: what the other machine pushed, brought here.
    pub const ARRIVE: Self = Self { push: false, ..Self::SYNC };
    /// Push everything everywhere it goes, the mirrors too.
    pub const LEAVE: Self = Self { pull: false, mirrors: true, ..Self::SYNC };

    /// Whether the remote called `name`, with the `role` it has, is one this is about.
    pub fn takes(&self, name: &str, role: Role) -> bool {
        match &self.remote {
            Some(only) => only == name && role != Role::Ignore,
            None => role == Role::Sync || (role == Role::Mirror && self.mirrors),
        }
    }

    fn covers(&self, against: &Against) -> bool {
        self.takes(&against.remote, against.role)
    }
}

impl Display for Step<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Self { branch, remote, theirs, .. } = self;
        match (self.act, self.commits) {
            (Act::FastForward, Some(n)) => write!(f, "{branch}: fast-forward {n} from {remote}"),
            (Act::FastForward, None) => write!(f, "{branch}: fast-forward from {remote}"),
            (Act::Rebase, _) => write!(f, "{branch}: rebase onto {remote}/{theirs}"),
            (Act::Merge, _) => write!(f, "{branch}: merge {remote}/{theirs}"),
            (Act::Push, Some(0)) => write!(f, "{branch}: push to {remote}, where it is new"),
            (Act::Push, Some(n)) => write!(f, "{branch}: push {n} to {remote}"),
            (Act::Push, None) => write!(f, "{branch}: push to {remote}"),
        }
    }
}

impl Step<'_> {
    /// The ref here that holds the remote's side.
    fn tracking(&self) -> String {
        format!("{REMOTES}{}/{}", self.remote, self.theirs)
    }

    /// The same step, as something done.
    pub fn done(&self) -> String {
        let Self { branch, remote, theirs, .. } = self;
        match (self.act, self.commits) {
            (Act::FastForward, Some(n)) => format!("{branch}: fast-forwarded {n} from {remote}"),
            (Act::FastForward, None) => format!("{branch}: fast-forwarded from {remote}"),
            (Act::Rebase, _) => format!("{branch}: rebased onto {remote}/{theirs}"),
            (Act::Merge, _) => format!("{branch}: merged {remote}/{theirs}"),
            (Act::Push, _) => format!("{branch}: pushed to {remote}"),
        }
    }
}

impl Display for Why {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Diverged => f.write_str("diverged: a rebase or a merge is yours to choose"),
            Self::DivergedElsewhere => f.write_str("diverged, and not checked out"),
            Self::MirrorHasMore => f.write_str("the mirror has commits this lacks"),
            Self::Gone => f.write_str("gone from the remote"),
            Self::Held => f.write_str("held"),
            Self::Busy(busy) => write!(f, "a {busy} is under way"),
        }
    }
}

impl Display for Left<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match (self.branch.is_empty(), self.remote.is_empty()) {
            (true, _) => write!(f, "{}", self.why),
            (false, true) => write!(f, "{}: {}", self.branch, self.why),
            (false, false) => write!(f, "{} on {}: {}", self.branch, self.remote, self.why),
        }
    }
}

impl Plan<'_> {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.left.is_empty()
    }

    /// How many steps are an `act`.
    pub fn count(&self, act: Act) -> usize {
        self.steps.iter().filter(|step| step.act == act).count()
    }
}

/* ===== the plan ============================================================ */

/// What `want` comes to for the project of `report`, as it stands.
pub fn plan<'a>(report: &Report<'a>, want: &Want) -> Plan<'a> {
    let project: &'a Project = report.project();
    let mut plan = Plan::default();
    let Some(status) = report.standing() else { return plan };
    if let Some(busy) = status.local.busy {
        plan.left.push(Left { project, branch: String::new(), remote: String::new(), why: Why::Busy(busy) });
        return plan;
    }
    for branch in &status.branches {
        of_branch(project, branch, want, &mut plan);
    }
    plan
}

/// What becomes of a branch when it is brought up to its remotes.
enum Pulled<'b> {
    /// Nothing: it is as it was.
    Not,
    /// It is where this remote's side is.
    UpTo(&'b Against),
    /// It has commits of its own on top of this remote's side: how many.
    OnTop(&'b Against, u32),
}

fn of_branch<'a>(project: &'a Project, branch: &Branch, want: &Want, plan: &mut Plan<'a>) {
    let step = |against: &Against, act: Act, commits: Option<u32>| Step {
        project,
        branch: branch.name.clone(),
        head: branch.head,
        remote: against.remote.clone(),
        theirs: against.theirs.clone(),
        act,
        commits,
    };
    let left = |against: &Against, why: Why| Left { project, branch: branch.name.clone(), remote: against.remote.clone(), why };
    let covered = || branch.against.iter().filter(|against| want.covers(against));

    // first the branch is brought up to one remote it is synced with: another that differs waits its turn
    let mut pulled = Pulled::Not;
    for against in covered().filter(|against| want.pull && against.role == Role::Sync) {
        match (against.standing, &pulled) {
            (Standing::Behind(n), Pulled::Not) => {
                plan.steps.push(step(against, Act::FastForward, Some(n)));
                pulled = Pulled::UpTo(against);
            }
            (Standing::Diverged { ahead, .. }, Pulled::Not) => match (branch.head, want.resolve) {
                (false, _) => plan.left.push(left(against, Why::DivergedElsewhere)),
                (true, None) => plan.left.push(left(against, Why::Diverged)),
                (true, Some(resolve)) => {
                    let (act, on_top): (Act, u32) = match resolve {
                        Resolve::Rebase => (Act::Rebase, ahead),
                        Resolve::Merge => (Act::Merge, ahead + 1),
                    };
                    plan.steps.push(step(against, act, None));
                    pulled = Pulled::OnTop(against, on_top);
                }
            },
            _ => {}
        }
    }
    if !want.push {
        return;
    }

    // then pushed wherever it is ahead of, as it will be by then
    for against in covered() {
        let standing: Option<Standing> = match pulled {
            Pulled::Not => Some(against.standing),
            Pulled::UpTo(base) if base == against => Some(Standing::InSync),
            Pulled::OnTop(base, ahead) if base == against => Some(Standing::Ahead(ahead)),
            _ if against.standing == Standing::Absent => Some(Standing::Absent),
            Pulled::UpTo(base) => between(&project.path, &base.tracking(), &against.tracking()),
            // what the branch will be is not there to compare yet
            Pulled::OnTop(..) => None,
        };
        let pushed = |commits: Option<u32>| match project.hold && !want.held {
            true => Err(left(against, Why::Held)),
            false => Ok(step(against, Act::Push, commits)),
        };
        let outcome: Option<Result<Step, Left>> = match (standing, against.role) {
            (None, _) => Some(pushed(None)),
            (Some(Standing::Ahead(n)), _) => Some(pushed(Some(n))),
            (Some(Standing::Absent), _) if branch.upstream.as_deref() == Some(against.remote.as_str()) => Some(Err(left(against, Why::Gone))),
            (Some(Standing::Absent), _) => Some(pushed(Some(0))),
            (Some(Standing::Behind(_) | Standing::Diverged { .. }), Role::Mirror) => Some(Err(left(against, Why::MirrorHasMore))),
            // said already where the branch was to be brought up; where it was not, say it here
            (Some(Standing::Diverged { .. }), _) if !want.pull => Some(Err(left(against, Why::Diverged))),
            _ => None,
        };
        match outcome {
            Some(Ok(step)) => plan.steps.push(step),
            Some(Err(left)) => plan.left.push(left),
            None => {}
        }
    }
}

/// How `ours` stands against `theirs`, two refs of the repository at `dir`; none if that cannot be told.
fn between(dir: &Path, ours: &str, theirs: &str) -> Option<Standing> {
    ahead_behind(dir, ours, theirs).ok().map(|(ahead, behind)| Standing::of(ahead, behind))
}

/* ===== the doing =========================================================== */

/// Run git in `dir` for a step; what it said went wrong, in a line.
fn attempt(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = command(dir)
        .args(args)
        .env("GIT_EDITOR", NO_EDITOR)
        .env("GIT_MERGE_AUTOEDIT", "no")
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said: String = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let lines = || said.lines().map(str::trim).filter(|line| !line.is_empty());
    let telling: Option<&str> = TELLING.iter().find_map(|mark| lines().find(|line| line.starts_with(mark)));
    let why: &str = telling.or_else(|| lines().next_back()).unwrap_or("git failed and said nothing");
    Err(why.trim_start_matches("error: ").trim_start_matches("fatal: ").to_string())
}

/**
Do a step that needs no remote, in the repository of its project. A
rebase or a merge that stops half-way is taken back: the branch and the
work tree are as they were, and the error says so.
*/
pub fn integrate(step: &Step) -> Result<(), String> {
    let dir: &Path = &step.project.path;
    let theirs: String = step.tracking();
    // git refuses to take back what it never began, and then there is nothing to say of it
    let undone = |act: &str, why: String| match attempt(dir, &[act, "--abort"]) {
        Ok(()) => format!("{why} (taken back)"),
        Err(_) => why,
    };
    match (step.act, step.head) {
        (Act::FastForward, true) => attempt(dir, &["merge", "--ff-only", &theirs]),
        // a branch that is not checked out is moved as a fetch would move it: forward or not at all
        (Act::FastForward, false) => {
            let spec: String = format!("{theirs}:{HEADS}{}", step.branch);
            attempt(dir, &["fetch", "--no-write-fetch-head", "--no-tags", "--no-recurse-submodules", ".", &spec])
        }
        (Act::Rebase, true) => attempt(dir, &["rebase", &theirs]).map_err(|why| undone("rebase", why)),
        (Act::Merge, true) => attempt(dir, &["merge", "--no-edit", &theirs]).map_err(|why| undone("merge", why)),
        (Act::Rebase | Act::Merge, false) => Err("the branch is not checked out".to_string()),
        (Act::Push, _) => Err("a push needs its remote".to_string()),
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{status::Status, testrepo::Rig};

    /// The plan in words: what is done, then what is left.
    fn words(plan: &Plan) -> (Vec<String>, Vec<String>) {
        (plan.steps.iter().map(Step::to_string).collect(), plan.left.iter().map(Left::to_string).collect())
    }

    fn planned(rig: &Rig, want: &Want) -> (Vec<String>, Vec<String>) {
        words(&plan(&rig.report(), want))
    }

    /// Do every step of the plan that needs no remote.
    fn brought_up(rig: &Rig, want: &Want) -> Vec<Result<(), String>> {
        plan(&rig.report(), want).steps.iter().filter(|step| step.act != Act::Push).map(integrate).collect()
    }

    fn standing(rig: &Rig, branch: &str, remote: &str) -> Standing {
        let status: Status = rig.report().status.unwrap().unwrap();
        let branch = status.branches.iter().find(|b| b.name == branch).unwrap();
        branch.against.iter().find(|a| a.remote == remote).unwrap().standing
    }

    const WITH_MIRRORS: Want = Want { mirrors: true, ..Want::SYNC };

    #[test]
    fn level_with_everything_there_is_nothing_to_do() {
        let rig = Rig::new();
        assert!(plan(&rig.report(), &WITH_MIRRORS).is_empty());
    }

    #[test]
    fn behind_is_fast_forwarded_and_the_mirror_gets_what_that_brought() {
        let rig = Rig::new();
        rig.pushed_there(2);
        assert!(plan(&rig.report(), &Want::SYNC).is_empty(), "nothing is known before a fetch");
        rig.fetch();

        assert_eq!(planned(&rig, &Want::SYNC), (vec!["main: fast-forward 2 from origin".to_string()], vec![]));
        let both = ["main: fast-forward 2 from origin", "main: push 2 to backup"].map(String::from);
        assert_eq!(planned(&rig, &WITH_MIRRORS).0, both);
        assert_eq!(planned(&rig, &Want::LEAVE).0, [] as [&str; 0], "behind, there is nothing to push yet");
        assert_eq!(planned(&rig, &Want { remote: Some("backup".to_string()), ..Want::SYNC }).0, [] as [&str; 0]);

        assert_eq!(brought_up(&rig, &Want::SYNC), [Ok(())]);
        assert_eq!(rig.here.rev("main"), rig.there.rev("main"));
        assert_eq!(standing(&rig, "main", "origin"), Standing::InSync);
        assert_eq!(planned(&rig, &WITH_MIRRORS).0, ["main: push 2 to backup"]);
        assert_eq!(planned(&rig, &Want::ARRIVE), (vec![], vec![]));
    }

    #[test]
    fn ahead_is_pushed_unless_the_project_is_held() {
        let rig = Rig::with("hold = true\n");
        rig.here.work();
        assert_eq!(planned(&rig, &WITH_MIRRORS), (vec![], vec!["main on backup: held".to_string(), "main on origin: held".to_string()]));
        // asked for by name, it is pushed all the same
        let asked = Want { held: true, ..WITH_MIRRORS };
        assert_eq!(planned(&rig, &asked).0, ["main: push 1 to backup", "main: push 1 to origin"]);
        assert_eq!(planned(&rig, &Want { remote: Some("backup".to_string()), ..asked }).0, ["main: push 1 to backup"]);
        assert_eq!(planned(&rig, &Want::ARRIVE), (vec![], vec![]), "and nothing of it stops what comes in");
    }

    #[test]
    fn a_branch_that_is_not_checked_out_is_moved_without_a_checkout() {
        let rig = Rig::new();
        rig.there.git(&["checkout", "-q", "-b", "topic"]);
        rig.there.work();
        rig.there.git(&["push", "-q", "-u", "origin", "topic"]);
        rig.fetch();
        rig.here.git(&["branch", "-q", "--track", "topic", "origin/topic"]);
        rig.there.work();
        rig.there.git(&["push", "-q", "origin", "topic"]);
        rig.fetch();
        let fetched = std::fs::metadata(rig.here.path().join(".git/FETCH_HEAD")).unwrap().modified().unwrap();

        let (steps, left) = planned(&rig, &WITH_MIRRORS);
        assert_eq!(steps, ["topic: fast-forward 1 from origin", "topic: push to backup, where it is new"]);
        assert!(left.is_empty());
        assert_eq!(brought_up(&rig, &WITH_MIRRORS), [Ok(())]);
        assert_eq!(rig.here.rev("topic"), rig.there.rev("topic"));
        assert_eq!(rig.here.rev("HEAD"), rig.here.rev("main"), "what is checked out stays so");
        let after = std::fs::metadata(rig.here.path().join(".git/FETCH_HEAD")).unwrap().modified().unwrap();
        assert_eq!(fetched, after, "and no remote was fetched: the time of the last one stands");
    }

    #[test]
    fn diverged_is_left_until_a_rebase_or_a_merge_is_chosen() {
        let rig = Rig::new();
        rig.pushed_there(2);
        rig.here.change("notes", "mine\n");
        rig.fetch();
        assert_eq!(standing(&rig, "main", "origin"), Standing::Diverged { ahead: 1, behind: 2 });
        let left = vec!["main on origin: diverged: a rebase or a merge is yours to choose".to_string()];
        assert_eq!(planned(&rig, &Want::SYNC), (vec![], left.clone()));
        // nor is it pushed over what is there; the mirror, which has nothing of its own, gets it
        assert_eq!(planned(&rig, &Want::LEAVE), (vec!["main: push 1 to backup".to_string()], left));

        let rebase = Want { resolve: Some(Resolve::Rebase), ..Want::SYNC };
        assert_eq!(planned(&rig, &rebase), (vec!["main: rebase onto origin/main".to_string(), "main: push 1 to origin".to_string()], vec![]));
        let merge = Want { resolve: Some(Resolve::Merge), ..WITH_MIRRORS };
        assert_eq!(planned(&rig, &merge).0, ["main: merge origin/main", "main: push to backup", "main: push 2 to origin"]);

        assert_eq!(brought_up(&rig, &rebase), [Ok(())]);
        assert_eq!(standing(&rig, "main", "origin"), Standing::Ahead(1));
        assert_eq!(rig.here.rev("main~1"), rig.there.rev("main"), "its one commit is on top of theirs");
    }

    #[test]
    fn a_merge_of_what_diverged_is_one_commit_more() {
        let rig = Rig::new();
        rig.pushed_there(1);
        rig.here.change("notes", "mine\n");
        rig.fetch();
        assert_eq!(brought_up(&rig, &Want { resolve: Some(Resolve::Merge), ..Want::SYNC }), [Ok(())]);
        assert_eq!(standing(&rig, "main", "origin"), Standing::Ahead(2));
    }

    #[test]
    fn what_ends_in_conflicts_is_taken_back() {
        for resolve in [Resolve::Rebase, Resolve::Merge] {
            let rig = Rig::new();
            rig.there.change("README", "theirs\n");
            rig.there.git(&["push", "-q", "origin", "main"]);
            rig.here.change("README", "mine\n");
            rig.fetch();
            let before: String = rig.here.rev("main");

            let done = brought_up(&rig, &Want { resolve: Some(resolve), ..Want::SYNC });
            let [Err(why)] = done.as_slice() else { panic!("{resolve}: {done:?}") };
            assert!(why.contains("README") && why.ends_with("(taken back)"), "{resolve}: {why}");
            assert_eq!(rig.here.rev("main"), before);
            let status: Status = rig.report().status.unwrap().unwrap();
            assert_eq!((status.local.busy, status.local.dirty()), (None, 0), "{resolve}");
        }
    }

    #[test]
    fn a_fast_forward_over_work_in_its_way_fails_and_changes_nothing() {
        let rig = Rig::new();
        rig.there.change("README", "theirs\n");
        rig.there.git(&["push", "-q", "origin", "main"]);
        rig.fetch();
        std::fs::write(rig.here.path().join("README"), "half done\n").unwrap();
        let before: String = rig.here.rev("main");
        let done = brought_up(&rig, &Want::SYNC);
        assert!(matches!(done.as_slice(), [Err(why)] if why.contains("overwritten")), "{done:?}");
        assert_eq!(rig.here.rev("main"), before);
        assert_eq!(std::fs::read_to_string(rig.here.path().join("README")).unwrap(), "half done\n");
    }

    #[test]
    fn a_mirror_is_never_merged_from_and_a_branch_gone_is_not_brought_back() {
        let rig = Rig::new();
        // somebody pushed to the mirror what this machine has not got
        rig.there.remote("backup", &rig.backup.path().display().to_string());
        rig.there.work();
        rig.there.git(&["push", "-q", "backup", "main"]);
        rig.fetch();
        assert_eq!(planned(&rig, &WITH_MIRRORS), (vec![], vec!["main on backup: the mirror has commits this lacks".to_string()]));
        assert_eq!(planned(&rig, &Want::SYNC), (vec![], vec![]), "unasked, a mirror is not looked at");

        // the branch followed is deleted on the origin
        rig.here.git(&["checkout", "-q", "-b", "topic"]);
        rig.here.work();
        rig.here.git(&["push", "-q", "-u", "origin", "topic"]);
        rig.origin.git(&["branch", "-q", "-D", "topic"]);
        rig.fetch();
        let (steps, left) = planned(&rig, &Want::SYNC);
        assert!(steps.is_empty(), "{steps:?}");
        assert_eq!(left, ["topic on origin: gone from the remote"]);
    }

    #[test]
    fn nothing_is_done_in_a_work_tree_with_something_under_way() {
        let rig = Rig::new();
        rig.there.change("README", "theirs\n");
        rig.there.git(&["push", "-q", "origin", "main"]);
        rig.here.change("README", "mine\n");
        rig.fetch();
        // a merge left in conflict by hand
        _ = attempt(rig.here.path(), &["merge", "--no-edit", "origin/main"]);
        assert_eq!(planned(&rig, &Want { resolve: Some(Resolve::Rebase), ..WITH_MIRRORS }), (vec![], vec!["a merge is under way".to_string()]));
    }

    #[test]
    fn a_step_as_it_is_said_when_done() {
        let rig = Rig::new();
        rig.pushed_there(3);
        rig.fetch();
        let plan = plan(&rig.report(), &WITH_MIRRORS);
        let done: Vec<String> = plan.steps.iter().map(Step::done).collect();
        assert_eq!(done, ["main: fast-forwarded 3 from origin", "main: pushed to backup"]);
        assert_eq!((plan.count(Act::FastForward), plan.count(Act::Push), plan.count(Act::Rebase)), (1, 1, 0));
    }
}
