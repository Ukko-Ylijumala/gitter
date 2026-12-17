// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
A closer look at one project, as lines to page through: what has changed
in its work tree, what a branch and a remote's side of it have that the
other lacks, and what is stashed. All of it read from the repository on
disk, and nothing changed by the looking.
*/

use anyhow::Result;
use std::path::Path;

use crate::{config::Project, git::git, status::Against};

/// Paths as they are written, and git's own diff whatever the person has in its place.
const QUOTE: [&str; 2] = ["-c", "core.quotePath=false"];
const DIFF: [&str; 5] = ["diff", "--no-color", "--no-ext-diff", "--stat", "--patch"];
/// A commit a line: its short name, how old it is, what it says.
const COMMIT_FORMAT: &str = "--format=%h  %cr  %s";
/// A stash a line: its name, how old it is, what it says.
const STASH_FORMAT: &str = "--format=%gd  %cr  %gs";
/// What a line of [`STASH_FORMAT`] begins with.
const STASH_MARK: &str = "stash@{";
const HEADS: &str = "refs/heads/";
/// No more commits of a side than this are listed.
const COMMITS_LISTED: &str = "--max-count=200";
/// No more lines than this are kept of one look: the rest is counted.
const LINES_KEPT: usize = 5000;
/// What a tab in a line is shown as.
const TAB: &str = "    ";

/// What is looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// What has changed in the work tree: staged, not staged, untracked.
    Tree,
    /// A branch against a remote's side of it: the commits of each, and what differs.
    Sides { branch: String, against: Against },
    /// What is stashed, and the paths of each stash.
    Stashes,
}

/// A look that was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look<'a> {
    pub project: &'a Project,
    pub what: What,
}

/// What a line of a page is, for how it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Says what the lines under it are.
    Heading,
    /// A commit or a stash.
    Entry,
    /// A line git wrote of a diff: coloured by what it begins with.
    Diff,
    /// Said in place of lines there are none of.
    Note,
}

/// What a look found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub title: String,
    pub lines: Vec<(Mark, String)>,
}

impl Look<'_> {
    /// Look.
    pub fn page(&self) -> Result<Page> {
        let (dir, name): (&Path, &str) = (&self.project.path, &self.project.name);
        let mut page: Page = match &self.what {
            What::Tree => Page { title: format!("{name}: what has changed in the work tree"), lines: tree(dir)? },
            What::Sides { branch, against } => Page {
                title: format!("{name}: {branch} against {}/{}", against.remote, against.theirs),
                lines: sides(dir, branch, against)?,
            },
            What::Stashes => Page { title: format!("{name}: what is stashed"), lines: stashes(dir)? },
        };
        let more: usize = page.lines.len().saturating_sub(LINES_KEPT);
        if more > 0 {
            page.lines.truncate(LINES_KEPT);
            page.lines.push((Mark::Note, format!("and {more} more lines")));
        }
        Ok(page)
    }
}

/// `text` as lines of `mark`, a tab as blanks.
fn marked(mark: Mark, text: &str) -> impl Iterator<Item = (Mark, String)> + '_ {
    text.lines().map(move |line| (mark, line.replace('\t', TAB)))
}

/// A heading, with a blank line above it unless it is the first.
fn heading(lines: &mut Vec<(Mark, String)>, text: String) {
    if !lines.is_empty() {
        lines.push((Mark::Diff, String::new()));
    }
    lines.push((Mark::Heading, text));
}

fn tree(dir: &Path) -> Result<Vec<(Mark, String)>> {
    let diff = |more: &[&str]| git(dir, &[&QUOTE[..], &DIFF[..], more].concat());
    let (staged, unstaged): (String, String) = (diff(&["--cached"])?, diff(&[])?);
    let untracked: String = git(dir, &[&QUOTE[..], &["ls-files", "--others", "--exclude-standard"]].concat())?;

    let mut lines: Vec<(Mark, String)> = Vec::new();
    for (what, text) in [("staged", &staged), ("not staged", &unstaged)] {
        if !text.is_empty() {
            heading(&mut lines, what.to_string());
            lines.extend(marked(Mark::Diff, text));
        }
    }
    if !untracked.is_empty() {
        heading(&mut lines, "untracked".to_string());
        lines.extend(marked(Mark::Entry, &untracked));
    }
    if lines.is_empty() {
        lines.push((Mark::Note, "nothing has changed".to_string()));
    }
    Ok(lines)
}

