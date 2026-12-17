// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Changes to the configuration files, each made where what it changes is
written, with the rest of the file left as its owner wrote it: the
comments, the blank lines, the order of what was not moved.

A configuration is merged from several files, and a table may be spread
over them (a project's `url` in a list shared between machines, its
`path` in the file that includes the list). So:

- a key that is written somewhere is changed in the last file that has
  it, which is the one whose word counts; a key that is new goes where
  the table's `path` is, or failing that where the table is;
- a table that is renamed is renamed in every file that has it;
- the order of projects and of groups is the order their tables first
  appear in, so a table is moved among those of its own file only.

Nothing is written before the files, as they would be, have been read
back as a configuration: a change that would leave one that cannot be
read is an error, and the files stay as they were.
*/

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use miniappkit::config::{Layer, read_text_optional};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};
use strum::{Display, IntoStaticStr};
use toml_edit::{DocumentMut, InlineTable, Item, Table, Value};

use crate::{
    config::{Config, NewProject, Project, Urls, gap_after, render_project},
    drift::{self, Drift, Side},
    git::{self, Remote, git},
    giturl::{RemoteUrl, Transport},
    paths::{abbreviate_home, expand_home},
    scan::sources,
};

/// The key of a project's table that names its group.
const GROUP_KEY: &str = "group";
/// The keys of a project's table that hold its remotes' URLs, and their roles by their names.
const URL_KEY: &str = "url";
const HIDDEN_KEY: &str = "hidden";
const ROLES_KEY: &str = "remote";
/// The key every project has, in the file that says where it is on this machine.
const PATH_KEY: &str = "path";
/// After the name of a file while it is written, beside it; renamed over it when it is whole.
const PARTIAL: &str = ".tmp";
/// Above the header of a table that is not the first thing in its file.
const BLANK_LINE: &str = "\n";

/// What a file has a table of for each one it names: `[project.<name>]`, `[group.<name>]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum Kind {
    Project,
    Group,
}

/// Where a table that is moved goes: next to another of its kind, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'n> {
    Before(&'n str),
    After(&'n str),
}

/// A change to the configuration that was asked for, to be [made](Change::make).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    AddGroup(String),
    RenameGroup { old: String, new: String },
    /// Only an empty one.
    RemoveGroup(String),
    /// A group to stand before another or after it; `order` is every group, as they are listed now.
    MoveGroup { name: String, other: String, before: bool, order: Vec<String> },
    /// A project's name, its group, its remotes: the remotes in its repository too, if it is on this machine.
    Project(ProjectEdit),
    /// One more project: a repository that is on this machine, or one to be cloned to it.
    AddProject(Addition),
    /// A project to stand before another or after it.
    MoveProject { name: String, other: String, before: bool },
    /**
    The remotes of a project's repository and the ones the configuration
    has, made the same: what `from` has given to the other. The
    repository is given what it lacks and nothing is taken from it.
    */
    Remotes { project: String, from: Side },
}

/// A remote of a project as its editor leaves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEdit {
    /// What it was called and its URL before; none of one that is new.
    pub was: Option<(String, String)>,
    pub name: String,
    pub url: String,
}

/// The remotes of a project as they were and as they shall be: one that was there and is not is removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEdits {
    /// What they were called.
    pub before: Vec<String>,
    pub now: Vec<RemoteEdit>,
}

/// What is changed of one project; what is none stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectEdit {
    /// The project, by the name it has.
    pub project: String,
    pub rename: Option<String>,
    /// The group it goes to, or out of every group.
    pub group: Option<Option<String>>,
    pub hidden: Option<bool>,
    pub remotes: Option<RemoteEdits>,
}

/// A project to add, as it was asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addition {
    /// A directory on this machine that is in a repository, or the URL of a repository to clone.
    pub from: String,
    /// What to call it; none for the name of the directory, or of the repository the URL names.
    pub name: Option<String>,
    pub group: Option<String>,
    /// Where a repository that is to be cloned goes, as the file shall have it; one that is here is where it is.
    pub path: Option<String>,
    pub hidden: bool,
}

/// One thing done to a remote, in the repository and in what the files say of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteStep {
    Remove(String),
    Rename { old: String, new: String },
    SetUrl { name: String, url: String },
    Add { name: String, url: String },
}

/// One file of a configuration.
#[derive(Debug)]
struct Doc {
    path: PathBuf,
    doc: DocumentMut,
    /// The text it was read as, or was last written as.
    read: String,
}

/// The files of a configuration, to be changed and then [saved](Files::save).
#[derive(Debug)]
pub struct Files {
    /// The file that includes the others: the last of `docs`.
    file: PathBuf,
    docs: Vec<Doc>,
}

/// A table with a header of its own: where it stands in its file, and the keys that lead to it.
type Header = (isize, Vec<String>);

/// The first header of a file, and whether it had no blank line above it: it began the file.
type Top = Option<(Vec<String>, bool)>;

impl Kind {
    fn key(self) -> &'static str {
        self.into()
    }
}

impl Place<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Before(name) | Self::After(name) => name,
        }
    }
}

impl Change {
    /// Make the change in the files `config` was read from, and return the configuration they now are.
    pub fn make(&self, config: &Config) -> Result<Config> {
        let mut files = Files::open(config)?;
        match self {
            Self::AddGroup(name) => files.add_group(name)?,
            Self::RenameGroup { old, new } => files.rename(Kind::Group, old, new)?,
            Self::RemoveGroup(name) => files.remove(Kind::Group, name)?,
            Self::MoveGroup { name, other, before, order } => {
                // a group that has no table has no place of its own to be moved from
                files.ensure_groups(order.iter().map(String::as_str))?;
                let place: Place = if *before { Place::Before(other) } else { Place::After(other) };
                files.shift(Kind::Group, name, place)?;
            }
            Self::Project(edit) => edit.make(config, &mut files)?,
            Self::AddProject(new) => {
                let (name, project) = new.resolve(config)?;
                files.add_project(&name, &project)?;
            }
            Self::MoveProject { name, other, before } => {
                let place: Place = if *before { Place::Before(other) } else { Place::After(other) };
                files.shift(Kind::Project, name, place)?;
            }
            Self::Remotes { project, from } => reconcile(config, &mut files, project, *from)?,
        }
        files.save()
    }

