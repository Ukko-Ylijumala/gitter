// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
What must hold before a remote reached by ssh is asked anything: that the
host lets this user in. Asked of ssh itself, the program git will run, so
its configuration, its known hosts and its keys are the user's own.

A key with a passphrase is the reason this is asked first, and once per
host: twenty fetches would each ask for it, or each fail for want of it.
Instead one ssh is run that may ask ([unlock]), with `AddKeysToAgent`, so
that the key it unlocked is in the agent for every program after it. ssh
offers the host the public halves first and asks for the passphrase of
the one the host accepts, so nothing is asked for a key that is not
needed. Where the user has no agent, one is started for the run
([Agent::start]) and ends with it.
*/

use anyhow::{Context, Result, bail};
use std::{
    env,
    fmt::{self, Display, Formatter},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};

use crate::{
    askpass::AskServer,
    giturl::{RemoteUrl, Transport},
    net::Endpoint,
    proc::{End, Finished, detached, run},
};

/* ===== consts ============================================================== */

const SSH: &str = "ssh";
const SSH_ADD: &str = "ssh-add";
const SSH_AGENT: &str = "ssh-agent";
const SHELL: &str = "sh";
/**
An agent that ends when this program does, however it ends: the shell
reads until whoever holds the other end of its stdin is gone, and then
takes the agent and the directory of its socket with it. `$1` is the
agent's program, `$2` the directory, `$3` the socket.
*/
static AGENT_SCRIPT: &str = r#""$1" -D -a "$3" >/dev/null 2>&1 & agent=$!; cat >/dev/null; kill "$agent"; rm -rf "$2""#;
/// Where the programs find the agent.
pub const AGENT_ENV: &str = "SSH_AUTH_SOCK";
static AGENT_SOCKET: &str = "agent.sock";
/// The port ssh is on where nothing says otherwise.
const SSH_PORT: u16 = 22;
/// The exit status with which ssh says the failure is its own, not the remote command's.
const SSH_FAILED: i32 = 255;
/// The exit status with which `ssh-add -l` says no agent answered.
const NO_AGENT: i32 = 2;
/// How long the local programs get: asking ssh for its configuration, an agent for its keys.
const LOCAL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a started agent gets to make its socket, and how often that is looked for.
const AGENT_START: Duration = Duration::from_secs(3);
const AGENT_POLL: Duration = Duration::from_millis(10);
/// How many times ssh asks for a passphrase before it gives the key up.
const TRIES: u8 = 3;
/// What ssh writes when the host takes none of the keys, and when it does not know the host.
static DENIED: &str = "Permission denied";
static HOST_KEY: &str = "Host key verification failed";

/* ===== types =============================================================== */

/// Whom ssh is told to reach, as a remote's URL names it; the name may be one of ssh's own configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Target {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

/// Whether a host lets the user in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    Ok,
    /// It takes none of the keys that can be used as things are: one may need its passphrase.
    Denied,
    /// ssh does not know the host's key, or knows another: for the user to decide.
    HostKey,
    /// It was not reached, or ssh failed some other way; what ssh said.
    Failed(String),
}

/// How the user is asked what ssh needs to know.
#[derive(Debug, Clone, Copy)]
pub enum Ask<'a> {
    /// On the terminal this program has, by ssh itself.
    Terminal,
    /// Through the askpass server, which shows the question where the user is looking.
    Server(&'a AskServer),
}

/// An ssh agent: the user's, or one started for this run.
#[derive(Debug)]
pub struct Agent {
    socket: PathBuf,
    /// The agent's process when it is this run's own.
    child: Option<Child>,
}

/* ===== Target ============================================================== */

impl Target {
    /// The target of a remote that is reached by ssh.
    pub fn of(url: &RemoteUrl) -> Option<Self> {
        let host: &String = url.host.as_ref().filter(|_| url.transport == Transport::Ssh)?;
        Some(Self { user: url.user.clone(), host: host.clone(), port: url.port })
    }

    /// The arguments that name it to ssh.
    fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        if let Some(port) = self.port {
            args.extend(["-p".to_string(), port.to_string()]);
        }
        args.push(match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        });
        args
    }

    /**
    Where ssh would connect for it: its own configuration may give the
    name another host or another port. As the URL says when ssh cannot be
    asked.
    */
    pub fn endpoint(&self) -> Endpoint {
        let asked = run(detached(Command::new(SSH).arg("-G").args(self.args())), LOCAL_TIMEOUT, None);
        let (hostname, port) = match &asked {
            Ok(done) if done.success() => read_config(&done.stdout),
            _ => (None, None),
        };
        Endpoint { host: hostname.unwrap_or_else(|| self.host.clone()), port: port.or(self.port).unwrap_or(SSH_PORT) }
    }
}

