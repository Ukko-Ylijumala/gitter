// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The configuration: the projects, the hosts that make the columns, and the
settings.

One TOML file, which may `include` others. The included files are merged
first, in their order, and the file itself over them, table by table: a
list of projects shared between machines is included, and the file that
includes it says what differs here (another `path`, a `skip`). A key
nobody knows is an error, so a misspelt one never passes for a default.

The file is a person's own: it is read, and written to only when they ask
for something in it to be changed, by [crate::edit], which leaves the
rest of it, its comments and its layout as they wrote them.
*/

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use miniappkit::config::{Format, Layer, Toml, read_text, read_text_optional};
use serde::{Deserialize, Deserializer, Serialize, de::Error as DeError};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use strum::Display;
use timesince::DurationFormat;

use crate::paths::{default_config_file, expand_home};

/// What the remote of a project that is given one URL is called: what git calls it.
pub const ORIGIN: &str = "origin";

/* ===== what a file says ==================================================== */

/// What to do with a remote of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Role {
    /// Fetched, merged from and pushed to.
    Sync,
    /// Pushed to, never merged from, and left out of a sync of everything.
    Mirror,
    /// Left alone.
    Ignore,
}

/// What syncing a branch that has diverged from its remote offers first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum OnDiverged {
    /// A choice, the rebase first.
    #[default]
    Ask,
    Rebase,
    Merge,
}

/**
Where a project is cloned from, as a file has it: one URL, which is its
`origin`'s, or a URL for each remote by its name, the first the one
cloned from.
*/
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Urls {
    One(String),
    Named(IndexMap<String, String>),
}

/// The `[settings]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// How old a fetch may be before what it showed is shown as stale.
    #[serde(deserialize_with = "duration")]
    pub stale_after: Duration,
    /// How many git processes talk to one host at a time.
    pub jobs_per_host: usize,
    pub on_diverged: OnDiverged,
    /// How long a key unlocked here stays in the agent; zero for until it is removed.
    #[serde(deserialize_with = "duration")]
    pub key_lifetime: Duration,
    /// How long a host gets to answer at all before it is taken for unreachable.
    #[serde(deserialize_with = "duration")]
    pub connect_timeout: Duration,
    /// How long one fetch may take.
    #[serde(deserialize_with = "duration")]
    pub fetch_timeout: Duration,
    /// How long one push may take, the hooks it runs included.
    #[serde(deserialize_with = "duration")]
    pub push_timeout: Duration,
    /// How long one clone may take.
    #[serde(deserialize_with = "duration")]
    pub clone_timeout: Duration,
}

/// A `[host.<label>]` table: a column, and the hosts whose remotes are in it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The host names, as they are in the remotes' URLs.
    #[serde(rename = "match")]
    pub matches: Vec<String>,
    /// A word shown with the host when it cannot be reached: `VPN`.
    #[serde(default)]
    pub note: Option<String>,
}

/// A `[group.<name>]` table: a heading projects are listed under, there whether any is or not.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {}

/// A `[project.<name>]` table as written, before it is checked.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawProject {
    path: Option<String>,
    group: Option<String>,
    url: Option<Urls>,
    remote: IndexMap<String, Role>,
    branches: Option<Vec<String>>,
    hold: bool,
    hidden: bool,
    skip: bool,
}

/// The layers of a configuration, merged.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
    include: Vec<String>,
    settings: Settings,
    host: IndexMap<String, Host>,
    group: IndexMap<String, Group>,
    project: IndexMap<String, RawProject>,
}

/// The one key of a file read before the rest: which files it is laid over.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Includes {
    include: Vec<String>,
}

/* ===== what the app works with ============================================= */

/// A project to keep in sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// The table's key: what the project is called here, whatever its directory is.
    pub name: String,
    /// Where its work tree is on this machine.
    pub path: PathBuf,
    /// The heading it is listed under.
    pub group: Option<String>,
    /// Its remotes' URLs by their names, for when `path` is not there: the first is cloned from.
    pub urls: IndexMap<String, String>,
    /// The roles the file gives its remotes, by remote name; the rest have the default.
    pub remote: IndexMap<String, Role>,
    /// The branches kept in sync; [None] for every branch that follows a remote.
    pub branches: Option<Vec<String>>,
    /// Left out when everything is pushed: a track of work not yet done.
    pub hold: bool,
    /// Kept in sync, but off the list until asked for.
    pub hidden: bool,
    /// Not on this machine and not wanted here.
    pub skip: bool,
}