    /// What was done, for saying so.
    pub fn done(&self) -> String {
        match self {
            Self::AddGroup(name) => format!("group {name} added"),
            Self::RenameGroup { old, new } => format!("group {old} is now {new}"),
            Self::RemoveGroup(name) => format!("group {name} removed"),
            Self::MoveGroup { name, other, before: true, .. } => format!("group {name} moved before {other}"),
            Self::MoveGroup { name, other, before: false, .. } => format!("group {name} moved after {other}"),
            Self::AddProject(new) if new.is_url() => format!("{} added: c clones it", new.name.as_deref().unwrap_or(&new.from)),
            Self::AddProject(new) => format!("{} added", new.name.as_deref().unwrap_or(&new.from)),
            Self::MoveProject { name, other, before: true } => format!("{name} moved before {other}"),
            Self::MoveProject { name, other, before: false } => format!("{name} moved after {other}"),
            Self::Remotes { project, from: Side::Repository } => format!("{project}: the configuration has its repository's remotes now"),
            Self::Remotes { project, from: Side::Configuration } => format!("{project}: its repository has the remotes the configuration says"),
            Self::Project(edit) => match &edit.rename {
                Some(new) => format!("{} changed, and is now {new}", edit.project),
                None => format!("{} changed", edit.project),
            },
        }
    }
}

impl Addition {
    /// Whether it is from a URL, to be cloned: what is no URL is a directory here.
    pub fn is_url(&self) -> bool {
        RemoteUrl::parse(&self.from).transport != Transport::Local
    }

    /// The project it adds to `config`, and what it is called.
    pub fn resolve(&self, config: &Config) -> Result<(String, NewProject)> {
        let named: Option<String> = self.name.clone().filter(|name| !name.is_empty());
        if !self.is_url() {
            let dir: PathBuf = expand_home(self.from.trim())?;
            return project_at(config, &dir, named, self.group.clone(), self.hidden);
        }
        let url: &str = self.from.trim();
        let name: String = named.unwrap_or_else(|| RemoteUrl::parse(url).name().to_string());
        if name.is_empty() {
            bail!("{url}: no name to call the project by, give it one");
        }
        if config.project(&name).is_some() {
            bail!("there is a project {name:?} already: give this one another name");
        }
        let Some(path) = self.path.clone().filter(|path| !path.is_empty()) else {
            bail!("{name}: a repository that is cloned needs a path to be cloned into");
        };
        Ok((name, NewProject { path, group: self.group.clone(), hidden: self.hidden, url: Some(Urls::One(url.to_string())) }))
    }
}

/**
The project the repository `dir` is in would be in `config`: called
`name`, or as its top directory is, with the URLs of its remotes for
another machine to clone it from. An error if the configuration has it
already, by its name or by where it is.
*/
pub fn project_at(config: &Config, dir: &Path, name: Option<String>, group: Option<String>, hidden: bool) -> Result<(String, NewProject)> {
    let top: PathBuf = git::toplevel(dir).with_context(|| format!("{}: not in a git repository", dir.display()))?;
    let name: String = match name {
        Some(name) => name,
        None => top
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| anyhow!("{}: no directory name to call the project by, give it a name", top.display()))?,
    };
    if config.project(&name).is_some() {
        bail!("there is a project {name:?} already: give this one another name");
    }
    let same = |project: &&Project| project.path.canonicalize().is_ok_and(|path| top.canonicalize().is_ok_and(|top| path == top));
    if let Some(project) = config.projects.iter().find(same) {
        bail!("{} is already the project {:?}", top.display(), project.name);
    }
    let url: Option<Urls> = sources(&top, &git::remotes(&top)?);
    Ok((name, NewProject { path: abbreviate_home(&top), group, hidden, url }))
}

impl RemoteEdit {
    /// What it was called before, if it was there.
    fn was_called(&self) -> Option<&str> {
        self.was.as_ref().map(|(name, _)| name.as_str())
    }
}

impl RemoteEdits {
    /**
    What is to be done, in the order it is done in: what is removed
    first, so that its name is free for another, then the new names, the
    new URLs, and what is added.
    */
    pub fn steps(&self) -> Result<Vec<RemoteStep>> {
        let was = RemoteEdit::was_called;
        for (i, edit) in self.now.iter().enumerate() {
            if edit.name.is_empty() || edit.url.is_empty() {
                bail!("a remote needs a name and a URL");
            }
            if self.now[..i].iter().any(|other| other.name == edit.name) {
                bail!("two remotes cannot both be called {}", edit.name);
            }
            // a name another remote has until it is renamed itself: git would refuse, half way through
            if was(edit) != Some(edit.name.as_str()) && self.now.iter().any(|other| was(other) == Some(edit.name.as_str())) {
                bail!("{} is the name of another remote that is renamed too: one of them at a time", edit.name);
            }
        }
        let kept = |name: &String| self.now.iter().any(|edit| was(edit) == Some(name.as_str()));
        let mut steps: Vec<RemoteStep> = self.before.iter().filter(|name| !kept(name)).map(|name| RemoteStep::Remove(name.clone())).collect();
        let renamed = self.now.iter().filter_map(|edit| Some((was(edit)?, edit))).filter(|(old, edit)| *old != edit.name);
        steps.extend(renamed.map(|(old, edit)| RemoteStep::Rename { old: old.to_string(), new: edit.name.clone() }));
        let moved = self.now.iter().filter(|edit| edit.was.as_ref().is_some_and(|(_, url)| *url != edit.url));
        steps.extend(moved.map(|edit| RemoteStep::SetUrl { name: edit.name.clone(), url: edit.url.clone() }));
        let added = self.now.iter().filter(|edit| edit.was.is_none());
        steps.extend(added.map(|edit| RemoteStep::Add { name: edit.name.clone(), url: edit.url.clone() }));
        Ok(steps)
    }

    /**
    The URLs the files shall have for the project, which had `had`: the
    remotes that were there in the order they were in, each with the URL
    it was written with unless that was changed, then the rest.
    */
    fn urls(&self, had: &IndexMap<String, String>) -> IndexMap<String, String> {
        let mut urls: IndexMap<String, String> = IndexMap::new();
        for (name, written) in had {
            let Some(edit) = self.now.iter().find(|edit| edit.was.as_ref().is_some_and(|(was, _)| was == name)) else { continue };
            let same: bool = edit.was.as_ref().is_some_and(|(_, url)| *url == edit.url);
            urls.insert(edit.name.clone(), if same { written.clone() } else { edit.url.clone() });
        }
        for edit in &self.now {
            urls.entry(edit.name.clone()).or_insert_with(|| edit.url.clone());
        }
        urls
    }
}

impl ProjectEdit {
    /// Whether nothing is changed.
    pub fn is_empty(&self) -> bool {
        self.rename.is_none() && self.group.is_none() && self.hidden.is_none() && self.remotes.is_none()
    }