fn sides(dir: &Path, branch: &str, against: &Against) -> Result<Vec<(Mark, String)>> {
    let (ours, theirs): (String, String) = (format!("{HEADS}{branch}"), against.tracking());
    let there: String = format!("{}/{}", against.remote, against.theirs);
    let commits = |has: &str, lacks: &str| git(dir, &["log", COMMIT_FORMAT, COMMITS_LISTED, has, "--not", lacks]);
    let (ahead, behind): (String, String) = (commits(&ours, &theirs)?, commits(&theirs, &ours)?);
    let differs: String = git(dir, &[&QUOTE[..], &DIFF[..], &[theirs.as_str(), ours.as_str()]].concat())?;

    let mut lines: Vec<(Mark, String)> = Vec::new();
    for (what, text) in [(format!("here, and not on {there}: to push"), &ahead), (format!("on {there}, and not here: to pull"), &behind)] {
        if !text.is_empty() {
            heading(&mut lines, what);
            lines.extend(marked(Mark::Entry, text));
        }
    }
    match differs.is_empty() {
        true => lines.push((Mark::Note, "the two are the same".to_string())),
        false => {
            heading(&mut lines, format!("from {there} to {branch}"));
            lines.extend(marked(Mark::Diff, &differs));
        }
    }
    Ok(lines)
}

fn stashes(dir: &Path) -> Result<Vec<(Mark, String)>> {
    let listed: String = git(dir, &[&QUOTE[..], &["stash", "list", "--stat", STASH_FORMAT]].concat())?;
    let mut lines: Vec<(Mark, String)> = Vec::new();
    for line in listed.lines().filter(|line| !line.is_empty()) {
        match line.starts_with(STASH_MARK) {
            true => heading(&mut lines, line.to_string()),
            false => lines.push((Mark::Diff, line.replace('\t', TAB))),
        }
    }
    if lines.is_empty() {
        lines.push((Mark::Note, "nothing is stashed".to_string()));
    }
    Ok(lines)
}

/* ===== tests =============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{report, testrepo::Rig};
    use std::fs;

    fn texts(page: &Page, mark: Mark) -> Vec<&str> {
        page.lines.iter().filter(|(m, _)| *m == mark).map(|(_, text)| text.as_str()).collect()
    }

    fn look(rig: &Rig, what: What) -> Page {
        Look { project: &rig.config.projects[0], what }.page().unwrap()
    }

    #[test]
    fn the_work_tree_is_shown_as_what_is_staged_what_is_not_and_what_is_untracked() {
        let rig = Rig::new();
        assert_eq!(look(&rig, What::Tree).lines, [(Mark::Note, "nothing has changed".to_string())]);

        fs::write(rig.here.path().join("README"), "one\ntwo\n").unwrap();
        fs::write(rig.here.path().join("staged.txt"), "new\n").unwrap();
        rig.here.git(&["add", "staged.txt"]);
        fs::write(rig.here.path().join("päivä.txt"), "").unwrap();
        let page = look(&rig, What::Tree);
        assert_eq!(page.title, "foo: what has changed in the work tree");
        assert_eq!(texts(&page, Mark::Heading), ["staged", "not staged", "untracked"]);
        assert_eq!(texts(&page, Mark::Entry), ["päivä.txt"]);
        let diff: Vec<&str> = texts(&page, Mark::Diff);
        assert!(diff.contains(&"+new") && diff.contains(&"+two") && diff.contains(&"+++ b/staged.txt"), "{diff:#?}");
    }

    #[test]
    fn a_branch_against_a_remote_is_the_commits_of_each_side_and_what_differs() {
        let rig = Rig::new();
        rig.pushed_there(2);
        rig.fetch();
        rig.here.change("mine.txt", "mine\n");
        let report = rig.report();
        let head = report.head().unwrap();
        let against = |remote: &str| report::against(head, remote).unwrap().clone();

        let page = look(&rig, What::Sides { branch: "main".to_string(), against: against("origin") });
        assert_eq!(page.title, "foo: main against origin/main");
        assert_eq!(
            texts(&page, Mark::Heading),
            ["here, and not on origin/main: to push", "on origin/main, and not here: to pull", "from origin/main to main"]
        );
        assert_eq!(texts(&page, Mark::Entry).len(), 3, "one here, two there");
        assert!(texts(&page, Mark::Diff).contains(&"+mine"));

        rig.here.git(&["push", "-q", "backup", "main"]);
        let page = look(&rig, What::Sides { branch: "main".to_string(), against: against("backup") });
        assert_eq!(page.lines, [(Mark::Note, "the two are the same".to_string())]);
    }

    #[test]
    fn each_stash_is_listed_with_its_paths() {
        let rig = Rig::new();
        assert_eq!(look(&rig, What::Stashes).lines, [(Mark::Note, "nothing is stashed".to_string())]);

        fs::write(rig.here.path().join("README"), "one\ntwo\n").unwrap();
        rig.here.git(&["stash", "-q", "-m", "half done"]);
        let page = look(&rig, What::Stashes);
        let headings: Vec<&str> = texts(&page, Mark::Heading);
        assert!(headings.len() == 1 && headings[0].starts_with("stash@{0}  ") && headings[0].ends_with("On main: half done"), "{headings:?}");
        assert!(texts(&page, Mark::Diff).iter().any(|line| line.contains("README")));
    }
}