impl Display for Target {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        f.write_str(&self.host)?;
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

/// The host name and the port in what `ssh -G` wrote.
fn read_config(text: &str) -> (Option<String>, Option<u16>) {
    let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(' ')).map(str::trim);
    (value("hostname").map(str::to_string), value("port").and_then(|port| port.parse().ok()))
}

/* ===== asking a host ======================================================= */

/// An ssh that runs nothing on the host and takes no password: a key, or nothing.
fn ssh(connect_timeout: Duration, agent: Option<&Agent>) -> Command {
    let mut command = Command::new(SSH);
    command
        .arg("-T")
        .args(["-o", &format!("ConnectTimeout={}", connect_timeout.as_secs().max(1))])
        .args(["-o", "PasswordAuthentication=no", "-o", "KbdInteractiveAuthentication=no"])
        .env("LC_ALL", "C");
    if let Some(agent) = agent {
        command.env(AGENT_ENV, &agent.socket);
    }
    command
}

/// What ssh's end says of the host.
fn classify(done: &Finished) -> Auth {
    match done.end {
        End::Exited(Some(SSH_FAILED)) if done.stderr.contains(DENIED) => Auth::Denied,
        End::Exited(Some(SSH_FAILED)) if done.stderr.contains(HOST_KEY) => Auth::HostKey,
        End::Exited(Some(SSH_FAILED)) => Auth::Failed(done.last_word().to_string()),
        // any other status is the host's own word: it let the user in to say it
        End::Exited(_) => Auth::Ok,
        End::TimedOut => Auth::Failed("no answer".to_string()),
        End::Stopped => Auth::Failed("called off".to_string()),
    }
}

/**
Whether `target` lets the user in as things are, with no question asked:
by a key in the agent, or one without a passphrase.
*/
pub fn check(target: &Target, connect_timeout: Duration, agent: Option<&Agent>, stop: Option<&AtomicBool>) -> Auth {
    let mut command: Command = ssh(connect_timeout, agent);
    command.args(["-o", "BatchMode=yes"]).args(target.args());
    // the connection, and as long again for the host to answer
    match run(detached(&mut command), connect_timeout * 2, stop) {
        Ok(done) => classify(&done),
        Err(e) => Auth::Failed(format!("cannot run {SSH}: {e}")),
    }
}

/**
As [check], but ssh may ask: for the passphrase of the key the host
accepts, which then stays in `agent` for `lifetime` (zero: until it is
removed), and whether to trust a host it does not know. `patience` is how
long the user gets to answer.
*/
pub fn unlock(
    target: &Target,
    ask: Ask,
    agent: &Agent,
    lifetime: Duration,
    connect_timeout: Duration,
    patience: Duration,
    stop: Option<&AtomicBool>,
) -> Auth {
    let keep: String = match lifetime.as_secs() {
        0 => "yes".to_string(),
        secs => secs.to_string(),
    };
    let mut command: Command = ssh(connect_timeout, Some(agent));
    command
        .args(["-o", &format!("AddKeysToAgent={keep}"), "-o", &format!("NumberOfPasswordPrompts={TRIES}")])
        .args(target.args())
        .stdin(Stdio::null());
    match ask {
        // ssh asks on the terminal, which it must be in the foreground of
        Ask::Terminal => {}
        Ask::Server(server) => {
            server.serve(detached(&mut command));
        }
    }
    match run(&mut command, patience, stop) {
        Ok(done) => classify(&done),
        Err(e) => Auth::Failed(format!("cannot run {SSH}: {e}")),
    }
}

/* ===== Agent =============================================================== */

impl Agent {
    /// The user's agent, if `SSH_AUTH_SOCK` names one that answers.
    pub fn find() -> Option<Self> {
        let socket: PathBuf = env::var_os(AGENT_ENV).filter(|socket| !socket.is_empty()).map(PathBuf::from)?;
        let agent = Self { socket, child: None };
        agent.answers().then_some(agent)
    }

