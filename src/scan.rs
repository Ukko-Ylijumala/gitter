// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Finding the repositories under a directory and writing them as projects
for a configuration file, so a list of fifty is not typed by hand.

Which of them are wanted is the caller's to say: all, or those with a
remote owned by one of the names given. One whose commits are mostly
someone else's (a fork, a colleague's repository) is written `hidden`.
*/

use anyhow::{Context, Result};
use std::{
    collections::HashSet,
    fs,
    path::{self, Path, PathBuf},
};

use crate::{
    config::{Config, NewProject, ORIGIN, Urls},
    git::{self, Remote},
    giturl::RemoteUrl,
    paths::abbreviate_home,
};

/// What makes a directory a repository.
const GIT_DIR: &str = ".git";

/// What to look for.
#[derive(Debug, Clone, Default)]
pub struct ScanOpts {
    /// How many directories below a root a repository may be.
    pub depth: usize,
    /// Owners of remotes: with any, only repositories that have such a remote.
    pub owners: Vec<String>,
    /// Whose commits count as one's own; none for the name git is configured with.
    pub authors: Vec<String>,
}

/// What a scan found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scanned {
    /// The projects to add, by the names they would have.
    pub new: Vec<(String, NewProject)>,
    /// How many repositories the configuration already has.
    pub known: usize,
    /// How many were left out for having no remote of the owners asked for.
    pub foreign: usize,
}

/**
The repositories under `root`, at most `depth` directories below it, in
the order of their paths. A repository is not looked into: its submodules
and the repositories vendored inside it are its own business. Neither is
a directory whose `.git` is a file, which is a submodule or a second work
tree of a repository found elsewhere. Links are not followed.
*/
pub fn find_repos(root: &Path, depth: usize) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    walk(root, depth, &mut found);
    found
}

fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    match fs::symlink_metadata(dir.join(GIT_DIR)) {
        Ok(meta) if meta.is_dir() => return found.push(dir.to_path_buf()),
        Ok(_) => return,
        Err(_) => {}
    }
    if depth == 0 {
        return;
    }
    // a directory that cannot be read has no repositories to offer
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut below: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    below.sort();
    for dir in &below {
        walk(dir, depth - 1, found);
    }
}

/// The repositories under `roots` that `config` does not have yet, as projects for it.
pub fn scan(config: &Config, roots: &[PathBuf], opts: &ScanOpts) -> Result<Scanned> {
    let known: HashSet<PathBuf> = config.projects.iter().map(|project| same_place(&project.path)).collect();
    let mut names: HashSet<String> = config.projects.iter().map(|project| project.name.clone()).collect();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut scanned = Scanned::default();

    for root in roots {
        let root: PathBuf = path::absolute(root).with_context(|| format!("{}: not a path", root.display()))?;
        for repo in find_repos(&root, opts.depth) {
            // roots may overlap
            if !seen.insert(same_place(&repo)) {
                continue;
            }
            if known.contains(&same_place(&repo)) {
                scanned.known += 1;
                continue;
            }
            let remotes: Vec<Remote> = git::remotes(&repo).with_context(|| repo.display().to_string())?;
            if !opts.owners.is_empty() && !owned(&remotes, &opts.owners) {
                scanned.foreign += 1;
                continue;
            }
            let name: String = unique_name(&repo, &names);
            names.insert(name.clone());
            let project = NewProject {
                path: abbreviate_home(&repo),
                group: repo.parent().map(abbreviate_home),
                hidden: mostly_others(&repo, &opts.authors)?,
                url: sources(&repo, &remotes),
            };
            scanned.new.push((name, project));
        }
    }
    Ok(scanned)
}

/**
Where another machine would clone the repository at `repo` from: the URLs
of its `remotes`, first that of the one the branch checked out follows,
then its `origin`'s, then the rest as git lists them.
*/
pub fn sources(repo: &Path, remotes: &[Remote]) -> Option<Urls> {
    let followed: Option<String> = git::current_branch(repo).and_then(|branch| git::upstream_remote(repo, &branch));
    let rank = |remote: &&Remote| match &remote.name {
        name if Some(name) == followed.as_ref() => 0,
        name if name == ORIGIN => 1,
        _ => 2,
    };
    let mut ordered: Vec<&Remote> = remotes.iter().collect();
    ordered.sort_by_key(rank);
    Urls::of(ordered.into_iter().map(|remote| (remote.name.clone(), remote.url.clone())).collect())
}

