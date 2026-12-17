// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What the filter's text asks of a project. Every word must hold: a plain
word is looked for in the project's name, group, branch and path, and a
scoped one asks one thing: `is:dirty`, `g:tools`, `h:forge`, `b:main`.
*/

use minitui::{FilterTerm, contains_folded};
use strum::{EnumIter, IntoEnumIterator, IntoStaticStr};

use crate::{
    config::Role,
    inventory::Checkout,
    paths::abbreviate_home,
    report::Report,
    status::{Standing, Status},
};

/// The scopes a word of the filter may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum Scope {
    /// A [Flag] that holds.
    Is,
    /// The group.
    G,
    /// A host the project has a remote on, by the column's label.
    H,
    /// The branch checked out.
    B,
}

/// What `is:` can ask of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum Flag {
    /// Work that its synced remotes lack, or a state that cannot be read.
    Attention,
    /// Nothing of that.
    Clean,
    /// Changed or untracked paths.
    Dirty,
    Stashed,
    /// A rebase, a merge or the like begun and not finished.
    Busy,
    /// A branch with commits a synced remote lacks.
    Ahead,
    /// A branch lacking commits a synced remote has.
    Behind,
    Diverged,
    /// A branch a synced remote does not have.
    Absent,
    /// A mirror that is not where the branch is.
    Lagging,
    /// Not cloned on this machine.
    Missing,
    Hidden,
    Held,
    /// Remotes in its repository that are not the ones the configuration has URLs for.
    Drift,
}

impl Scope {
    fn named(name: &str) -> Option<Self> {
        Self::iter().find(|scope| <&str>::from(scope) == name)
    }
}

impl Flag {
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// Whether it holds for the project of `report`.
    pub fn holds(self, report: &Report) -> bool {
        let status: Option<&Status> = report.standing();
        let any = |role: Role, test: fn(Standing) -> bool| {
            status.is_some_and(|status| {
                status.branches.iter().flat_map(|branch| &branch.against).any(|a| a.role == role && test(a.standing))
            })
        };
        match self {
            Self::Attention => report.needs_attention(),
            Self::Clean => status.is_some() && !report.needs_attention(),
            Self::Dirty => status.is_some_and(|status| status.local.dirty() > 0),
            Self::Stashed => status.is_some_and(|status| status.local.stashes > 0),
            Self::Busy => status.is_some_and(|status| status.local.busy.is_some()),
            Self::Ahead => any(Role::Sync, |standing| matches!(standing, Standing::Ahead(_))),
            Self::Behind => any(Role::Sync, |standing| matches!(standing, Standing::Behind(_))),
            Self::Diverged => any(Role::Sync, |standing| matches!(standing, Standing::Diverged { .. })),
            Self::Absent => any(Role::Sync, |standing| standing == Standing::Absent),
            Self::Lagging => any(Role::Mirror, |standing| standing != Standing::InSync),
            Self::Missing => matches!(report.item.checkout, Checkout::Missing) && !report.project().skip,
            Self::Hidden => report.project().hidden,
            Self::Held => report.project().hold,
            Self::Drift => !report.project().urls.is_empty() && !report.drift().is_empty(),
        }
    }
}

/**
Whether the project of `report` is what `filter` asks for; `filter` is in
lower case already. A word still being typed (`is:`, `is:di`) asks what
it could become, so the list does not empty between two keys.
*/
pub fn matches(report: &Report, filter: &str) -> bool {
    FilterTerm::words(filter).all(|term| holds(report, &term))
}

fn holds(report: &Report, term: &FilterTerm) -> bool {
    let Some(scope) = term.scope.and_then(Scope::named) else {
        return plain(report, term.word);
    };
    let value: &str = term.value();
    match scope {
        Scope::Is => {
            let mut named = Flag::iter().filter(|flag| flag.name().starts_with(value)).peekable();
            // exactly named, or as far as it is typed: any it could become
            match Flag::iter().find(|flag| flag.name() == value) {
                Some(flag) => flag.holds(report),
                None => named.peek().is_some() && named.any(|flag| flag.holds(report)),
            }
        }
        Scope::G => report.project().group.as_deref().is_some_and(|group| contains_folded(group, value)),
        Scope::H => {
            value.is_empty() || report.item.checkout.remotes().iter().any(|remote| contains_folded(remote.place.label(), value))
        }
        Scope::B => contains_folded(&report.branch_label(), value),
    }
}

fn plain(report: &Report, word: &str) -> bool {
    let project = report.project();
    contains_folded(&project.name, word)
        || project.group.as_deref().is_some_and(|group| contains_folded(group, word))
        || contains_folded(&report.branch_label(), word)
        || contains_folded(&abbreviate_home(&project.path), word)
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::fake;

    /// The names of the made-up projects that `filter` leaves.
    fn left(filter: &str) -> Vec<String> {
        let config = fake::config();
        let survey = fake::survey(&config);
        survey.reports.iter().filter(|report| matches(report, filter)).map(|report| report.project().name.clone()).collect()
    }

    #[test]
    fn a_word_is_in_the_name_the_group_the_branch_or_the_path() {
        assert_eq!(left(""), ["gamma", "alpha", "beta", "delta", "epsilon"]);
        assert_eq!(left("alp"), ["alpha"]);
        assert_eq!(left("tools"), ["alpha", "beta"]);
        assert_eq!(left("master"), ["gamma"]);
        assert_eq!(left("/nowhere/be"), ["beta"]);
        assert_eq!(left("tools main be"), ["beta"], "every word must hold");
        assert!(left("zeta").is_empty());
    }

    #[test]
    fn flags_say_what_state_a_project_is_in() {
        assert_eq!(left("is:attention"), ["gamma", "beta"]);
        assert_eq!(left("is:clean"), ["alpha", "delta"], "a mirror that lags asks for nothing");
        assert_eq!(left("is:dirty"), ["beta"]);
        assert_eq!(left("is:ahead"), ["beta"]);
        assert_eq!(left("is:behind"), ["gamma"]);
        assert_eq!(left("is:diverged"), ["gamma"], "a branch that is not checked out counts");
        assert_eq!(left("is:lagging"), ["alpha"]);
        assert_eq!(left("is:missing"), ["epsilon"]);
        assert_eq!(left("is:hidden"), ["delta"]);
        assert!(left("is:stashed").is_empty() && left("is:busy").is_empty() && left("is:held").is_empty());
        assert!(left("is:drift").is_empty(), "what the configuration has no URL for is the repository's to say");
    }

    #[test]
    fn a_flag_half_typed_asks_what_it_could_become() {
        assert_eq!(left("is:"), ["gamma", "alpha", "beta", "delta", "epsilon"]);
        assert_eq!(left("is:d"), ["gamma", "beta"], "dirty or diverged");
        assert_eq!(left("is:di"), ["gamma", "beta"]);
        assert_eq!(left("is:dir"), ["beta"]);
        assert!(left("is:nothing").is_empty());
    }

    #[test]
    fn the_other_scopes_and_one_that_is_none() {
        assert_eq!(left("g:lib"), ["delta", "epsilon"]);
        assert_eq!(left("h:work"), ["gamma", "alpha"]);
        assert_eq!(left("h:forge is:ahead"), ["beta"]);
        assert_eq!(left("b:mast"), ["gamma"]);
        assert!(left("x:alpha").is_empty(), "no such scope: the word as it stands");
    }
}