    /**
    Make the change in `files`, which are not written here, and to the
    remotes of the project's repository if it is on this machine: that
    last, when the files as they would be have been read back, so that
    a change the configuration cannot take leaves the repository alone.
    */
    fn make(&self, config: &Config, files: &mut Files) -> Result<()> {
        let name: &str = &self.project;
        let project = config.project(name).ok_or_else(|| anyhow!("no project {name:?} in the configuration"))?;
        match &self.group {
            Some(Some(group)) => files.set(Kind::Project, name, GROUP_KEY, group.as_str())?,
            Some(None) => files.unset(Kind::Project, name, GROUP_KEY)?,
            None => {}
        }
        match self.hidden {
            Some(true) => files.set(Kind::Project, name, HIDDEN_KEY, true)?,
            Some(false) => files.unset(Kind::Project, name, HIDDEN_KEY)?,
            None => {}
        }
        let steps: Vec<RemoteStep> = match &self.remotes {
            Some(remotes) => {
                let steps: Vec<RemoteStep> = remotes.steps()?;
                files.set_urls(name, remotes.urls(&project.urls))?;
                for step in &steps {
                    match step {
                        RemoteStep::Remove(old) => files.rename_role(name, old, None)?,
                        RemoteStep::Rename { old, new } => files.rename_role(name, old, Some(new))?,
                        RemoteStep::SetUrl { .. } | RemoteStep::Add { .. } => {}
                    }
                }
                steps
            }
            None => Vec::new(),
        };
        if let Some(new) = &self.rename {
            files.rename(Kind::Project, name, new)?;
        }
        files.config().context("that would leave a configuration that cannot be read, so nothing was changed")?;

        // only a repository has remotes to change: a project not cloned here has what the files say
        if !steps.is_empty() && git::remotes(&project.path).is_ok() {
            apply(&project.path, &steps)?;
        }
        Ok(())
    }
}

/**
Make the remotes of the project called `name` the same in its repository
and in `files`, which are not written here: what `from` has is given to
the other.
*/
fn reconcile(config: &Config, files: &mut Files, name: &str, from: Side) -> Result<()> {
    let project = config.project(name).ok_or_else(|| anyhow!("no project {name:?} in the configuration"))?;
    let found: Vec<Remote> = git::remotes(&project.path).with_context(|| format!("{name}: no repository on this machine to have remotes"))?;
    match from {
        Side::Repository => {
            if found.is_empty() {
                bail!("{name}: its repository has no remote, and the configuration would be left with nowhere to clone it from");
            }
            // in the order they are written in, then the rest: the first is the one cloned from
            let of = |name: &String| found.iter().find(|remote| remote.name == *name).map(|remote| (name.clone(), remote.url.clone()));
            let mut urls: IndexMap<String, String> = project.urls.keys().filter_map(of).collect();
            for remote in &found {
                urls.entry(remote.name.clone()).or_insert_with(|| remote.url.clone());
            }
            files.set_urls(name, urls)
        }
        Side::Configuration => {
            let remotes: Vec<(&str, &str)> = found.iter().map(|remote| (remote.name.as_str(), remote.url.as_str())).collect();
            let steps: Vec<RemoteStep> = drift::of(project, &remotes).iter().filter_map(Drift::step).collect();
            apply(&project.path, &steps)
        }
    }
}

/// Do `steps` to the remotes of the repository at `dir`. A name git would not take stops it before the first.
fn apply(dir: &Path, steps: &[RemoteStep]) -> Result<()> {
    for step in steps {
        if let RemoteStep::Rename { new: name, .. } | RemoteStep::Add { name, .. } = step {
            git(dir, &["check-ref-format", &format!("refs/remotes/{name}/HEAD")]).map_err(|_| anyhow!("{name:?} is no name for a remote"))?;
        }
    }
    for step in steps {
        match step {
            RemoteStep::Remove(name) => git(dir, &["remote", "remove", name])?,
            RemoteStep::Rename { old, new } => git(dir, &["remote", "rename", old, new])?,
            RemoteStep::SetUrl { name, url } => git(dir, &["remote", "set-url", name, url])?,
            RemoteStep::Add { name, url } => git(dir, &["remote", "add", name, url])?,
        };
    }
    Ok(())
}

impl Files {
    /// The files `config` was merged from, as they are now; one that is not there is empty.
    pub fn open(config: &Config) -> Result<Self> {
        let docs: Vec<Doc> = config
            .layers
            .iter()
            .map(|path| {
                let read: String = read_text_optional(path)?.unwrap_or_default();
                let doc: DocumentMut = read.parse().map_err(|e| anyhow!("{}: {e}", path.display()))?;
                Ok(Doc { path: path.clone(), doc, read })
            })
            .collect::<Result<_>>()?;
        if docs.is_empty() {
            bail!("{}: a configuration of no files", config.file.display());
        }
        Ok(Self { file: config.file.clone(), docs })
    }

    /// The configuration the files would be read as, with what was changed.
    pub fn config(&self) -> Result<Config> {
        let layers: Vec<Layer> = self.docs.iter().map(|doc| Layer { path: doc.path.clone(), text: doc.doc.to_string() }).collect();
        Config::from_layers(&layers, self.file.clone())
    }

    /**
    Write the files that were changed, each whole or not at all, and
    return the configuration they now are. Nothing is written if that
    cannot be read.
    */
    pub fn save(&mut self) -> Result<Config> {
        let config: Config = self.config().context("that would leave a configuration that cannot be read, so nothing was written")?;
        for doc in &mut self.docs {
            let text: String = doc.doc.to_string();
            if text != doc.read {
                write(&doc.path, &text)?;
                doc.read = text;
            }
        }
        Ok(config)
    }

    /// Write `urls`, by the names of their remotes, as the URLs of the project called `name`: none, and it has no such key.
    fn set_urls(&mut self, name: &str, urls: IndexMap<String, String>) -> Result<()> {
        match Urls::of(urls) {
            None => self.unset(Kind::Project, name, URL_KEY),
            Some(Urls::One(url)) => self.set(Kind::Project, name, URL_KEY, url),
            Some(Urls::Named(urls)) => self.set(Kind::Project, name, URL_KEY, urls.into_iter().collect::<InlineTable>()),
        }
    }

    /// Whether any file has a table of `kind` called `name`.
    pub fn has(&self, kind: Kind, name: &str) -> bool {
        self.docs.iter().any(|doc| table(&doc.doc, kind, name).is_some())
    }

    fn known(&self, kind: Kind, name: &str) -> Result<()> {
        match self.has(kind, name) {
            true => Ok(()),
            false => bail!("no {kind} {name:?} in the configuration"),
        }
    }

