// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
A remote's URL taken apart: the host it is on, which decides its column,
and the path there, whose start says whose repository it is.
*/

use strum::{Display, EnumString};

/// The suffix a repository's path may carry.
const GIT_SUFFIX: &str = ".git";

/// How a remote is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumString)]
#[strum(serialize_all = "lowercase", ascii_case_insensitive)]
pub enum Transport {
    Ssh,
    Https,
    Http,
    Git,
    /// A path on this machine.
    Local,
}

/// What a remote's URL says: where, and what there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    /// The host in lower case; [None] for a path on this machine.
    pub host: Option<String>,
    /// The path on the host, without the slashes around it or a closing `.git`.
    pub path: String,
    pub transport: Transport,
    /// The user named before the host, if one is.
    pub user: Option<String>,
    /// The port named after the host, if one is.
    pub port: Option<u16>,
}

impl Transport {
    /// The port it is on where a URL names none; none for a path.
    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Ssh => Some(22),
            Self::Https => Some(443),
            Self::Http => Some(80),
            Self::Git => Some(9418),
            Self::Local => None,
        }
    }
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
            // a scheme nobody knows (`git+ssh`, a remote helper's) is most likely carried by ssh
            let transport: Transport = scheme.parse().unwrap_or(Transport::Ssh);
            return Self::remote(authority, path, transport);
        }
        /*
        scp-like: a colon before the first slash. A single letter before it
        would be a drive of a Windows path, which git reads as a path too.
        */
        if let Some((before, path)) = url.split_once(':')
            && !before.contains('/')
            && before.len() > 1
        {
            return Self::remote(before, path, Transport::Ssh);
        }
        Self::local(url)
    }

    fn local(path: &str) -> Self {
        Self { host: None, path: clean_path(path), transport: Transport::Local, user: None, port: None }
    }

    /// What is at `path` on the host of `[user[:password]@]host[:port]`.
    fn remote(authority: &str, path: &str, transport: Transport) -> Self {
        let (user, host): (Option<&str>, &str) = match authority.rsplit_once('@') {
            Some((user, host)) => (Some(user.split_once(':').map_or(user, |(name, _)| name)), host),
            None => (None, authority),
        };
        let (host, port): (&str, Option<u16>) = match host.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
            Some((address, port)) => (address, port.strip_prefix(':').and_then(|port| port.parse().ok())),
            None => match host.rsplit_once(':') {
                Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => (name, port.parse().ok()),
                _ => (host, None),
            },
        };
        Self {
            host: Some(host.to_ascii_lowercase()),
            path: clean_path(path),
            transport,
            user: user.filter(|user| !user.is_empty()).map(str::to_string),
            port,
        }
    }

    /// The port the remote is reached on: the one named, or the transport's own.
    pub fn port(&self) -> Option<u16> {
        self.port.or(self.transport.default_port())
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
    fn how_it_is_reached() {
        let how = |url: &str| {
            let url = RemoteUrl::parse(url);
            (url.transport, url.user.clone(), url.port())
        };
        let user = |name: &str| Some(name.to_string());
        assert_eq!(how("git@example.com:alice/foo.git"), (Transport::Ssh, user("git"), Some(22)));
        assert_eq!(how("example.com:alice/foo"), (Transport::Ssh, None, Some(22)));
        assert_eq!(how("ssh://git@example.com:2222/foo"), (Transport::Ssh, user("git"), Some(2222)));
        assert_eq!(how("ssh://git@[2001:db8::1]:2200/foo"), (Transport::Ssh, user("git"), Some(2200)));
        assert_eq!(how("SSH://[2001:db8::1]/foo"), (Transport::Ssh, None, Some(22)));
        assert_eq!(how("https://alice:secret@example.com:8443/foo"), (Transport::Https, user("alice"), Some(8443)));
        assert_eq!(how("http://example.com/foo"), (Transport::Http, None, Some(80)));
        assert_eq!(how("git://example.com/foo"), (Transport::Git, None, Some(9418)));
        assert_eq!(how("git+ssh://git@example.com/foo"), (Transport::Ssh, user("git"), Some(22)));
        assert_eq!(how("/srv/git/foo.git"), (Transport::Local, None, None));
        assert_eq!(how("file:///srv/git/foo.git"), (Transport::Local, None, None));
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
