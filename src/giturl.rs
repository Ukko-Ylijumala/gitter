// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
A remote's URL taken apart: the host it is on, which decides its column,
and the path there, whose start says whose repository it is.
*/

/// The suffix a repository's path may carry.
const GIT_SUFFIX: &str = ".git";

/// What a remote's URL says: where, and what there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    /// The host in lower case; [None] for a path on this machine.
    pub host: Option<String>,
    /// The path on the host, without the slashes around it or a closing `.git`.
    pub path: String,
}

impl RemoteUrl {
    /**
    Read a URL in any of the forms git takes: `scheme://[user@]host[:port]/path`,
    the scp-like `[user@]host:path`, and a path on this machine (also as
    `file://`). Never fails: what is none of the first two is a path.
    */
    pub fn parse(url: &str) -> Self {
        let url: &str = url.trim();
        if let Some((scheme, rest)) = url.split_once("://") {
            if scheme.eq_ignore_ascii_case("file") {
                return Self::local(rest);
            }
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            return Self { host: Some(host_of(authority)), path: clean_path(path) };
        }
        /*
        scp-like: a colon before the first slash. A single letter before it
        would be a drive of a Windows path, which git reads as a path too.
        */
        if let Some((before, path)) = url.split_once(':')
            && !before.contains('/')
            && before.len() > 1
        {
            return Self { host: Some(host_of(before)), path: clean_path(path) };
        }
        Self::local(url)
    }

    fn local(path: &str) -> Self {
        Self { host: None, path: clean_path(path) }
    }

    /// The repository's name: the last segment of the path.
    pub fn name(&self) -> &str {
        self.path.rsplit_once('/').map_or(self.path.as_str(), |(_, name)| name)
    }

    /// Whose it is on its host: the path before the name, `alice` or `team/sub`.
    pub fn owner(&self) -> Option<&str> {
        self.path.rsplit_once('/').map(|(owner, _)| owner).filter(|owner| !owner.is_empty())
    }

    /**
    Whether `pattern` names the owner, in any case: the owner itself
    (`alice`), a group above it (`team` for `team/sub`), or either with
    the host before it (`example.com/alice`).
    */
    pub fn owned_by(&self, pattern: &str) -> bool {
        let Some(owner) = self.owner() else { return false };
        let pattern: &str = pattern.trim_matches('/');
        if within(owner, pattern) {
            return true;
        }
        self.host.as_deref().is_some_and(|host| within(&format!("{host}/{owner}"), pattern))
    }
}

/// Whether `path` is `prefix` or lies under it, in any case.
fn within(path: &str, prefix: &str) -> bool {
    let (path, prefix) = (path.to_ascii_lowercase(), prefix.to_ascii_lowercase());
    !prefix.is_empty() && path.strip_prefix(&prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The host of `[user@]host[:port]`, in lower case; an IPv6 address without its brackets.
fn host_of(authority: &str) -> String {
    let host: &str = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host: &str = match host.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((address, _)) => address,
        None => match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        },
    };
    host.to_ascii_lowercase()
}

fn clean_path(path: &str) -> String {
    let path: &str = path.trim_matches('/');
    path.strip_suffix(GIT_SUFFIX).unwrap_or(path).to_string()
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(url: &str) -> (Option<String>, String) {
        let url = RemoteUrl::parse(url);
        (url.host, url.path)
    }

    fn at(host: &str, path: &str) -> (Option<String>, String) {
        (Some(host.to_string()), path.to_string())
    }

    #[test]
    fn the_forms_git_takes() {
        assert_eq!(parsed("git@example.com:alice/foo.git"), at("example.com", "alice/foo"));
        assert_eq!(parsed("example.com:alice/foo"), at("example.com", "alice/foo"));
        assert_eq!(parsed("https://example.com/alice/foo.git"), at("example.com", "alice/foo"));
        assert_eq!(parsed("https://alice:secret@Example.COM:8443/alice/foo/"), at("example.com", "alice/foo"));
        assert_eq!(parsed("ssh://git@example.com:2222/team/sub/foo.git"), at("example.com", "team/sub/foo"));
        assert_eq!(parsed("git://example.com/foo.git"), at("example.com", "foo"));
        assert_eq!(parsed("ssh://git@[2001:db8::1]:22/alice/foo"), at("2001:db8::1", "alice/foo"));
    }

    #[test]
    fn a_path_has_no_host() {
        assert_eq!(parsed("/srv/git/foo.git"), (None, "srv/git/foo".to_string()));
        assert_eq!(parsed("../foo"), (None, "../foo".to_string()));
        assert_eq!(parsed("file:///srv/git/foo.git"), (None, "srv/git/foo".to_string()));
        assert_eq!(parsed("./odd:name/foo"), (None, "./odd:name/foo".to_string()));
    }

    #[test]
    fn name_and_owner() {
        let url = RemoteUrl::parse("git@example.com:team/sub/foo.git");
        assert_eq!(url.name(), "foo");
        assert_eq!(url.owner(), Some("team/sub"));
        assert_eq!(RemoteUrl::parse("git://example.com/foo.git").owner(), None);
    }

    #[test]
    fn owned_by_the_owner_or_a_group_above() {
        let url = RemoteUrl::parse("git@example.com:Team/sub/foo.git");
        assert!(url.owned_by("team/sub"));
        assert!(url.owned_by("team"));
        assert!(url.owned_by("TEAM/"));
        assert!(url.owned_by("example.com/team"));
        assert!(!url.owned_by("tea"));
        assert!(!url.owned_by("sub"));
        assert!(!url.owned_by("example.org/team"));
        assert!(!url.owned_by(""));
    }
}