    /// The file `key` of a table is written in, or would be: see the [module](self).
    fn home(&self, kind: Kind, name: &str, key: &str) -> Result<usize> {
        let last = |key: Option<&str>| {
            self.docs.iter().rposition(|doc| match (table(&doc.doc, kind, name), key) {
                (Some(table), Some(key)) => table.get(key).is_some(),
                (found, None) => found.is_some(),
                (None, _) => false,
            })
        };
        last(Some(key)).or_else(|| last(Some(PATH_KEY))).or_else(|| last(None)).ok_or_else(|| anyhow!("no {kind} {name:?} in the configuration"))
    }

    /// Give `key` of the table `value`.
    pub fn set(&mut self, kind: Kind, name: &str, key: &str, value: impl Into<Value>) -> Result<()> {
        let at: usize = self.home(kind, name, key)?;
        if let Some(table) = table_mut(&mut self.docs[at].doc, kind, name)? {
            put(table, key, value.into());
        }
        Ok(())
    }

    /// Take `key` out of the table, wherever it is written.
    pub fn unset(&mut self, kind: Kind, name: &str, key: &str) -> Result<()> {
        self.known(kind, name)?;
        for doc in &mut self.docs {
            if let Some(table) = table_mut(&mut doc.doc, kind, name)? {
                table.remove(key);
            }
        }
        Ok(())
    }

    /// The role the files give the remote `old` of a project is that of `new` from now on; of none, taken out.
    fn rename_role(&mut self, project: &str, old: &str, new: Option<&str>) -> Result<()> {
        for doc in &mut self.docs {
            let Some(table) = table_mut(&mut doc.doc, Kind::Project, project)? else { continue };
            let Some(roles) = table.get_mut(ROLES_KEY).and_then(Item::as_table_like_mut) else { continue };
            let role: Option<Item> = roles.remove(old);
            if let (Some(role), Some(new)) = (role, new) {
                roles.insert(new, role);
            }
            if roles.is_empty() {
                table.remove(ROLES_KEY);
            }
        }
        Ok(())
    }

    /// Call the table `new`, in every file that has it. A group's projects go with it.
    pub fn rename(&mut self, kind: Kind, old: &str, new: &str) -> Result<()> {
        if old == new {
            return Ok(());
        }
        if new.is_empty() {
            bail!("a {kind} needs a name");
        }
        if self.has(kind, new) {
            bail!("there is a {kind} {new:?} already");
        }
        // a group no file has a table of is one all the same: its projects say so
        if kind == Kind::Project {
            self.known(kind, old)?;
        }
        for doc in &mut self.docs {
            table_mut(&mut doc.doc, kind, old)?;
            if let Some(all) = doc.doc.get_mut(kind.key()).and_then(Item::as_table_mut)
                && let Some(item) = all.remove(old)
            {
                all.insert(new, item);
            }
        }
        if kind == Kind::Group {
            self.regroup(old, Some(new));
        }
        Ok(())
    }

    /// Every project that says it is of the group `old` says `new`, or nothing.
    fn regroup(&mut self, old: &str, new: Option<&str>) {
        for doc in &mut self.docs {
            let Some(projects) = doc.doc.get_mut(Kind::Project.key()).and_then(Item::as_table_mut) else { continue };
            for (_, item) in projects.iter_mut() {
                let Some(project) = item.as_table_mut().filter(|project| project.get(GROUP_KEY).and_then(Item::as_str) == Some(old)) else { continue };
                match new {
                    Some(new) => put(project, GROUP_KEY, new.into()),
                    None => _ = project.remove(GROUP_KEY),
                }
            }
        }
    }

    /// Whether a project in some file says it is of `group`.
    fn peopled(&self, group: &str) -> bool {
        let of_it = |item: &Item| item.get(GROUP_KEY).and_then(Item::as_str) == Some(group);
        self.docs
            .iter()
            .filter_map(|doc| doc.doc.get(Kind::Project.key()).and_then(Item::as_table))
            .any(|projects| projects.iter().any(|(_, item)| of_it(item)))
    }

    /// Take the table out of every file that has it. A group must be empty.
    pub fn remove(&mut self, kind: Kind, name: &str) -> Result<()> {
        self.known(kind, name)?;
        if kind == Kind::Group && self.peopled(name) {
            bail!("the group {name:?} has projects: only an empty one is removed");
        }
        for doc in &mut self.docs {
            table_mut(&mut doc.doc, kind, name)?;
            let top: Top = top(&doc.doc);
            let Some(all) = doc.doc.get_mut(kind.key()).and_then(Item::as_table_mut) else { continue };
            all.remove(name);
            if all.is_empty() {
                doc.doc.remove(kind.key());
            }
            settle(&mut doc.doc, top);
        }
        Ok(())
    }

    /// One more project, at the end of the file that includes the others.
    pub fn add_project(&mut self, name: &str, project: &NewProject) -> Result<()> {
        if self.has(Kind::Project, name) {
            bail!("there is a project {name:?} already");
        }
        let table: String = render_project(name, project)?;
        let Some(doc) = self.docs.last_mut() else { return Ok(()) };
        let before: String = doc.doc.to_string();
        let text: String = format!("{before}{}{table}", gap_after(&before));
        doc.doc = text.parse().map_err(|e| anyhow!("project {name:?} cannot be written: {e}"))?;
        Ok(())
    }

    /**
    One more group, with no projects yet: after the groups the file that
    includes the others has, or before its projects if it has none.
    */
    pub fn add_group(&mut self, name: &str) -> Result<()> {
        if name.is_empty() {
            bail!("a group needs a name");
        }
        if self.has(Kind::Group, name) {
            bail!("there is a group {name:?} already");
        }
        let Some(doc) = self.docs.last_mut().map(|doc| &mut doc.doc) else { return Ok(()) };
        let all: Vec<Header> = headers(doc);
        let of = |kind: Kind| all.iter().filter(move |(_, path)| path.first().is_some_and(|key| key == kind.key()));
        // beside which table of the file it goes: none is at its end
        let beside: Option<(bool, Vec<String>)> = match (of(Kind::Group).next_back(), of(Kind::Project).next()) {
            (Some((_, last)), _) => Some((false, last.clone())),
            (None, Some((_, first))) => Some((true, first.clone())),
            (None, None) => None,
        };

        let mut table = Table::new();
        table.set_position(all.last().map(|(at, _)| at + 1));
        if !all.is_empty() || doc.as_table().iter().next().is_some() {
            table.decor_mut().set_prefix(BLANK_LINE);
        }
        let mut groups = Table::new();
        groups.set_implicit(true);
        let Some(groups) = doc.entry(Kind::Group.key()).or_insert(Item::Table(groups)).as_table_mut() else {
            bail!("the groups are written in a way that cannot be added to from here (not as [group.<name>] tables)");
        };
        groups.insert(name, Item::Table(table));
        if let Some((before, path)) = beside {
            reorder(doc, &[Kind::Group.key(), name], &path, before);
        }
        Ok(())
    }