/// A path to compare with another by: what it resolves to, or itself if it does not.
fn same_place(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn owned(remotes: &[Remote], owners: &[String]) -> bool {
    remotes.iter().map(|remote| RemoteUrl::parse(&remote.url)).any(|url| owners.iter().any(|owner| url.owned_by(owner)))
}

/**
Whether fewer than half of the commits at `repo` are by `authors`, or by
the name git is configured with there when none are given. A repository
with no commits, or nobody to call the author, is nobody else's.
*/
fn mostly_others(repo: &Path, authors: &[String]) -> Result<bool> {
    let configured: Vec<String>;
    let authors: &[String] = match authors {
        [] => {
            configured = git::user_name(repo).into_iter().collect();
            &configured
        }
        given => given,
    };
    if authors.is_empty() {
        return Ok(false);
    }
    let (own, total) = git::commit_share(repo, authors).with_context(|| repo.display().to_string())?;
    Ok(own * 2 < total)
}

/**
A name for the project at `repo` that none of `taken` has: its directory's
name, then with the directory above before it, then numbered.
*/
fn unique_name(repo: &Path, taken: &HashSet<String>) -> String {
    let part = |path: Option<&Path>| -> Option<String> {
        path.and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned())
    };
    let base: String = part(Some(repo)).unwrap_or_else(|| "project".to_string());
    if !taken.contains(&base) {
        return base;
    }
    let longer: String = match part(repo.parent()) {
        Some(above) => format!("{above}-{base}"),
        None => base,
    };
    if !taken.contains(&longer) {
        return longer;
    }
    (2..).map(|n| format!("{longer}-{n}")).find(|name| !taken.contains(name)).expect("a number not yet taken")
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrepo::TestRepo;
    use miniappkit::config::Layer;
    use std::slice;
    use tempfile::tempdir;

    fn empty_config() -> Config {
        Config::from_layers(&[], PathBuf::from("config.toml")).unwrap()
    }

    fn opts(owners: &[&str], authors: &[&str]) -> ScanOpts {
        ScanOpts {
            depth: 3,
            owners: owners.iter().map(|s| s.to_string()).collect(),
            authors: authors.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn names(scanned: &Scanned) -> Vec<&str> {
        scanned.new.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[test]
    fn repositories_are_found_and_not_looked_into() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        TestRepo::init(&root.join("foo"));
        TestRepo::init(&root.join("foo/vendor/inner"));
        TestRepo::init(&root.join("group/bar"));
        TestRepo::init(&root.join("a/b/c/deep"));
        fs::create_dir_all(root.join("plain/dir")).unwrap();
        fs::create_dir_all(root.join("tree")).unwrap();
        fs::write(root.join("tree/.git"), "gitdir: elsewhere\n").unwrap();

        assert_eq!(find_repos(root, 2), [root.join("foo"), root.join("group/bar")]);
        assert_eq!(find_repos(root, 4).len(), 3);
        assert_eq!(find_repos(&root.join("foo"), 0), [root.join("foo")]);
        assert!(find_repos(root, 0).is_empty());
    }

    #[test]
    fn only_the_owners_asked_for() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        TestRepo::init(&root.join("foo")).remote("origin", "git@example.com:alice/foo.git");
        TestRepo::init(&root.join("bar")).remote("origin", "https://example.com/bob/bar.git");
        let both = TestRepo::init(&root.join("baz"));
        both.remote("origin", "https://example.com/bob/baz.git");
        both.remote("fork", "git@example.org:Alice/baz.git");
        TestRepo::init(&root.join("bare"));

        let all = scan(&empty_config(), slice::from_ref(&root), &opts(&[], &["Alice"])).unwrap();
        assert_eq!(names(&all), ["bar", "bare", "baz", "foo"]);

        let hers = scan(&empty_config(), &[root.clone(), root.clone()], &opts(&["alice"], &["Alice"])).unwrap();
        assert_eq!(names(&hers), ["baz", "foo"]);
        assert_eq!((hers.known, hers.foreign), (0, 2));
        let (_, foo) = &hers.new[1];
        assert_eq!(foo.path, root.join("foo").display().to_string());
        assert_eq!(foo.group.as_deref(), Some(root.display().to_string().as_str()));
        assert_eq!(foo.url, Some(Urls::One("git@example.com:alice/foo.git".to_string())));

        // where to clone it from: what the branch follows before the origin, that before the rest
        let (_, baz) = &hers.new[0];
        let named = |urls: &Option<Urls>| -> Vec<String> { urls.clone().unwrap().named().into_keys().collect() };
        assert_eq!(named(&baz.url), ["origin", "fork"]);
        both.git(&["config", "branch.main.remote", "fork"]);
        assert_eq!(named(&sources(both.path(), &git::remotes(both.path()).unwrap())), ["fork", "origin"]);
        assert_eq!(all.new[1].1.url, None, "no remote, nowhere to clone from");
    }

    #[test]
    fn what_the_configuration_has_is_not_offered_again() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        TestRepo::init(&root.join("foo"));
        TestRepo::init(&root.join("other/foo"));
        TestRepo::init(&root.join("third/foo"));
        let text = format!("[project.foo]\npath = \"{}\"\n[project.third-foo]\npath = \"/srv/elsewhere\"\n", root.join("foo").display());
        let config = Config::from_layers(&[Layer { path: "config.toml".into(), text }], "config.toml".into()).unwrap();

        let scanned = scan(&config, &[root], &opts(&[], &["Alice"])).unwrap();
        assert_eq!(scanned.known, 1);
        assert_eq!(names(&scanned), ["other-foo", "third-foo-2"]);
    }

    #[test]
    fn mostly_someone_elses_is_hidden() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let fork = TestRepo::init(&root.join("fork"));
        fork.commit("Bob Example", "bob@example.com");
        fork.commit("Bob Example", "bob@example.com");
        fork.commit("Alice Example", "alice@example.com");
        let own = TestRepo::init(&root.join("own"));
        own.commit("Alice Example", "alice@example.com");
        own.commit("Bob Example", "bob@example.com");
        TestRepo::init(&root.join("new"));

        let scanned = scan(&empty_config(), &[root], &opts(&[], &["Alice Example"])).unwrap();
        let hidden: Vec<(&str, bool)> = scanned.new.iter().map(|(name, p)| (name.as_str(), p.hidden)).collect();
        assert_eq!(hidden, [("fork", true), ("new", false), ("own", false)]);
    }
}