/// A configuration, read and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The file it came from, or would come from: where a project is added.
    pub file: PathBuf,
    /// The files it was merged from, the included ones first and `file` last.
    pub layers: Vec<PathBuf>,
    pub settings: Settings,
    /// The columns, in the order they were written.
    pub hosts: IndexMap<String, Host>,
    /// The groups that have a table, in the order they were written: the order they are listed in.
    pub groups: Vec<String>,
    pub projects: Vec<Project>,
    /// The label of each host name in `hosts`, in lower case.
    labels: HashMap<String, String>,
}

/// A project to write into a configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewProject {
    /// The path as the file shall have it: `~/src/foo`.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub hidden: bool,
    /// Where another machine clones it from. The last key: a table of them comes after the rest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<Urls>,
}

/// The document one [NewProject] is written as: `[project.<name>]`.
#[derive(Serialize)]
struct NewProjectDoc<'a> {
    project: IndexMap<&'a str, &'a NewProject>,
}

/// The document that gives one project its URLs and nothing else.
#[derive(Serialize)]
struct UrlsDoc<'a> {
    project: IndexMap<&'a str, UrlsOnly<'a>>,
}

#[derive(Serialize)]
struct UrlsOnly<'a> {
    url: &'a Urls,
}

/* ===== reading ============================================================= */

impl Urls {
    /// `remotes` by their names as a file would have them; none of none.
    pub fn of(remotes: IndexMap<String, String>) -> Option<Self> {
        match remotes.len() {
            0 => None,
            1 if remotes.contains_key(ORIGIN) => remotes.into_values().next().map(Self::One),
            _ => Some(Self::Named(remotes)),
        }
    }

    /// The URLs by the names of their remotes.
    pub fn named(self) -> IndexMap<String, String> {
        match self {
            Self::One(url) => IndexMap::from([(ORIGIN.to_string(), url)]),
            Self::Named(remotes) => remotes,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            stale_after: Duration::from_secs(6 * 3600),
            jobs_per_host: 4,
            on_diverged: OnDiverged::default(),
            key_lifetime: Duration::from_secs(3600),
            connect_timeout: Duration::from_secs(5),
            fetch_timeout: Duration::from_secs(120),
            push_timeout: Duration::from_secs(300),
            clone_timeout: Duration::from_secs(900),
        }
    }
}

impl Config {
    /**
    The configuration in `named`, which must be there, or in the
    [usual place](default_config_file), where no file is a configuration
    with no projects.
    */
    pub fn load(named: Option<&Path>) -> Result<Self> {
        let file: PathBuf = match named {
            Some(path) => path.to_path_buf(),
            None => default_config_file()?,
        };
        let text: Option<String> = match named {
            Some(_) => Some(read_text(&file)?),
            None => read_text_optional(&file)?,
        };
        let Some(text) = text else {
            return Self::from_layers(&[], file);
        };

        let includes: Includes = Toml::parse(&text).map_err(|e| anyhow!("{}: {e}", file.display()))?;
        let mut layers: Vec<Layer> = Vec::with_capacity(includes.include.len() + 1);
        for include in &includes.include {
            let path: PathBuf = include_path(include, &file)?;
            let text: String = read_text(&path).with_context(|| format!("included by {}", file.display()))?;
            layers.push(Layer { path, text });
        }
        layers.push(Layer { path: file.clone(), text });
        Self::from_layers(&layers, file)
    }