    /// A table for each group of `names` that has none, in that order: so that each can be moved.
    pub fn ensure_groups<'n>(&mut self, names: impl IntoIterator<Item = &'n str>) -> Result<()> {
        names.into_iter().filter(|name| !self.has(Kind::Group, name)).collect::<Vec<&str>>().into_iter().try_for_each(|name| self.add_group(name))
    }

    /**
    Move the table next to another of its kind. Where the two first
    appear must be the same file: the order is the order of first
    appearance, and a table is not carried from one file to another.
    */
    pub fn shift(&mut self, kind: Kind, name: &str, place: Place) -> Result<()> {
        let other: &str = place.name();
        if name == other {
            return Ok(());
        }
        let first = |name: &str| {
            self.docs.iter().position(|doc| table(&doc.doc, kind, name).is_some()).ok_or_else(|| anyhow!("no {kind} {name:?} in the configuration"))
        };
        let (at, there): (usize, usize) = (first(name)?, first(other)?);
        if at != there {
            bail!(
                "{name} is in {} and {other} in {}: the order is each file's own, so move the table by hand",
                self.docs[at].path.display(),
                self.docs[there].path.display()
            );
        }
        let doc: &mut DocumentMut = &mut self.docs[at].doc;
        table_mut(doc, kind, name)?;
        let other: [String; 2] = [kind.key().to_string(), other.to_string()];
        reorder(doc, &[kind.key(), name], &other, matches!(place, Place::Before(_)));
        Ok(())
    }
}

/* ===== tables ============================================================== */

/// The table of `kind` called `name` in `doc`, however it is written.
fn table<'d>(doc: &'d DocumentMut, kind: Kind, name: &str) -> Option<&'d Item> {
    doc.get(kind.key())?.get(name)
}

/// The same to be changed, which only a table under a header of its own can be.
fn table_mut<'d>(doc: &'d mut DocumentMut, kind: Kind, name: &str) -> Result<Option<&'d mut Table>> {
    // by the tables' own lookup: an item's would put an empty one there
    match doc.get_mut(kind.key()).and_then(Item::as_table_like_mut).and_then(|all| all.get_mut(name)) {
        None => Ok(None),
        Some(Item::Table(table)) if !table.is_dotted() => Ok(Some(table)),
        Some(_) => bail!("{kind} {name:?} is written in a way that cannot be changed from here (not as a [{kind}.<name>] table)"),
    }
}

/// `key = value` in `table`, with whatever was written around the value it had: a comment after it.
fn put(table: &mut Table, key: &str, mut value: Value) {
    if let Some(Item::Value(old)) = table.get(key) {
        *value.decor_mut() = old.decor().clone();
    }
    table.insert(key, Item::Value(value));
}

/// Every table of `doc` that has a header of its own, in the order they stand in.
fn headers(doc: &DocumentMut) -> Vec<Header> {
    fn walk(table: &Table, path: &mut Vec<String>, found: &mut Vec<Header>) {
        for (key, item) in table.iter() {
            let Item::Table(child) = item else { continue };
            path.push(key.to_string());
            if let Some(at) = child.position().filter(|_| !child.is_implicit() && !child.is_dotted()) {
                found.push((at, path.clone()));
            }
            walk(child, path, found);
            path.pop();
        }
    }
    let mut found: Vec<Header> = Vec::new();
    walk(doc.as_table(), &mut Vec::new(), &mut found);
    found.sort_by_key(|(at, _)| *at);
    found
}

fn table_at<'d>(doc: &'d mut DocumentMut, path: &[String]) -> Option<&'d mut Table> {
    path.iter().try_fold(doc.as_table_mut(), |table, key| table.get_mut(key)?.as_table_mut())
}

/// What is written above the header of `table`: blank lines and comments.
fn above(table: &Table) -> String {
    table.decor().prefix().and_then(|prefix| prefix.as_str()).unwrap_or_default().to_string()
}

/// The first header of `doc` as it is before a change.
fn top(doc: &DocumentMut) -> Top {
    let (_, path) = headers(doc).into_iter().next()?;
    let flush: bool = path.iter().try_fold(doc.as_table(), |table, key| table.get(key)?.as_table()).is_some_and(|table| !above(table).starts_with('\n'));
    Some((path, flush))
}

/**
After a change of what stands where in `doc`: the table that began the
file and no longer does gets the blank line the others have above them,
and the one that begins it now loses its own.
*/
fn settle(doc: &mut DocumentMut, before: Top) {
    let Some((was, true)) = before else { return };
    let Some((_, now)) = headers(doc).into_iter().next() else { return };
    if now == was {
        return;
    }
    if let Some(table) = table_at(doc, &was) {
        let prefix: String = format!("{BLANK_LINE}{}", above(table));
        table.decor_mut().set_prefix(prefix);
    }
    if let Some(table) = table_at(doc, &now) {
        let prefix: String = above(table).trim_start_matches('\n').to_string();
        table.decor_mut().set_prefix(prefix);
    }
}

/**
Move the table at `moved`, with the tables under it, to stand right
before or right after the table at `other` and the tables under that.
*/
fn reorder(doc: &mut DocumentMut, moved: &[&str], other: &[String], before: bool) {
    let top: Top = top(doc);
    let under = |path: &[String], of: &[String]| path.len() >= of.len() && path[..of.len()] == *of;
    let moved: Vec<String> = moved.iter().map(|key| key.to_string()).collect();
    let (taken, mut rest): (Vec<Header>, Vec<Header>) = headers(doc).into_iter().partition(|(_, path)| under(path, &moved));
    let at: usize = match before {
        true => rest.iter().position(|(_, path)| under(path, other)),
        false => rest.iter().rposition(|(_, path)| under(path, other)).map(|last| last + 1),
    }
    .unwrap_or(rest.len());
    rest.splice(at..at, taken);
    for (i, (_, path)) in rest.iter().enumerate() {
        if let Some(table) = table_at(doc, path) {
            table.set_position(isize::try_from(i).ok());
        }
    }
    settle(doc, top);
}

