// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What each project of the configuration is on this machine: whether it is
there, which remotes it has, which column each of them is in and what is
done with it. Read from the repositories on disk; nothing here reaches a
remote.
*/

use crate::{
    config::{Config, Project, Role},
    drift,
    git::{self, Remote},
    giturl::RemoteUrl,
};

/// The label of the column for remotes that are paths on this machine.
const LOCAL_LABEL: &str = "local";

/// The column a remote is in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Place {
    /// A host of the configuration, by its label.
    Host(String),
    /// A host the configuration does not have, by its name: seen rather than lost.
    Unlisted(String),
    /// A path on this machine.
    Local,
}

/// A remote of a project, placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInfo {
    pub name: String,
    pub url: String,
    pub place: Place,
    pub role: Role,
}

/// A project's work tree, as found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkout {
    /// A repository, with the branch checked out (none: a detached HEAD) and its remotes.
    Ready { branch: Option<String>, remotes: Vec<RemoteInfo> },
    /// Nothing at the path: not cloned on this machine.
    Missing,
    /// Something at the path that git will not read, and what git said.
    Broken(String),
}

/// A project of the configuration and what is at its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item<'a> {
    pub project: &'a Project,
    pub checkout: Checkout,
    /// What the configuration says of the project that the repository does not bear out.
    pub warnings: Vec<String>,
}

impl Place {
    /// The column's heading.
    pub fn label(&self) -> &str {
        match self {
            Self::Host(label) => label,
            Self::Unlisted(host) => host,
            Self::Local => LOCAL_LABEL,
        }
    }

    fn of(url: &str, config: &Config) -> Self {
        match RemoteUrl::parse(url).host {
            Some(host) => match config.label_of(&host) {
                Some(label) => Self::Host(label.to_string()),
                None => Self::Unlisted(host),
            },
            None => Self::Local,
        }
    }
}

impl Checkout {
    /// The remotes of a repository; none for anything else.
    pub fn remotes(&self) -> &[RemoteInfo] {
        match self {
            Self::Ready { remotes, .. } => remotes,
            _ => &[],
        }
    }
}

/**
What is done with the remote `name` of `project` for a branch that follows
`upstream`: what the configuration says, and without a word from it, the
remote the branch follows (or the only one of `all` there is) is synced
and any other is a mirror.
*/
pub fn role_of(project: &Project, name: &str, upstream: Option<&str>, all: &[&str]) -> Role {
    if let Some(role) = project.remote.get(name) {
        return *role;
    }
    let followed: Option<&str> = upstream.filter(|upstream| all.contains(upstream)).or(match all {
        [only] => Some(only),
        _ => None,
    });
    if followed == Some(name) { Role::Sync } else { Role::Mirror }
}

/// What `project` is on this machine.
pub fn survey<'a>(config: &Config, project: &'a Project) -> Item<'a> {
    if !project.path.exists() {
        return Item { project, checkout: Checkout::Missing, warnings: Vec::new() };
    }
    let found: Vec<Remote> = match git::remotes(&project.path) {
        Ok(found) => found,
        Err(e) => return Item { project, checkout: Checkout::Broken(format!("{e:#}")), warnings: Vec::new() },
    };
    let branch: Option<String> = git::current_branch(&project.path);

    let names: Vec<&str> = found.iter().map(|remote| remote.name.as_str()).collect();
    let upstream: Option<String> = branch.as_deref().and_then(|branch| git::upstream_remote(&project.path, branch));
    let roles: Vec<Role> = names.iter().map(|name| role_of(project, name, upstream.as_deref(), &names)).collect();

    let mut warnings: Vec<String> = project
        .remote
        .keys()
        .filter(|name| !found.iter().any(|remote| remote.name == **name))
        .map(|name| format!("{}: remote.{name} is given a role, but the repository has no such remote", project.name))
        .collect();
    let pairs: Vec<(&str, &str)> = found.iter().map(|remote| (remote.name.as_str(), remote.url.as_str())).collect();
    if drift::differs(project, &pairs) {
        warnings.push(format!("{}: the remotes of its repository are not the ones the configuration has", project.name));
    }

    let remotes: Vec<RemoteInfo> = found
        .into_iter()
        .zip(roles)
        .map(|(Remote { name, url }, role)| RemoteInfo { place: Place::of(&url, config), name, url, role })
        .collect();
    Item { project, checkout: Checkout::Ready { branch, remotes }, warnings }
}

