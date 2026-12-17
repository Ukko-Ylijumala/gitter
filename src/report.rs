// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The projects looked at, all at once: what each is on this machine and
where it stands, with the wording of it that the plain tables and the TUI
share. Nothing here reaches a remote.
*/

use anyhow::Result;
use std::time::{Duration, SystemTime};
use timesince::DurationFormat;

use crate::{
    config::{Config, Project, Role},
    drift::{self, Drift},
    inventory::{Checkout, Item, Place, RemoteInfo, columns, survey},
    par::par_map,
    status::{Against, Branch, Status, status},
};

/// A cell with nothing in it.
pub const NONE: &str = "-";
/// The branch of a work tree that is on none.
pub const DETACHED: &str = "(detached)";

/// A project, what is at its path, and where that stands.
#[derive(Debug)]
pub struct Report<'a> {
    pub item: Item<'a>,
    /// [None] for a project that is not a repository here.
    pub status: Option<Result<Status>>,
}

/// Every project looked at, and the columns their remotes need.
#[derive(Debug)]
pub struct Survey<'a> {
    pub reports: Vec<Report<'a>>,
    pub places: Vec<Place>,
    /// When the looking was done.
    pub taken: SystemTime,
}

impl<'a> Report<'a> {
    /// `project` looked at; a skipped one is not.
    pub fn of(config: &Config, project: &'a Project) -> Self {
        let item: Item = match project.skip {
            true => Item { project, checkout: Checkout::Missing, warnings: Vec::new() },
            false => survey(config, project),
        };
        let status: Option<Result<Status>> = match &item.checkout {
            Checkout::Ready { remotes, .. } => Some(status(project, remotes)),
            _ => None,
        };
        Self { item, status }
    }

    pub fn project(&self) -> &'a Project {
        self.item.project
    }

    /// Where it stands, when that could be read.
    pub fn standing(&self) -> Option<&Status> {
        self.status.as_ref().and_then(|status| status.as_ref().ok())
    }

    /// The branch checked out, when it has commits.
    pub fn head(&self) -> Option<&Branch> {
        self.standing().and_then(Status::head)
    }

    /// Whether the project has work no remote has, or cannot be told.
    pub fn needs_attention(&self) -> bool {
        match &self.status {
            Some(Ok(status)) => status.needs_attention(),
            Some(Err(_)) => true,
            None => matches!(self.item.checkout, Checkout::Broken(_)),
        }
    }

    /// The remotes its repository and the configuration do not agree on; none of a project that is not a repository here.
    pub fn drift(&self) -> Vec<Drift> {
        let remotes: Vec<(&str, &str)> = self.item.checkout.remotes().iter().map(|remote| (remote.name.as_str(), remote.url.as_str())).collect();
        match self.item.checkout {
            Checkout::Ready { .. } => drift::of(self.item.project, &remotes),
            _ => Vec::new(),
        }
    }

    /// Why the project has no branch to show, and its flags.
    pub fn notes(&self) -> Vec<&'static str> {
        let project: &Project = self.item.project;
        let mut notes: Vec<&str> = Vec::new();
        match &self.item.checkout {
            Checkout::Missing if !project.skip => notes.push("not cloned here"),
            Checkout::Broken(_) => notes.push("not a repository"),
            _ => {}
        }
        if matches!(self.status, Some(Err(_))) {
            notes.push("unreadable");
        }
        for (flag, note) in [(project.skip, "skipped"), (project.hidden, "hidden"), (project.hold, "held")] {
            if flag {
                notes.push(note);
            }
        }
        notes
    }

    /// The name of the branch checked out, or what there is in its place.
    pub fn branch_label(&self) -> String {
        match (self.head(), &self.item.checkout) {
            (Some(head), _) => head.name.clone(),
            (None, Checkout::Ready { branch: Some(unborn), .. }) if self.standing().is_some() => {
                format!("{unborn} (no commits)")
            }
            (None, Checkout::Ready { branch: Some(branch), .. }) => branch.clone(),
            (None, Checkout::Ready { branch: None, .. }) => DETACHED.to_string(),
            (None, _) => NONE.to_string(),
        }
    }

    /**
    What is in the work tree and on no remote, how many other branches
    are out of sync, and the notes; `clean` when there is none of it.
    */
    pub fn local_label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(status) = self.standing() {
            if status.local.dirty() > 0 {
                parts.push(format!("{} changed", status.local.dirty()));
            }
            if status.local.stashes > 0 {
                parts.push(format!("{} stashed", status.local.stashes));
            }
            if let Some(busy) = status.local.busy {
                parts.push(format!("in a {busy}"));
            }
            let others: usize = status.others().filter(|branch| branch.unsettled()).count();
            if others > 0 {
                parts.push(format!("+{others} br"));
            }
        }
        parts.extend(self.notes().into_iter().map(str::to_string));
        if parts.is_empty() { "clean".to_string() } else { parts.join(", ") }
    }

    /// The project's remotes that are in `place`.
    pub fn remotes_in<'s>(&'s self, place: &'s Place) -> impl Iterator<Item = &'s RemoteInfo> {
        self.item.checkout.remotes().iter().filter(move |remote| remote.place == *place)
    }

    /// Where `branch` stands against the remotes in `place`, in words; [NONE] without any.
    pub fn cell(&self, branch: Option<&Branch>, place: &Place) -> String {
        let here: Vec<String> = self
            .remotes_in(place)
            .filter_map(|remote| {
                Some(match against(branch?, &remote.name) {
                    Some(against) if against.role == Role::Sync => against.standing.to_string(),
                    Some(against) => format!("{} ({})", against.standing, against.role),
                    None => Role::Ignore.to_string(),
                })
            })
            .collect();
        if here.is_empty() { NONE.to_string() } else { here.join(", ") }
    }
}

impl<'a> Survey<'a> {
    /**
    The projects of `config` looked at, on as many threads as there are
    cores: all of them, or without those that are hidden or skipped.
    */
    pub fn take(config: &'a Config, all: bool) -> Self {
        let shown: Vec<&Project> =
            config.projects.iter().filter(|project| all || !(project.hidden || project.skip)).collect();
        let reports: Vec<Report> = par_map(&shown, |project| Report::of(config, project));
        let items: Vec<&Item> = reports.iter().map(|report| &report.item).collect();
        let places: Vec<Place> = columns(config, items);
        Self { reports, places, taken: SystemTime::now() }
    }

    /// How many of the projects need attention.
    pub fn attention(&self) -> usize {
        self.reports.iter().filter(|report| report.needs_attention()).count()
    }
}

/// How `branch` stands against the remote called `remote`; none when that one is ignored.
pub fn against<'b>(branch: &'b Branch, remote: &str) -> Option<&'b Against> {
    branch.against.iter().find(|against| against.remote == remote)
}

/// When the last commit of `branch` was made.
pub fn committed(branch: &Branch) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(branch.committed.max(0).unsigned_abs())
}

/// How long before `now` `when` was.
pub fn age(when: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(when).unwrap_or_default()
}

/// How long before `now` `when` was, in words: `25 min ago`.
pub fn ago(when: SystemTime, now: SystemTime) -> String {
    DurationFormat::AGO.format(age(when, now))
}