    /**
    An agent of this run's own, its socket in `dir`, which is the run's
    alone. It ends when this is dropped, and its keys with it; and when
    the program ends without getting that far, by what watches over it.
    */
    pub fn start(dir: &Path) -> Result<Self> {
        let socket: PathBuf = dir.join(AGENT_SOCKET);
        let child: Child = Command::new(SHELL)
            .args(["-c", AGENT_SCRIPT, SHELL, SSH_AGENT])
            .arg(dir)
            .arg(&socket)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("cannot run {SSH_AGENT}"))?;
        let agent = Self { socket, child: Some(child) };
        let deadline: Instant = Instant::now() + AGENT_START;
        while !agent.socket.exists() {
            if Instant::now() >= deadline {
                bail!("{SSH_AGENT} did not start");
            }
            thread::sleep(AGENT_POLL);
        }
        Ok(agent)
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Whether it is this run's own.
    pub fn is_private(&self) -> bool {
        self.child.is_some()
    }

    /// Whether an agent is behind the socket.
    fn answers(&self) -> bool {
        let listed = run(detached(Command::new(SSH_ADD).arg("-l").env(AGENT_ENV, &self.socket)), LOCAL_TIMEOUT, None);
        listed.is_ok_and(|done| matches!(done.end, End::Exited(Some(code)) if code != NO_AGENT))
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            // what watches over the agent ends it when its stdin closes
            drop(child.stdin.take());
            _ = child.wait();
        }
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn target(url: &str) -> Option<Target> {
        Target::of(&RemoteUrl::parse(url))
    }

    fn ended(code: i32, stderr: &str) -> Finished {
        Finished { end: End::Exited(Some(code)), stdout: String::new(), stderr: stderr.to_string() }
    }

    #[test]
    fn only_a_remote_reached_by_ssh_has_a_target() {
        let forge = target("git@example.com:alice/foo.git").unwrap();
        assert_eq!((forge.to_string(), forge.args()), ("git@example.com".to_string(), vec!["git@example.com".to_string()]));
        let odd = target("ssh://example.com:2222/foo").unwrap();
        assert_eq!(odd.to_string(), "example.com:2222");
        assert_eq!(odd.args(), ["-p", "2222", "example.com"]);
        assert_eq!(target("https://example.com/alice/foo.git"), None);
        assert_eq!(target("/srv/git/foo.git"), None);
    }

    #[test]
    fn where_ssh_would_connect() {
        let text = "user git\nhostname forge.example.com\nport 2222\nidentityfile ~/.ssh/id_ed25519\nhostnamefoo x\n";
        assert_eq!(read_config(text), (Some("forge.example.com".to_string()), Some(2222)));
        assert_eq!(read_config("user git\n"), (None, None));
    }

    #[test]
    fn what_ssh_said_of_the_host() {
        assert_eq!(classify(&ended(255, "git@example.com: Permission denied (publickey).\n")), Auth::Denied);
        assert_eq!(classify(&ended(255, "No ED25519 host key is known for example.com\nHost key verification failed.\n")), Auth::HostKey);
        assert_eq!(
            classify(&ended(255, "ssh: connect to host example.com port 22: Connection timed out\n")),
            Auth::Failed("ssh: connect to host example.com port 22: Connection timed out".to_string())
        );
        // a forge greets and hangs up: with 1, with 0, as it likes
        assert_eq!(classify(&ended(1, "Hi alice! You've successfully authenticated, but there is no shell access.\n")), Auth::Ok);
        assert_eq!(classify(&ended(0, "")), Auth::Ok);
        let timed_out = Finished { end: End::TimedOut, stdout: String::new(), stderr: String::new() };
        assert_eq!(classify(&timed_out), Auth::Failed("no answer".to_string()));
    }

    #[test]
    fn an_agent_of_the_runs_own() {
        let tmp = tempdir().unwrap();
        let dir: PathBuf = tmp.path().join("run");
        fs::create_dir(&dir).unwrap();
        let Ok(agent) = Agent::start(&dir) else {
            eprintln!("no {SSH_AGENT} to test with");
            return;
        };
        assert!(agent.is_private() && agent.answers());
        let socket: PathBuf = agent.socket().to_path_buf();
        drop(agent);
        assert!(!Agent { socket, child: None }.answers(), "it ended with the run");
        assert!(!dir.exists(), "and its directory with it");
    }
}