/**
The columns `items` need: the hosts of the configuration in its order,
all of them, so the table is the same shape whatever is listed; then
whatever else the remotes are on, in the order met.
*/
pub fn columns<'i>(config: &Config, items: impl IntoIterator<Item = &'i Item<'i>>) -> Vec<Place> {
    let mut columns: Vec<Place> = config.hosts.keys().map(|label| Place::Host(label.clone())).collect();
    for remote in items.into_iter().flat_map(|item| item.checkout.remotes()) {
        if !columns.contains(&remote.place) {
            columns.push(remote.place.clone());
        }
    }
    columns
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrepo::TestRepo;
    use miniappkit::config::Layer;
    use std::path::{Path, PathBuf};
    use tempfile::tempdir;

    fn config_for(dir: &Path, extra: &str) -> Config {
        let text = format!(
            "[host.forge]\nmatch = [\"example.com\"]\n[host.work]\nmatch = [\"git.example.org\"]\n\
             [project.foo]\npath = \"{}\"\n{extra}",
            dir.display()
        );
        Config::from_layers(&[Layer { path: PathBuf::from("config.toml"), text }], PathBuf::from("config.toml")).unwrap()
    }

    fn roles(item: &Item) -> Vec<(String, Place, Role)> {
        item.checkout.remotes().iter().map(|r| (r.name.clone(), r.place.clone(), r.role)).collect()
    }

    #[test]
    fn remotes_are_placed_and_given_roles() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        repo.remote("origin", "git@example.com:alice/foo.git");
        repo.remote("work", "git@git.example.org:team/foo.git");
        repo.remote("other", "https://example.net/alice/foo.git");
        repo.remote("disk", "/srv/git/foo.git");
        repo.git(&["config", "branch.main.remote", "work"]);

        let config = config_for(repo.path(), "remote.disk = \"ignore\"\nremote.gone = \"sync\"\n");
        let item = survey(&config, &config.projects[0]);
        assert!(matches!(&item.checkout, Checkout::Ready { branch: Some(b), .. } if b == "main"));
        assert_eq!(roles(&item), [
            ("disk".to_string(), Place::Local, Role::Ignore),
            ("origin".to_string(), Place::Host("forge".into()), Role::Mirror),
            ("other".to_string(), Place::Unlisted("example.net".into()), Role::Mirror),
            ("work".to_string(), Place::Host("work".into()), Role::Sync),
        ]);
        assert_eq!(item.warnings.len(), 1);
        assert!(item.warnings[0].contains("remote.gone"));

        let labels: Vec<String> = columns(&config, &[item]).iter().map(|p| p.label().to_string()).collect();
        assert_eq!(labels, ["forge", "work", "local", "example.net"]);
    }

    #[test]
    fn an_only_remote_is_synced() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        repo.remote("upstream", "git@example.com:alice/foo.git");
        let config = config_for(repo.path(), "");
        assert_eq!(roles(&survey(&config, &config.projects[0])), [(
            "upstream".to_string(),
            Place::Host("forge".into()),
            Role::Sync
        )]);
    }

    #[test]
    fn two_remotes_and_none_followed_are_both_mirrors() {
        let tmp = tempdir().unwrap();
        let repo = TestRepo::init(&tmp.path().join("foo"));
        repo.remote("a", "git@example.com:alice/foo.git");
        repo.remote("b", "git@git.example.org:alice/foo.git");
        let config = config_for(repo.path(), "");
        assert!(roles(&survey(&config, &config.projects[0])).iter().all(|(_, _, role)| *role == Role::Mirror));
    }

    #[test]
    fn missing_and_broken() {
        let tmp = tempdir().unwrap();
        let config = config_for(&tmp.path().join("nowhere"), "");
        assert_eq!(survey(&config, &config.projects[0]).checkout, Checkout::Missing);

        let config = config_for(tmp.path(), "");
        assert!(matches!(survey(&config, &config.projects[0]).checkout, Checkout::Broken(_)));
    }
}