    /// The configuration `layers` merge into, later ones over earlier ones.
    pub fn from_layers(layers: &[Layer], file: PathBuf) -> Result<Self> {
        let raw: RawConfig = Toml::merged(layers)?;
        if raw.settings.jobs_per_host == 0 {
            bail!("settings.jobs_per_host: must be at least 1");
        }

        let mut labels: HashMap<String, String> = HashMap::new();
        for (label, host) in &raw.host {
            if host.matches.is_empty() {
                bail!("host.{label}: match names no host");
            }
            for name in &host.matches {
                if let Some(other) = labels.insert(name.to_ascii_lowercase(), label.clone())
                    && other != *label
                {
                    bail!("host.{label}: {name} is already matched by host.{other}");
                }
            }
        }

        let projects: Vec<Project> =
            raw.project.into_iter().map(|(name, raw)| Project::checked(name, raw)).collect::<Result<_>>()?;
        let paths: Vec<PathBuf> = match layers.is_empty() {
            true => vec![file.clone()],
            false => layers.iter().map(|layer| layer.path.clone()).collect(),
        };
        let groups: Vec<String> = raw.group.into_keys().collect();
        Ok(Self { file, layers: paths, settings: raw.settings, hosts: raw.host, groups, projects, labels })
    }

    /// The label of the column the remotes on `host` are in, if it has one.
    pub fn label_of(&self, host: &str) -> Option<&str> {
        self.labels.get(&host.to_ascii_lowercase()).map(String::as_str)
    }

    /// The project called `name`.
    pub fn project(&self, name: &str) -> Option<&Project> {
        self.projects.iter().find(|project| project.name == name)
    }
}

impl Project {
    fn checked(name: String, raw: RawProject) -> Result<Self> {
        let Some(path) = raw.path else {
            bail!("project.{name}: no path");
        };
        let path: PathBuf = expand_home(&path).with_context(|| format!("project.{name}: path"))?;
        if !path.is_absolute() {
            bail!("project.{name}: path {} is not absolute (write it from / or from ~)", path.display());
        }
        Ok(Self {
            name,
            path,
            group: raw.group,
            urls: raw.url.map(Urls::named).unwrap_or_default(),
            remote: raw.remote,
            branches: raw.branches,
            hold: raw.hold,
            hidden: raw.hidden,
            skip: raw.skip,
        })
    }
}

/// The file an `include` names: from `~`, from `/`, or beside the file that includes it.
fn include_path(include: &str, file: &Path) -> Result<PathBuf> {
    let path: PathBuf = expand_home(include).with_context(|| format!("{}: include", file.display()))?;
    Ok(match (path.is_absolute(), file.parent()) {
        (false, Some(dir)) => dir.join(path),
        _ => path,
    })
}

/// A duration written as a text: `6h`, `90s`, `1h30m`.
fn duration<'de, D: Deserializer<'de>>(de: D) -> Result<Duration, D::Error> {
    let text: String = String::deserialize(de)?;
    DurationFormat::COMPACT.parse(&text).map_err(|e| D::Error::custom(format!("{text:?} is not a duration: {e}")))
}

/* ===== writing ============================================================= */

fn is_false(flag: &bool) -> bool {
    !flag
}

/// The `[project.<name>]` table of `project`, as text for a configuration file.
pub fn render_project(name: &str, project: &NewProject) -> Result<String> {
    let doc = NewProjectDoc { project: IndexMap::from([(name, project)]) };
    toml::to_string(&doc).with_context(|| format!("project {name:?} cannot be written as TOML"))
}

/// The `[project.<name>]` table that gives the project called `name` its `urls`, as text for a file.
pub fn render_urls(name: &str, urls: &Urls) -> Result<String> {
    let doc = UrlsDoc { project: IndexMap::from([(name, UrlsOnly { url: urls })]) };
    toml::to_string(&doc).with_context(|| format!("the URLs of project {name:?} cannot be written as TOML"))
}

/// What goes between `before` and a table added after it: a blank line, after
/// what is there, which may lack its closing newline.
pub(crate) fn gap_after(before: &str) -> &'static str {
    match before {
        "" => "",
        text if text.ends_with("\n\n") => "",
        text if text.ends_with('\n') => "\n",
        _ => "\n\n",
    }
}

