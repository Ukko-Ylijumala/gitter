// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
Paths as a configuration writes them: `~/src/foo` for a path under the
home directory, so one file serves machines whose home directories differ.
Also where the configuration file itself is.
*/

use anyhow::{Result, anyhow, bail};
use std::{
    env,
    path::{Path, PathBuf},
};

/// The directory of the app's files under the configuration home.
const APP_DIR: &str = "gitter";
/// The configuration file read when none is named.
const CONFIG_FILE: &str = "config.toml";
/// The configuration home under the home directory, without `XDG_CONFIG_HOME`.
const CONFIG_HOME: &str = ".config";

/// The home directory, by `HOME`.
pub fn home() -> Option<PathBuf> {
    env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from)
}

/// `text` with a leading `~` as the home directory.
pub fn expand_home(text: &str) -> Result<PathBuf> {
    expand_home_in(text, home().as_deref())
}

/// As [expand_home], the home directory given.
pub fn expand_home_in(text: &str, home: Option<&Path>) -> Result<PathBuf> {
    let rest: &str = match text.strip_prefix('~') {
        Some("") => "",
        Some(rest) if rest.starts_with('/') => rest.trim_start_matches('/'),
        // `~user/..` is a shell's to expand, and a plain path has nothing to expand
        Some(_) => bail!("{text:?}: only a bare ~ stands for the home directory"),
        None => return Ok(PathBuf::from(text)),
    };
    let home: &Path = home.ok_or_else(|| anyhow!("{text:?}: no home directory (HOME is not set)"))?;
    Ok(if rest.is_empty() { home.to_path_buf() } else { home.join(rest) })
}

/// `path` with the home directory as `~`, as a configuration writes it.
pub fn abbreviate_home(path: &Path) -> String {
    abbreviate_home_in(path, home().as_deref())
}

/// As [abbreviate_home], the home directory given.
pub fn abbreviate_home_in(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/**
The configuration file read when none is named: `gitter/config.toml`
under `XDG_CONFIG_HOME` if that is an absolute path, else under
`~/.config`.
*/
pub fn default_config_file() -> Result<PathBuf> {
    let xdg: Option<PathBuf> = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|dir| dir.is_absolute());
    let base: PathBuf = match xdg {
        Some(dir) => dir,
        None => home().ok_or_else(|| anyhow!("no home directory (HOME is not set): name a file with --config"))?.join(CONFIG_HOME),
    };
    Ok(base.join(APP_DIR).join(CONFIG_FILE))
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_is_the_home_directory() {
        let home = Path::new("/home/alice");
        assert_eq!(expand_home_in("~/src/foo", Some(home)).unwrap(), Path::new("/home/alice/src/foo"));
        assert_eq!(expand_home_in("~", Some(home)).unwrap(), home);
        assert_eq!(expand_home_in("/srv/foo", Some(home)).unwrap(), Path::new("/srv/foo"));
        assert_eq!(expand_home_in("/srv/foo", None).unwrap(), Path::new("/srv/foo"));
    }

    #[test]
    fn tilde_needs_a_home_and_is_nobody_elses() {
        assert!(expand_home_in("~/src", None).is_err());
        assert!(expand_home_in("~bob/src", Some(Path::new("/home/alice"))).is_err());
    }

    #[test]
    fn abbreviation_is_the_way_back() {
        let home = Path::new("/home/alice");
        assert_eq!(abbreviate_home_in(Path::new("/home/alice/src/foo"), Some(home)), "~/src/foo");
        assert_eq!(abbreviate_home_in(home, Some(home)), "~");
        assert_eq!(abbreviate_home_in(Path::new("/home/alicia/foo"), Some(home)), "/home/alicia/foo");
        assert_eq!(abbreviate_home_in(Path::new("/srv/foo"), None), "/srv/foo");
    }
}
