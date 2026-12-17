// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The tags of one repository, and how each stands on a remote that was
asked which it has: there, there as something else, or not there. A
fetch brings the tags of what it brings and a push of branches takes
none, so the ones made here are the ones a remote is likely to lack.
*/

use anyhow::Result;
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, SystemTime},
};

use crate::git::git;

pub(crate) const TAGS: &str = "refs/tags/";
/// A tag a line: its name, what it names, when it was made and what that says.
const FORMAT: &str = "--format=%(refname:strip=2)%00%(objectname)%00%(creatordate:unix)%00%(subject)";
const NEWEST_FIRST: &str = "--sort=-creatordate";

/// A tag of the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    /// The object it names: the tag's own when it is one with a message, else the commit.
    pub id: String,
    /// When it was made, in seconds since the epoch, and the first line of what it says.
    pub made: i64,
    pub subject: String,
}

/// How a tag here stands on a remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The remote has it, and it names the same there.
    Same,
    /// The remote has one of that name that names something else.
    Differs,
    /// The remote has none of that name.
    Absent,
}

/// The tags a remote said it has: what each names, by its name.
pub type There = HashMap<String, String>;

impl Listed {
    pub fn made(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.made.max(0).unsigned_abs())
    }

    fn read(line: &str) -> Option<Self> {
        let mut fields = line.split('\0');
        let (name, id, made, subject) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
        Some(Self { name: name.to_string(), id: id.to_string(), made: made.parse().unwrap_or_default(), subject: subject.to_string() })
    }

    /// How it stands on a remote that has the tags `there`.
    pub fn on(&self, there: &There) -> Standing {
        match there.get(&self.name) {
            Some(id) if *id == self.id => Standing::Same,
            Some(_) => Standing::Differs,
            None => Standing::Absent,
        }
    }
}

/// The tags of the repository at `dir`, the newest first.
pub fn list(dir: &Path) -> Result<Vec<Listed>> {
    let listed: String = git(dir, &["for-each-ref", FORMAT, NEWEST_FIRST, TAGS])?;
    Ok(listed.lines().filter_map(Listed::read).collect())
}

/// The tags in what `git ls-remote --tags --refs` wrote: an object and a ref a line.
pub fn read_remote(listed: &str) -> There {
    listed
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(id, name)| Some((name.trim().strip_prefix(TAGS)?.to_string(), id.trim().to_string())))
        .collect()
}

/* ===== tests =============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrepo::Rig;

    #[test]
    fn the_tags_of_a_repository_and_how_they_stand_on_a_remote() {
        let rig = Rig::new();
        rig.here.git(&["tag", "v1"]);
        rig.here.git(&["tag", "-a", "v2", "-m", "the second"]);
        rig.here.git(&["push", "-q", "origin", "v1"]);
        let listed = list(rig.here.path()).unwrap();
        let mut names: Vec<&str> = listed.iter().map(|tag| tag.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["v1", "v2"]);
        let v2: &Listed = listed.iter().find(|tag| tag.name == "v2").unwrap();
        assert_eq!(v2.subject, "the second");

        let there: There = read_remote(&git(rig.here.path(), &["ls-remote", "--tags", "--refs", "origin"]).unwrap());
        let standing = |name: &str| listed.iter().find(|tag| tag.name == name).unwrap().on(&there);
        assert_eq!((standing("v1"), standing("v2")), (Standing::Same, Standing::Absent));

        // the same name for something else there
        rig.here.work();
        rig.here.git(&["tag", "-f", "v1"]);
        let moved = list(rig.here.path()).unwrap();
        assert_eq!(moved.iter().find(|tag| tag.name == "v1").unwrap().on(&there), Standing::Differs);
    }

    #[test]
    fn what_a_remote_wrote_of_its_tags() {
        let there = read_remote("0123abc\trefs/tags/v1\n4567def\trefs/tags/rel/2\nffff\trefs/heads/main\n");
        assert_eq!(there.len(), 2);
        assert_eq!((there["v1"].as_str(), there["rel/2"].as_str()), ("0123abc", "4567def"));
    }
}
