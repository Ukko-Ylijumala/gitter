// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use gitter::{
    args::{Cli, Cmd},
    config::{Config, NewProject, Project, Role, append_project, render_project},
    git,
    inventory::{Checkout, Item, Place, columns, survey},
    paths::abbreviate_home,
    scan::{ScanOpts, scan},
};
use miniutils::simple_tabulate;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

/// A cell with nothing in it.
const NONE: &str = "-";

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let config: Config = Config::load(cli.config.as_deref())?;
    match cli.cmd {
        // the TUI's place, once there is one
        None => list(&config, false),
        Some(Cmd::List { all }) => list(&config, all),
        Some(Cmd::Scan { roots, owner, author, depth }) => {
            print_scan(&config, &roots, &ScanOpts { depth, owners: owner, authors: author })
        }
        Some(Cmd::Add { path, name, group, hidden }) => add(&config, path.as_deref(), name, group, hidden),
    }
}

/* ===== list ================================================================ */

/// `gitter list`: the projects, and each one's remotes under the hosts they are on.
fn list(config: &Config, all: bool) -> Result<()> {
    if config.projects.is_empty() {
        println!("no projects in {}", config.file.display());
        println!("`gitter scan DIR >> FILE` writes them from the repositories under DIR, `gitter add` adds one");
        return Ok(());
    }
    let shown = |project: &&Project| all || !(project.hidden || project.skip);
    // a skipped project is not looked at, listed or not
    let items: Vec<Item> = config
        .projects
        .iter()
        .filter(shown)
        .map(|project| match project.skip {
            true => Item { project, checkout: Checkout::Missing, warnings: Vec::new() },
            false => survey(config, project),
        })
        .collect();
    let places: Vec<Place> = columns(config, &items);

    let mut headers: Vec<&str> = vec!["project", "group", "branch"];
    headers.extend(places.iter().map(Place::label));
    headers.extend(["notes", "path"]);
    let rows: Vec<Vec<String>> = items.iter().map(|item| row(item, &places)).collect();
    for line in simple_tabulate(rows, Some(&headers)) {
        println!("{line}");
    }

    let unlisted: usize = config.projects.len() - items.len();
    if unlisted > 0 {
        println!("\n{unlisted} hidden or skipped (--all lists them)");
    }
    for warning in items.iter().flat_map(|item| &item.warnings) {
        eprintln!("warning: {warning}");
    }
    Ok(())
}

fn row(item: &Item, places: &[Place]) -> Vec<String> {
    let project: &Project = item.project;
    let branch: String = match &item.checkout {
        Checkout::Ready { branch: Some(branch), .. } => branch.clone(),
        Checkout::Ready { branch: None, .. } => "(detached)".to_string(),
        _ => NONE.to_string(),
    };
    let mut notes: Vec<&str> = Vec::new();
    match &item.checkout {
        Checkout::Missing if !project.skip => notes.push("not cloned here"),
        Checkout::Broken(_) => notes.push("not a repository"),
        _ => {}
    }
    for (flag, note) in [(project.skip, "skipped"), (project.hidden, "hidden"), (project.hold, "held")] {
        if flag {
            notes.push(note);
        }
    }

    let mut row: Vec<String> = vec![project.name.clone(), project.group.clone().unwrap_or_else(|| NONE.to_string()), branch];
    row.extend(places.iter().map(|place| cell(item, place)));
    row.push(if notes.is_empty() { NONE.to_string() } else { notes.join(", ") });
    row.push(abbreviate_home(&project.path));
    row
}

/// The remotes of `item` in `place`: the name, and its role unless it is synced.
fn cell(item: &Item, place: &Place) -> String {
    let here: Vec<String> = item
        .checkout
        .remotes()
        .iter()
        .filter(|remote| remote.place == *place)
        .map(|remote| match remote.role {
            Role::Sync => remote.name.clone(),
            role => format!("{} ({role})", remote.name),
        })
        .collect();
    if here.is_empty() { NONE.to_string() } else { here.join(", ") }
}

/* ===== scan ================================================================ */

/**
`gitter scan`: the projects found, as text for the configuration file on
stdout, and what was found, on stderr so that it stays out of a file the
text is redirected into.
*/
fn print_scan(config: &Config, roots: &[PathBuf], opts: &ScanOpts) -> Result<()> {
    let scanned = scan(config, roots, opts)?;
    for (i, (name, project)) in scanned.new.iter().enumerate() {
        if i > 0 {
            println!();
        }
        print!("{}", render_project(name, project)?);
    }
    let hidden: usize = scanned.new.iter().filter(|(_, project)| project.hidden).count();
    eprintln!(
        "{} new ({hidden} mostly by others, written hidden), {} already in {}, {} without a remote of the owners asked for",
        scanned.new.len(),
        scanned.known,
        config.file.display(),
        scanned.foreign,
    );
    Ok(())
}

/* ===== add ================================================================= */

/// `gitter add`: one more project at the end of the configuration file.
fn add(config: &Config, dir: Option<&Path>, name: Option<String>, group: Option<String>, hidden: bool) -> Result<()> {
    let dir: &Path = dir.unwrap_or(Path::new("."));
    let top: PathBuf = git::toplevel(dir).with_context(|| format!("{}: not in a git repository", dir.display()))?;
    let name: String = match name {
        Some(name) => name,
        None => top
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| anyhow!("{}: no directory name to call the project by, give a --name", top.display()))?,
    };
    if config.project(&name).is_some() {
        bail!("there is a project {name:?} already: give this one another --name");
    }
    let same = |project: &&Project| project.path.canonicalize().is_ok_and(|path| top.canonicalize().is_ok_and(|top| path == top));
    if let Some(project) = config.projects.iter().find(same) {
        bail!("{} is already the project {:?}", top.display(), project.name);
    }

    let project = NewProject { path: abbreviate_home(&top), group, hidden };
    append_project(&config.file, &name, &project)?;
    println!("added {name:?} ({}) to {}", project.path, config.file.display());
    Ok(())
}
