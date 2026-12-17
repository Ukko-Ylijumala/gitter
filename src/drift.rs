// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Where the remotes of a project's repository are not the ones the
configuration has URLs for: one of them only has it, or both do and
point it at different places. The configuration is what another machine
clones the project by, so what it lacks is lacking there.

Either side can be given what the other has ([crate::edit]): the
configuration takes the repository's remotes as they are, or the
repository is given what the configuration says, where nothing is
removed from it.
*/

use crate::{config::Project, edit::RemoteStep};

/// One remote the repository and the configuration do not agree on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    /// The repository has it, and the configuration no URL for it.
    Unwritten { name: String, url: String },
    /// The configuration has a URL for it, and the repository no such remote.
    Unmade { name: String, url: String },
    /// Both have it, at different URLs: the repository's and the configuration's.
    Moved { name: String, here: String, written: String },
}

/// Which of the two is right, and the other given what it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Repository,
    Configuration,
}

impl Drift {
    pub fn name(&self) -> &str {
        match self {
            Self::Unwritten { name, .. } | Self::Unmade { name, .. } | Self::Moved { name, .. } => name,
        }
    }

    /// What gives the repository what the configuration has of it; nothing for a remote only the repository has.
    pub fn step(&self) -> Option<RemoteStep> {
        match self {
            Self::Unwritten { .. } => None,
            Self::Unmade { name, url } => Some(RemoteStep::Add { name: name.clone(), url: url.clone() }),
            Self::Moved { name, written, .. } => Some(RemoteStep::SetUrl { name: name.clone(), url: written.clone() }),
        }
    }
}

/**
What `project`'s repository, whose remotes are `remotes` (a name and a
URL each), and the configuration do not agree on: the repository's
remotes in their order, then what only the configuration has.
*/
pub fn of(project: &Project, remotes: &[(&str, &str)]) -> Vec<Drift> {
    let here = remotes.iter().filter_map(|(name, url)| match project.urls.get(*name) {
        Some(written) if written == url => None,
        Some(written) => Some(Drift::Moved { name: name.to_string(), here: url.to_string(), written: written.clone() }),
        None => Some(Drift::Unwritten { name: name.to_string(), url: url.to_string() }),
    });
    let written = project.urls.iter().filter(|(name, _)| !remotes.iter().any(|(here, _)| here == name));
    here.chain(written.map(|(name, url)| Drift::Unmade { name: name.clone(), url: url.clone() })).collect()
}

/**
Whether the two differ where the configuration says anything: a project
it has no URL for is one it leaves to the repository, and nothing is
amiss with that.
*/
pub fn differs(project: &Project, remotes: &[(&str, &str)]) -> bool {
    !project.urls.is_empty() && !of(project, remotes).is_empty()
}

/* ===== tests =============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use miniappkit::config::Layer;
    use std::path::PathBuf;

    fn project(table: &str) -> Project {
        let file = PathBuf::from("config.toml");
        let text: String = format!("[project.foo]\npath = \"/nowhere/foo\"\n{table}");
        Config::from_layers(&[Layer { path: file.clone(), text }], file).unwrap().projects.remove(0)
    }

    #[test]
    fn what_only_one_has_and_what_both_have_elsewhere() {
        let foo = project("url = { origin = \"git@forge.example.org:me/foo.git\", work = \"git@work.example.org:team/foo.git\" }\n");
        let level = [("origin", "git@forge.example.org:me/foo.git"), ("work", "git@work.example.org:team/foo.git")];
        assert!(of(&foo, &level).is_empty() && !differs(&foo, &level));

        let drifted = [("origin", "git@elsewhere.example.org:me/foo.git"), ("backup", "/srv/git/foo.git")];
        let found = of(&foo, &drifted);
        assert_eq!(found.iter().map(Drift::name).collect::<Vec<_>>(), ["origin", "backup", "work"]);
        assert!(matches!(&found[0], Drift::Moved { here, written, .. } if here.contains("elsewhere") && written.contains("forge")));
        assert!(matches!(found[1], Drift::Unwritten { .. }) && matches!(found[2], Drift::Unmade { .. }));
        assert!(differs(&foo, &drifted));
        assert_eq!(
            found.iter().filter_map(Drift::step).collect::<Vec<_>>(),
            [
                RemoteStep::SetUrl { name: "origin".to_string(), url: "git@forge.example.org:me/foo.git".to_string() },
                RemoteStep::Add { name: "work".to_string(), url: "git@work.example.org:team/foo.git".to_string() },
            ]
        );
    }

    #[test]
    fn a_project_the_configuration_has_no_url_for_is_left_to_its_repository() {
        let foo = project("");
        let remotes = [("origin", "git@forge.example.org:me/foo.git")];
        assert_eq!(of(&foo, &remotes).len(), 1, "it could be written down");
        assert!(!differs(&foo, &remotes), "but nothing is amiss");
    }
}
