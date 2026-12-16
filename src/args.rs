// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

//! CLI argument handling.

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

/// How far below a root `scan` looks unless told.
const SCAN_DEPTH: usize = 4;

/// Keeps many git projects in sync with each of their remotes.
#[derive(Debug, Parser)]
#[command(name = "gitter", version, about)]
pub struct Cli {
    /// The configuration file, instead of gitter/config.toml in the configuration home.
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Never ask for a passphrase or about a host's key: a host that needs one is passed over.
    #[arg(long, global = true)]
    pub no_prompt: bool,

    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

/// The projects a command is of, and whether it only says what it would do.
#[derive(Debug, Args)]
pub struct Which {
    /// Only these projects [default: all that are not hidden or skipped].
    #[arg(value_name = "PROJECT")]
    pub projects: Vec<String>,

    /// Also the projects that are hidden.
    #[arg(short, long)]
    pub all: bool,

    /// Say what would be done (after a fetch, where that tells), and do none of it.
    #[arg(short = 'n', long)]
    pub dry_run: bool,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// List the projects of the configuration and where their remotes are.
    List {
        /// Also the projects that are hidden or skipped.
        #[arg(short, long)]
        all: bool,
    },

    /// Show where each project stands against its remotes, as of the last fetch.
    Status {
        /// Also the projects that are hidden or skipped.
        #[arg(short, long)]
        all: bool,

        /// A row for every branch kept in sync, not only the one checked out.
        #[arg(short, long)]
        branches: bool,

        /// Exit with status 2 if anything is uncommitted, stashed or out of sync.
        #[arg(long)]
        check: bool,
    },

    /// Fetch every remote of the projects, each host asked first whether it is there.
    Fetch {
        /// Only these projects [default: all that are not hidden or skipped].
        #[arg(value_name = "PROJECT")]
        projects: Vec<String>,

        /// Also the projects that are hidden.
        #[arg(short, long)]
        all: bool,
    },

    /// Fetch, fast-forward what is behind and push what is ahead; nothing is forced.
    Sync {
        #[command(flatten)]
        which: Which,

        /// Push to the mirrors too.
        #[arg(short, long)]
        mirrors: bool,

        /// Rebase the branch checked out where it has diverged from its remote.
        #[arg(long, conflicts_with = "merge")]
        rebase: bool,

        /// Merge the remote's side into the branch checked out where it has diverged.
        #[arg(long)]
        merge: bool,
    },

    /// Fetch and fast-forward: bring here what the other machine pushed. Nothing is pushed.
    Arrive {
        #[command(flatten)]
        which: Which,
    },

    /// Push everything, the mirrors too, and say what is still only on this machine.
    Leave {
        #[command(flatten)]
        which: Which,
    },

    /// Clone the projects that are not on this machine, from the url the configuration has for each.
    Clone {
        #[command(flatten)]
        which: Which,
    },

    /// Print the URLs of the remotes of the projects that are here, as tables for a file to include.
    Urls,

    /// Find repositories and print them as projects for the configuration file.
    Scan {
        /// The directories to look under.
        #[arg(required = true, value_name = "DIR")]
        roots: Vec<PathBuf>,

        /// Only repositories with a remote owned by NAME: alice, team/sub, example.com/alice.
        #[arg(long, value_name = "NAME")]
        owner: Vec<String>,

        /// Whose commits are one's own, by name or address [default: git's user.name].
        #[arg(long, value_name = "TEXT")]
        author: Vec<String>,

        /// How many directories below a DIR a repository may be.
        #[arg(long, default_value_t = SCAN_DEPTH, value_name = "N")]
        depth: usize,
    },

    /// Add the repository at DIR to the end of the configuration file.
    Add {
        /// A directory in the repository [default: the current one].
        #[arg(value_name = "DIR")]
        path: Option<PathBuf>,

        /// What to call the project [default: its directory's name].
        #[arg(long)]
        name: Option<String>,

        /// The heading to list it under.
        #[arg(long)]
        group: Option<String>,

        /// Keep it in sync but off the list.
        #[arg(long)]
        hidden: bool,
    },
}