/**
Add `project` to the end of the configuration file at `file`, which is
made, with the directories above it, if it is not there. What the file
has is left as it is.
*/
pub fn append_project(file: &Path, name: &str, project: &NewProject) -> Result<()> {
    let table: String = render_project(name, project)?;
    let before: String = read_text_optional(file)?.unwrap_or_default();
    let gap: &str = gap_after(&before);
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let mut out = OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .with_context(|| format!("cannot open {} for writing", file.display()))?;
    write!(out, "{gap}{table}").with_context(|| format!("cannot write {}", file.display()))
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const SHARED: &str = r#"
[settings]
stale_after = "2h"

[host.forge]
match = ["example.com", "ssh.example.com"]

[host.work]
match = ["git.example.org"]
note = "VPN"

[project.foo]
path = "/srv/src/foo"
group = "tools"
branches = ["main", "next"]

[project.bar]
path = "/srv/src/bar"
remote.backup = "ignore"
"#;

    fn layer(name: &str, text: &str) -> Layer {
        Layer { path: PathBuf::from(name), text: text.to_string() }
    }

    fn config(layers: &[Layer]) -> Result<Config> {
        Config::from_layers(layers, PathBuf::from("config.toml"))
    }

    fn error(text: &str) -> String {
        format!("{:#}", config(&[layer("config.toml", text)]).unwrap_err())
    }

    #[test]
    fn no_layers_is_the_defaults() {
        let config = config(&[]).unwrap();
        assert_eq!(config.settings, Settings::default());
        assert_eq!(config.settings.key_lifetime, Duration::from_secs(3600));
        assert!(config.hosts.is_empty() && config.projects.is_empty());
    }

    #[test]
    fn a_file_as_written() {
        let config = config(&[layer("shared.toml", SHARED)]).unwrap();
        assert_eq!(config.settings.stale_after, Duration::from_secs(7200));
        assert_eq!(config.settings.jobs_per_host, 4);
        assert_eq!(config.hosts.keys().collect::<Vec<_>>(), ["forge", "work"]);
        assert_eq!(config.hosts["work"].note.as_deref(), Some("VPN"));
        assert_eq!(config.label_of("SSH.example.com"), Some("forge"));
        assert_eq!(config.label_of("example.net"), None);

        assert_eq!(config.projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["foo", "bar"]);
        let foo = config.project("foo").unwrap();
        assert_eq!(foo.path, Path::new("/srv/src/foo"));
        assert_eq!(foo.group.as_deref(), Some("tools"));
        assert_eq!(foo.branches.as_deref(), Some(&["main".to_string(), "next".to_string()][..]));
        assert_eq!(config.project("bar").unwrap().remote["backup"], Role::Ignore);
    }

    #[test]
    fn a_later_layer_overrides_field_by_field() {
        let local = r#"
[settings]
on_diverged = "merge"

[project.foo]
path = "/home/alice/work/foo"
branches = ["main"]

[project.bar]
skip = true

[project.baz]
path = "/srv/src/baz"
hold = true
"#;
        let config = config(&[layer("shared.toml", SHARED), layer("config.toml", local)]).unwrap();
        assert_eq!(config.settings.stale_after, Duration::from_secs(7200));
        assert_eq!(config.settings.on_diverged, OnDiverged::Merge);

        let foo = config.project("foo").unwrap();
        assert_eq!(foo.path, Path::new("/home/alice/work/foo"));
        assert_eq!(foo.group.as_deref(), Some("tools"));
        // a list is replaced whole, not added to
        assert_eq!(foo.branches.as_deref(), Some(&["main".to_string()][..]));

        let bar = config.project("bar").unwrap();
        assert!(bar.skip);
        assert_eq!(bar.path, Path::new("/srv/src/bar"));
        assert_eq!(bar.remote["backup"], Role::Ignore);
        assert!(config.project("baz").unwrap().hold);
        assert_eq!(config.projects.len(), 3);
    }

    #[test]
    fn what_is_wrong_is_said() {
        assert!(error("[project.foo]\npath = \"/srv/foo\"\nremotes.origin = \"sync\"\n").contains("remotes"));
        assert!(error("[project.foo]\ngroup = \"tools\"\n").contains("project.foo: no path"));
        assert!(error("[project.foo]\npath = \"src/foo\"\n").contains("not absolute"));
        assert!(error("[project.foo]\npath = \"/srv/foo\"\nremote.origin = \"both\"\n").contains("both"));
        assert!(error("[settings]\nstale_after = \"soon\"\n").contains("not a duration"));
        assert!(error("[settings]\njobs_per_host = 0\n").contains("at least 1"));
        assert!(error("[host.forge]\nmatch = []\n").contains("names no host"));
        let twice = "[host.a]\nmatch = [\"example.com\"]\n[host.b]\nmatch = [\"Example.com\"]\n";
        assert!(error(twice).contains("already matched by host.a"));
    }

    #[test]
    fn includes_are_read_under_the_file() {
        let tmp = tempdir().unwrap();
        fs::write(tmp.path().join("shared.toml"), SHARED).unwrap();
        let file = tmp.path().join("config.toml");
        fs::write(&file, "include = [\"shared.toml\"]\n\n[project.foo]\nhidden = true\n").unwrap();

        let config = Config::load(Some(&file)).unwrap();
        assert_eq!(config.file, file);
        let foo = config.project("foo").unwrap();
        assert!(foo.hidden);
        assert_eq!(foo.path, Path::new("/srv/src/foo"));

        fs::write(&file, "include = [\"missing.toml\"]\n").unwrap();
        assert!(Config::load(Some(&file)).is_err());
        assert!(Config::load(Some(&tmp.path().join("none.toml"))).is_err());
    }

    #[test]
    fn an_appended_project_reads_back() {
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("deep").join("config.toml");
        let plain = NewProject { path: "/srv/src/foo".into(), group: None, hidden: false, url: None };
        assert_eq!(render_project("foo", &plain).unwrap(), "[project.foo]\npath = \"/srv/src/foo\"\n");

        append_project(&file, "foo", &plain).unwrap();
        let both = IndexMap::from([("work".to_string(), "git@git.example.org:team/odd.git".to_string()), ("origin".to_string(), "/srv/git/odd.git".to_string())]);
        let odd = NewProject { path: "/srv/src/odd name".into(), group: Some("/srv/src".into()), hidden: true, url: Urls::of(both.clone()) };
        append_project(&file, "odd.name", &odd).unwrap();

        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("\n\n[project.\"odd.name\"]\n"), "{text}");
        let config = Config::load(Some(&file)).unwrap();
        assert_eq!(config.projects.len(), 2);
        let odd = config.project("odd.name").unwrap();
        assert_eq!(odd.path, Path::new("/srv/src/odd name"));
        assert_eq!(odd.group.as_deref(), Some("/srv/src"));
        assert!(odd.hidden && !config.project("foo").unwrap().hidden);
        assert_eq!(odd.urls, both, "in the order written: the first is cloned from");
        assert!(config.project("foo").unwrap().urls.is_empty());
    }

    #[test]
    fn one_url_is_the_origins_and_a_table_names_each_remote() {
        let text = "[project.foo]\npath = \"/srv/foo\"\nurl = \"git@example.com:alice/foo.git\"\n\
                    [project.bar]\npath = \"/srv/bar\"\nurl = { work = \"git@git.example.org:team/bar.git\", origin = \"git@example.com:alice/bar.git\" }\n";
        let config = config(&[layer("config.toml", text)]).unwrap();
        let urls = |name: &str| -> Vec<(&str, &str)> {
            config.project(name).unwrap().urls.iter().map(|(name, url)| (name.as_str(), url.as_str())).collect()
        };
        assert_eq!(urls("foo"), [("origin", "git@example.com:alice/foo.git")]);
        assert_eq!(urls("bar"), [("work", "git@git.example.org:team/bar.git"), ("origin", "git@example.com:alice/bar.git")]);

        // as a file would have them again
        let one = Urls::of(config.project("foo").unwrap().urls.clone()).unwrap();
        assert_eq!(render_urls("foo", &one).unwrap(), "[project.foo]\nurl = \"git@example.com:alice/foo.git\"\n");
        let named = Urls::of(config.project("bar").unwrap().urls.clone()).unwrap();
        let written: String = render_urls("bar", &named).unwrap();
        let again = Config::from_layers(&[layer("urls.toml", &written), layer("config.toml", "[project.bar]\npath = \"/srv/bar\"\n")], "config.toml".into());
        assert_eq!(again.unwrap().project("bar").unwrap().urls, config.project("bar").unwrap().urls, "{written}");
        assert_eq!(Urls::of(IndexMap::new()), None);
        assert!(error("[project.foo]\npath = \"/srv/foo\"\nurl = 3\n").contains("url"));
    }
}
