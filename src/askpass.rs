// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The questions ssh asks, brought to where the user is looking: a key's
passphrase, whether an unknown host's key is the right one.

ssh asks through the program `SSH_ASKPASS` names when it has no terminal
of its own. That program is this one: run with [ASKPASS_ENV] set it is
only a messenger, which takes the question to the socket named there and
prints the answer for ssh. Behind the socket is the [AskServer] of the
run that started ssh, which puts the question to the user.

An answer goes from the user to ssh and is kept nowhere.
*/

use anyhow::{Context, Result};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

/// Set for a run that is only to carry a question: the socket to carry it to.
pub const ASKPASS_ENV: &str = "GITTER_ASKPASS";
/// ssh says with this what kind of question it asks.
const PROMPT_KIND_ENV: &str = "SSH_ASKPASS_PROMPT";
/// The kind that is a yes or a no, and the kind that asks nothing.
const KIND_CONFIRM: &str = "confirm";
const KIND_NONE: &str = "none";
static SOCKET: &str = "askpass.sock";
static SERVER_THREAD: &str = "gitter-askpass";
/// Before an answer on the wire, and in the place of one that was not given.
const ANSWERED: u8 = b'+';
const DECLINED: u8 = b'-';
/// The words in a question that say its answer is not to be shown.
static SECRET_WORDS: [&str; 3] = ["passphrase", "password", "pin"];

/// Something ssh wants to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// What ssh asks, in its words.
    pub prompt: String,
    /// Whether the answer is a secret, not to be shown as it is typed.
    pub secret: bool,
    /// Whether ssh only says something and waits to be told it was read.
    pub notice: bool,
}

/// Puts the questions of the programs it is the askpass of to `answer`.
#[derive(Debug)]
pub struct AskServer {
    socket: PathBuf,
    exe: PathBuf,
    stop: Arc<AtomicBool>,
}

impl Question {
    fn read(prompt: &str, kind: &str) -> Self {
        let lower: String = prompt.to_lowercase();
        Self {
            prompt: prompt.trim().to_string(),
            secret: kind != KIND_CONFIRM && SECRET_WORDS.iter().any(|word| lower.contains(word)),
            notice: kind == KIND_NONE,
        }
    }
}

impl AskServer {
    /**
    Listen on a socket in `dir`, which must be the user's alone. Each
    question is put to `answer`, one at a time; [None] from it declines,
    and the program that asked goes on without.
    */
    pub fn start(dir: &Path, answer: impl Fn(Question) -> Option<String> + Send + 'static) -> Result<Self> {
        let socket: PathBuf = dir.join(SOCKET);
        let listener = UnixListener::bind(&socket).with_context(|| format!("cannot listen on {}", socket.display()))?;
        let exe: PathBuf = env::current_exe().context("cannot tell which program this is")?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let serve = move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                if let Ok(stream) = stream {
                    // a messenger that went away mid-question is its own loss
                    _ = serve_one(stream, &answer);
                }
            }
        };
        thread::Builder::new().name(SERVER_THREAD.into()).spawn(serve).context("cannot start a thread")?;
        Ok(Self { socket, exe, stop })
    }

    /// Make this the askpass of `command`, to be used whether it has a terminal or not.
    pub fn serve(&self, command: &mut Command) {
        command
            .env("SSH_ASKPASS", &self.exe)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ASKPASS_ENV, &self.socket);
    }
}

impl Drop for AskServer {
    fn drop(&mut self) {
        // the thread waits for a messenger: be one, so that it looks at the flag
        self.stop.store(true, Ordering::Release);
        _ = UnixStream::connect(&self.socket);
    }
}

/// One messenger: its question in, the answer out.
fn serve_one(mut stream: UnixStream, answer: &impl Fn(Question) -> Option<String>) -> Result<()> {
    let mut asked = String::new();
    stream.read_to_string(&mut asked)?;
    let Some((kind, prompt)) = asked.split_once('\n') else { return Ok(()) };
    match answer(Question::read(prompt, kind)) {
        Some(text) => {
            stream.write_all(&[ANSWERED])?;
            stream.write_all(text.as_bytes())?;
        }
        None => stream.write_all(&[DECLINED])?,
    }
    Ok(())
}

/**
The messenger: take the question ssh gave as the argument to `socket`,
and print the answer for ssh. A failure says no answer was given, which
ssh takes as the user declining.
*/
pub fn carry(socket: &OsStr, prompt: Option<OsString>) -> ExitCode {
    match ask(Path::new(socket), &prompt.unwrap_or_default().to_string_lossy()) {
        Ok(Some(answer)) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        Ok(None) | Err(_) => ExitCode::FAILURE,
    }
}

fn ask(socket: &Path, prompt: &str) -> Result<Option<String>> {
    let kind: String = env::var(PROMPT_KIND_ENV).unwrap_or_default();
    let mut stream = UnixStream::connect(socket)?;
    stream.write_all(format!("{kind}\n{prompt}").as_bytes())?;
    stream.shutdown(Shutdown::Write)?;
    let mut reply: Vec<u8> = Vec::new();
    stream.read_to_end(&mut reply)?;
    Ok(match reply.split_first() {
        Some((&ANSWERED, answer)) => Some(String::from_utf8_lossy(answer).into_owned()),
        _ => None,
    })
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::tempdir;

    #[test]
    fn what_kind_of_question() {
        let q = |prompt: &str, kind: &str| Question::read(prompt, kind);
        assert!(q("Enter passphrase for key '/home/alice/.ssh/id_ed25519': ", "").secret);
        assert!(q("alice@example.com's password: ", "").secret);
        let host = q("Are you sure you want to continue connecting (yes/no/[fingerprint])? ", "");
        assert!(!host.secret && !host.notice);
        assert_eq!(host.prompt, "Are you sure you want to continue connecting (yes/no/[fingerprint])?");
        assert!(!q("Allow use of key with passphrase?", "confirm").secret);
        assert!(q("Confirm user presence for key", "none").notice);
    }

    #[test]
    fn a_question_goes_to_the_server_and_its_answer_back() {
        let dir = tempdir().unwrap();
        let seen: Arc<Mutex<Vec<Question>>> = Arc::default();
        let server = AskServer::start(dir.path(), {
            let seen = seen.clone();
            move |question| {
                let answer = (!question.prompt.contains("decline")).then(|| "correct horse".to_string());
                seen.lock().unwrap().push(question);
                answer
            }
        })
        .unwrap();

        assert_eq!(ask(&server.socket, "Enter passphrase for key 'k': ").unwrap().as_deref(), Some("correct horse"));
        assert_eq!(ask(&server.socket, "decline this").unwrap(), None);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].secret && seen[0].prompt == "Enter passphrase for key 'k':");

        let mut command = Command::new("true");
        server.serve(&mut command);
        let envs: Vec<_> = command.get_envs().map(|(key, _)| key.to_string_lossy().into_owned()).collect();
        assert_eq!(envs, [ASKPASS_ENV, "SSH_ASKPASS", "SSH_ASKPASS_REQUIRE"]);
    }

    #[test]
    fn nobody_behind_the_socket_is_no_answer() {
        let dir = tempdir().unwrap();
        assert!(ask(&dir.path().join("none.sock"), "anyone?").is_err());
    }
}