/// Write `text` as the file at `path`: beside it first, then over it, so it is whole or as it was.
fn write(path: &Path, text: &str) -> Result<()> {
    // a link stays a link: what it names is what is written
    let real: PathBuf = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(dir) = real.parent() {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let mut name: OsString = real.file_name().map(OsString::from).ok_or_else(|| anyhow!("{}: not a file", real.display()))?;
    name.push(PARTIAL);
    let partial: PathBuf = real.with_file_name(name);
    fs::write(&partial, text).with_context(|| format!("cannot write {}", partial.display()))?;
    if let Ok(meta) = fs::metadata(&real) {
        _ = fs::set_permissions(&partial, meta.permissions());
    }
    fs::rename(&partial, &real).with_context(|| format!("cannot write {}", real.display()))
}

/* ===== tests =============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Role, inventory::survey, testrepo::Rig};
    use std::os::unix::fs::symlink;
    use tempfile::{TempDir, tempdir};

    const SHARED: &str = "\
# what every machine has
[project.foo]
path = \"/srv/src/foo\"
group = \"tools\" # for now
url = \"git@example.com:alice/foo.git\"

# the second
[project.bar]
path = \"/srv/src/bar\"

[project.bar.url]
origin = \"git@example.com:alice/bar.git\"
";

    const MAIN: &str = "\
include = [\"shared.toml\"]

[settings]
stale_after = \"2h\"

# here it is elsewhere
[project.foo]
path = \"/home/alice/foo\"

[project.baz]
path = \"/srv/src/baz\"
group = \"libs\"

[project.qux]
path = \"/srv/src/qux\"
group = \"tools\"
";

    /// A configuration of two files, and the directory they are in.
    fn files() -> (TempDir, Config) {
        let tmp = tempdir().unwrap();
        fs::write(tmp.path().join("shared.toml"), SHARED).unwrap();
        fs::write(tmp.path().join("config.toml"), MAIN).unwrap();
        let config = Config::load(Some(&tmp.path().join("config.toml"))).unwrap();
        (tmp, config)
    }

    fn text(tmp: &TempDir, name: &str) -> String {
        fs::read_to_string(tmp.path().join(name)).unwrap()
    }

    fn names(config: &Config) -> Vec<&str> {
        config.projects.iter().map(|project| project.name.as_str()).collect()
    }

    #[test]
    fn a_key_is_changed_where_it_is_written_and_a_new_one_goes_where_the_path_is() {
        let (tmp, config) = files();
        let mut files = Files::open(&config).unwrap();
        files.set(Kind::Project, "foo", "group", "libs").unwrap();
        files.set(Kind::Project, "foo", "hidden", true).unwrap();
        files.set(Kind::Project, "bar", "group", "tools").unwrap();
        let config = files.save().unwrap();

        let foo = config.project("foo").unwrap();
        assert_eq!((foo.group.as_deref(), foo.hidden), (Some("libs"), true));
        assert_eq!(config.project("bar").unwrap().group.as_deref(), Some("tools"));
        // the group was the shared file's word, with the comment after it; the path is this file's
        assert_eq!(text(&tmp, "shared.toml"), SHARED.replace("\"tools\" # for now", "\"libs\" # for now").replace("src/bar\"\n", "src/bar\"\ngroup = \"tools\"\n"));
        assert_eq!(text(&tmp, "config.toml"), MAIN.replace("alice/foo\"\n", "alice/foo\"\nhidden = true\n"));

        let mut files = Files::open(&config).unwrap();
        files.unset(Kind::Project, "foo", "hidden").unwrap();
        files.unset(Kind::Project, "foo", "group").unwrap();
        let config = files.save().unwrap();
        assert_eq!(text(&tmp, "config.toml"), MAIN);
        assert_eq!(config.project("foo").unwrap().group, None);
        assert!(Files::open(&config).unwrap().set(Kind::Project, "nobody", "hidden", true).is_err());
    }

    #[test]
    fn a_project_is_renamed_in_every_file_and_stays_where_it_was() {
        let (tmp, config) = files();
        let mut files = Files::open(&config).unwrap();
        assert!(files.rename(Kind::Project, "foo", "bar").is_err(), "there is a bar");
        files.rename(Kind::Project, "foo", "foo.two").unwrap();
        let config = files.save().unwrap();
        assert_eq!(names(&config), ["foo.two", "bar", "baz", "qux"]);
        assert_eq!(config.project("foo.two").unwrap().path, Path::new("/home/alice/foo"));
        assert_eq!(text(&tmp, "shared.toml"), SHARED.replace("[project.foo]", "[project.\"foo.two\"]"));
        assert_eq!(text(&tmp, "config.toml"), MAIN.replace("[project.foo]", "[project.\"foo.two\"]"));
    }

    #[test]
    fn a_project_moves_among_those_of_its_file_with_its_comments_and_what_is_under_it() {
        let (tmp, config) = files();
        let mut files = Files::open(&config).unwrap();
        files.shift(Kind::Project, "bar", Place::Before("foo")).unwrap();
        let moved = files.save().unwrap();
        assert_eq!(names(&moved), ["bar", "foo", "baz", "qux"]);
        assert_eq!(
            text(&tmp, "shared.toml"),
            "\
# the second
[project.bar]
path = \"/srv/src/bar\"

[project.bar.url]
origin = \"git@example.com:alice/bar.git\"

# what every machine has
[project.foo]
path = \"/srv/src/foo\"
group = \"tools\" # for now
url = \"git@example.com:alice/foo.git\"
"
        );

        // and back
        let mut files = Files::open(&moved).unwrap();
        files.shift(Kind::Project, "bar", Place::After("foo")).unwrap();
        files.shift(Kind::Project, "qux", Place::Before("baz")).unwrap();
        let back = files.save().unwrap();
        assert_eq!(names(&back), ["foo", "bar", "qux", "baz"]);
        assert_eq!(text(&tmp, "shared.toml"), SHARED);
        assert!(text(&tmp, "config.toml").starts_with("include = [\"shared.toml\"]\n\n[settings]\nstale_after = \"2h\"\n\n# here it is elsewhere\n[project.foo]"));

        // foo and bar first appear in the shared file, baz in the other
        let error = Files::open(&back).unwrap().shift(Kind::Project, "baz", Place::Before("bar")).unwrap_err();
        assert!(format!("{error:#}").contains("move the table by hand"), "{error:#}");
    }

    #[test]
    fn groups_are_added_renamed_ordered_and_removed_when_empty() {
        let (tmp, config) = files();
        let mut files = Files::open(&config).unwrap();
        files.ensure_groups(["tools", "libs"]).unwrap();
        files.add_group("new").unwrap();
        let config = files.save().unwrap();
        assert_eq!(config.groups, ["tools", "libs", "new"]);
        assert!(text(&tmp, "config.toml").contains("stale_after = \"2h\"\n\n[group.tools]\n\n[group.libs]\n\n[group.new]\n\n# here it is elsewhere\n[project.foo]"), "{}", text(&tmp, "config.toml"));

        let mut files = Files::open(&config).unwrap();
        files.shift(Kind::Group, "new", Place::Before("tools")).unwrap();
        files.rename(Kind::Group, "tools", "kit").unwrap();
        assert!(files.remove(Kind::Group, "kit").is_err(), "it has projects");
        files.remove(Kind::Group, "new").unwrap();
        let config = files.save().unwrap();
        assert_eq!(config.groups, ["kit", "libs"]);
        // its projects went with it, in whichever file says so
        let of = |name: &str| config.project(name).unwrap().group.as_deref();
        assert_eq!((of("foo"), of("qux"), of("baz")), (Some("kit"), Some("kit"), Some("libs")));
        assert!(text(&tmp, "shared.toml").contains("group = \"kit\" # for now"));
    }

    #[test]
    fn a_group_with_no_table_gets_one_when_it_is_moved_and_the_others_with_it() {
        let (tmp, config) = files();
        assert!(config.groups.is_empty());
        let order: Vec<String> = vec!["tools".to_string(), "libs".to_string()];
        let change = Change::MoveGroup { name: "libs".to_string(), other: "tools".to_string(), before: true, order };
        let config = change.make(&config).unwrap();
        assert_eq!(config.groups, ["libs", "tools"]);
        assert!(text(&tmp, "config.toml").contains("\n[group.libs]\n\n[group.tools]\n\n# here it is elsewhere\n"), "{}", text(&tmp, "config.toml"));
        assert_eq!(change.done(), "group libs moved before tools");

        let config = Change::RenameGroup { old: "libs".to_string(), new: "kit".to_string() }.make(&config).unwrap();
        assert_eq!((config.groups.as_slice(), config.project("baz").unwrap().group.as_deref()), (&["kit".to_string(), "tools".to_string()][..], Some("kit")));
        assert!(Change::RemoveGroup("kit".to_string()).make(&config).is_err());
        let config = Change::AddGroup("spare".to_string()).make(&config).unwrap();
        assert_eq!(Change::RemoveGroup("spare".to_string()).make(&config).unwrap().groups, ["kit", "tools"]);
    }

    #[test]
    fn a_projects_remotes_are_changed_in_its_repository_and_in_the_files() {
        let rig = Rig::new();
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("config.toml");
        let (origin, backup): (String, String) = (rig.origin.path().display().to_string(), rig.backup.path().display().to_string());
        let written: String = format!(
            "[project.foo]\npath = \"{}\"\ngroup = \"tools\"\nremote.backup = \"ignore\"\nurl = {{ origin = \"{origin}\", backup = \"{backup}\" }}\n",
            rig.here.path().display()
        );
        fs::write(&file, &written).unwrap();
        let config = Config::load(Some(&file)).unwrap();

        let kept = |name: &str, url: &String, now: &str| RemoteEdit { was: Some((name.to_string(), url.clone())), name: now.to_string(), url: url.clone() };
        let remotes = RemoteEdits {
            before: vec!["origin".to_string(), "backup".to_string()],
            now: vec![kept("origin", &origin, "origin"), kept("backup", &backup, "mirror"), RemoteEdit { was: None, name: "work".to_string(), url: "git@git.example.org:team/foo.git".to_string() }],
        };
        let edit = ProjectEdit { project: "foo".to_string(), rename: Some("foo2".to_string()), group: Some(None), hidden: Some(true), remotes: Some(remotes) };
        let config = Change::Project(edit).make(&config).unwrap();

        let listed: Vec<String> = git::remotes(rig.here.path()).unwrap().into_iter().map(|remote| remote.name).collect();
        assert_eq!(listed, ["mirror", "origin", "work"]);
        let foo = config.project("foo2").unwrap();
        assert_eq!((&foo.group, foo.hidden), (&None, true));
        assert_eq!(foo.urls.keys().collect::<Vec<_>>(), ["origin", "mirror", "work"], "in the order they were written, the new one last");
        assert_eq!(foo.remote.get("mirror"), Some(&Role::Ignore), "the role went with the name");
        assert!(fs::read_to_string(&file).unwrap().starts_with("[project.foo2]\npath = "));

        // the last but one taken away, and another URL for the first: one URL left is the origin's
        let edit = ProjectEdit {
            project: "foo2".to_string(),
            remotes: Some(RemoteEdits {
                before: vec!["origin".to_string(), "mirror".to_string(), "work".to_string()],
                now: vec![RemoteEdit { was: Some(("origin".to_string(), origin.clone())), name: "origin".to_string(), url: backup.clone() }],
            }),
            ..ProjectEdit::default()
        };
        let config = Change::Project(edit).make(&config).unwrap();
        assert_eq!(git::remotes(rig.here.path()).unwrap(), [git::Remote { name: "origin".to_string(), url: backup.clone() }]);
        let foo = config.project("foo2").unwrap();
        assert_eq!((foo.urls.len(), foo.urls.get("origin")), (1, Some(&backup)));
        assert!(foo.remote.is_empty());
        assert!(fs::read_to_string(&file).unwrap().contains(&format!("\nurl = \"{backup}\"\n")));

        // a name git would not take is refused before anything is done, in the files too
        let bad = RemoteEdits { before: vec!["origin".to_string()], now: vec![RemoteEdit { was: Some(("origin".to_string(), backup.clone())), name: "a b".to_string(), url: backup.clone() }] };
        let before: String = fs::read_to_string(&file).unwrap();
        assert!(Change::Project(ProjectEdit { project: "foo2".to_string(), remotes: Some(bad), ..ProjectEdit::default() }).make(&config).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        assert_eq!(git::remotes(rig.here.path()).unwrap().len(), 1);
    }

    #[test]
    fn remotes_that_differ_are_made_the_same_from_either_side() {
        let rig = Rig::new();
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("config.toml");
        let (origin, backup): (String, String) = (rig.origin.path().display().to_string(), rig.backup.path().display().to_string());
        let elsewhere = "git@git.example.org:team/foo.git";
        // the origin written as somewhere else, a remote the repository lacks, and none of its backup
        let written: String =
            format!("# mine\n[project.foo]\npath = \"{}\"\nurl = {{ origin = \"{elsewhere}\", work = \"{elsewhere}\" }}\n", rig.here.path().display());
        fs::write(&file, &written).unwrap();
        let config = Config::load(Some(&file)).unwrap();
        let warned = |config: &Config| survey(config, &config.projects[0]).warnings.iter().any(|warning| warning.contains("are not the ones the configuration has"));
        assert!(warned(&config));

        // the repository given what the configuration has: one added, one pointed elsewhere, none removed
        let change = Change::Remotes { project: "foo".to_string(), from: Side::Configuration };
        let config = change.make(&config).unwrap();
        let here = |name: &str| git::remotes(rig.here.path()).unwrap().into_iter().find(|remote| remote.name == name).map(|remote| remote.url);
        assert_eq!((here("origin").as_deref(), here("work").as_deref(), here("backup")), (Some(elsewhere), Some(elsewhere), Some(backup.clone())));
        assert_eq!(fs::read_to_string(&file).unwrap(), written, "the files are as they were");
        assert!(warned(&config), "the backup is still only the repository's");

        // the configuration given what the repository has, in the order it had them and the rest after
        rig.here.git(&["remote", "set-url", "origin", &origin]);
        let config = Change::Remotes { project: "foo".to_string(), from: Side::Repository }.make(&config).unwrap();
        let urls: Vec<(&str, &str)> = config.projects[0].urls.iter().map(|(name, url)| (name.as_str(), url.as_str())).collect();
        assert_eq!(urls, [("origin", origin.as_str()), ("work", elsewhere), ("backup", backup.as_str())]);
        assert!(!warned(&config));
        assert!(fs::read_to_string(&file).unwrap().starts_with("# mine\n[project.foo]\npath = "));

        // a repository with no remote leaves the configuration what it has to clone by
        for name in ["origin", "work", "backup"] {
            rig.here.git(&["remote", "remove", name]);
        }
        let before: String = fs::read_to_string(&file).unwrap();
        assert!(Change::Remotes { project: "foo".to_string(), from: Side::Repository }.make(&config).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
    }

    #[test]
    fn a_project_is_added_from_a_directory_here_or_from_a_url_to_clone() {
        let rig = Rig::new();
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("config.toml");
        let config = Config::from_layers(&[], file.clone()).unwrap();

        let here = Addition { from: rig.here.path().display().to_string(), group: Some("tools".to_string()), ..Addition::default() };
        assert!(!here.is_url());
        let config = Change::AddProject(here.clone()).make(&config).unwrap();
        let foo = config.project("foo").unwrap();
        assert_eq!((foo.path.as_path(), foo.group.as_deref()), (rig.here.path(), Some("tools")));
        assert_eq!(foo.urls.keys().collect::<Vec<_>>(), ["origin", "backup"], "what its remotes are, for the next machine");
        let again = Change::AddProject(Addition { name: Some("other".to_string()), ..here }).make(&config).unwrap_err();
        assert!(format!("{again:#}").contains("is already the project"), "{again:#}");

        let url = Addition { from: "git@example.com:alice/bar.git".to_string(), path: Some("/srv/src/bar".to_string()), hidden: true, ..Addition::default() };
        assert!(url.is_url());
        let nowhere = Change::AddProject(Addition { path: None, ..url.clone() }).make(&config).unwrap_err();
        assert!(format!("{nowhere:#}").contains("needs a path"), "{nowhere:#}");
        let config = Change::AddProject(url).make(&config).unwrap();
        let bar = config.project("bar").unwrap();
        assert_eq!((bar.path.as_path(), bar.hidden, bar.urls.get("origin").map(String::as_str)), (Path::new("/srv/src/bar"), true, Some("git@example.com:alice/bar.git")));
        assert!(Change::AddProject(Addition { from: tmp.path().display().to_string(), ..Addition::default() }).make(&config).is_err(), "no repository there");
    }

    #[test]
    fn a_project_is_added_at_the_end_and_one_taken_out_of_every_file() {
        let (tmp, config) = files();
        let mut files = Files::open(&config).unwrap();
        let new = NewProject { path: "/srv/src/new".into(), group: Some("libs".into()), hidden: false, url: None };
        assert!(files.add_project("foo", &new).is_err());
        files.add_project("new", &new).unwrap();
        files.remove(Kind::Project, "foo").unwrap();
        let config = files.save().unwrap();
        assert_eq!(names(&config), ["bar", "baz", "qux", "new"]);
        assert!(text(&tmp, "config.toml").ends_with("group = \"tools\"\n\n[project.new]\npath = \"/srv/src/new\"\ngroup = \"libs\"\n"));
        assert!(text(&tmp, "shared.toml").starts_with("# the second\n[project.bar]"), "{}", text(&tmp, "shared.toml"));
        assert!(!text(&tmp, "config.toml").contains("elsewhere"));
    }

    #[test]
    fn what_cannot_be_read_back_is_not_written_and_a_link_stays_a_link() {
        let (tmp, config) = files();
        let mut files = Files::open(&config).unwrap();
        files.unset(Kind::Project, "baz", "path").unwrap();
        let error = files.save().unwrap_err();
        assert!(format!("{error:#}").contains("nothing was written"), "{error:#}");
        assert_eq!(text(&tmp, "config.toml"), MAIN);

        // a file that is a link to one kept elsewhere
        let kept = tmp.path().join("kept.toml");
        fs::rename(tmp.path().join("shared.toml"), &kept).unwrap();
        symlink(&kept, tmp.path().join("shared.toml")).unwrap();
        let mut files = Files::open(&config).unwrap();
        files.set(Kind::Project, "bar", "hidden", true).unwrap();
        files.save().unwrap();
        assert!(fs::symlink_metadata(tmp.path().join("shared.toml")).unwrap().file_type().is_symlink());
        assert!(fs::read_to_string(&kept).unwrap().contains("hidden = true"));
        assert!(!tmp.path().join("kept.toml.tmp").exists());
    }

    #[test]
    fn a_configuration_with_no_file_yet_gets_one() {
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("deep").join("config.toml");
        let config = Config::from_layers(&[], file.clone()).unwrap();
        let mut files = Files::open(&config).unwrap();
        files.add_group("tools").unwrap();
        files.add_project("foo", &NewProject { path: "/srv/src/foo".into(), group: Some("tools".into()), hidden: false, url: None }).unwrap();
        let config = files.save().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "[group.tools]\n\n[project.foo]\npath = \"/srv/src/foo\"\ngroup = \"tools\"\n");
        assert_eq!((names(&config), config.groups.as_slice()), (vec!["foo"], &["tools".to_string()][..]));
    }
}
