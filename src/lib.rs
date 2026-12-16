// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Keeping many git projects in sync with each of their remotes.

The projects are the ones a configuration file lists; nothing about
whose they are or where they are hosted is built in. `config` reads that
file, `inventory` looks at what each listed project is on this machine,
and `scan` writes entries for the file from the repositories it finds.
*/

pub mod args;
pub mod config;
pub mod git;
pub mod giturl;
pub mod inventory;
pub mod par;
pub mod paths;
pub mod report;
pub mod scan;
pub mod status;
pub mod tui;

#[cfg(test)]
pub(crate) mod testrepo;
