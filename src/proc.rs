// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
A program run to its end or to a time limit, whichever comes first, with
what it wrote kept. For the programs that talk to a remote: a host that
stops answering must not hold a worker for ever.
*/

use rustix::process::{Pid, Signal, getpgid, kill_process_group};
use std::{
    io::{Read, Result},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// How often a running program is looked at.
const POLL: Duration = Duration::from_millis(25);

/// Why a program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// By itself, with this exit status; none when a signal ended it.
    Exited(Option<i32>),
    /// It ran out of time and was killed.
    TimedOut,
    /// It was killed because the run was called off.
    Stopped,
}

/// A program that has ended, and what it wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub end: End,
    pub stdout: String,
    pub stderr: String,
}

impl Finished {
    pub fn success(&self) -> bool {
        self.end == End::Exited(Some(0))
    }

    /// The last line it wrote to stderr that is not empty: mostly the reason it failed.
    pub fn last_word(&self) -> &str {
        self.stderr.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or("")
    }
}

/// `command` in a process group of its own and with nothing to read: all it starts ends with it.
pub fn detached(command: &mut Command) -> &mut Command {
    command.stdin(Stdio::null()).process_group(0)
}

/**
Run `command` until it ends, `timeout` has passed or `stop` is set. What
it writes is collected; its stdin is as the caller set it. Out of time or
stopped, it is killed: its whole process group when it leads one (see
[detached]), so that the ssh under a git goes with it.
*/
pub fn run(command: &mut Command, timeout: Duration, stop: Option<&AtomicBool>) -> Result<Finished> {
    let mut child: Child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let deadline: Instant = Instant::now() + timeout;

    thread::scope(|scope| {
        let stdout = scope.spawn(|| read(out.as_mut()));
        let stderr = scope.spawn(|| read(err.as_mut()));

        let end: End = loop {
            if let Some(status) = child.try_wait()? {
                break End::Exited(status.code());
            }
            let stopped: bool = stop.is_some_and(|stop| stop.load(Ordering::Acquire));
            if stopped || Instant::now() >= deadline {
                kill(&mut child);
                _ = child.wait();
                break if stopped { End::Stopped } else { End::TimedOut };
            }
            thread::sleep(POLL);
        };
        Ok(Finished { end, stdout: stdout.join().unwrap_or_default(), stderr: stderr.join().unwrap_or_default() })
    })
}

/// All that comes out of `pipe`, as text.
fn read(pipe: Option<&mut impl Read>) -> String {
    let mut text: Vec<u8> = Vec::new();
    if let Some(pipe) = pipe {
        _ = pipe.read_to_end(&mut text);
    }
    String::from_utf8_lossy(&text).into_owned()
}

/// Kill `child`, and with it its process group if it leads one.
fn kill(child: &mut Child) {
    let pid: Pid = Pid::from_child(child);
    match getpgid(Some(pid)) {
        Ok(group) if group == pid => _ = kill_process_group(pid, Signal::KILL),
        _ => _ = child.kill(),
    }
}

/* ===== tests ============================================================== */

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        detached(&mut command);
        command
    }

    #[test]
    fn what_it_wrote_and_how_it_ended() {
        let done = run(&mut sh("echo out; echo first >&2; echo; echo ' last ' >&2; exit 3"), LONG, None).unwrap();
        assert_eq!(done.end, End::Exited(Some(3)));
        assert_eq!((done.stdout.as_str(), done.last_word()), ("out\n\n", "last"));
        assert!(!done.success());
        assert!(run(&mut sh("true"), LONG, None).unwrap().success());
        assert!(run(&mut Command::new("/nowhere/no-such-program"), LONG, None).is_err());
    }

    #[test]
    fn out_of_time_it_is_killed_with_all_it_started() {
        let started = Instant::now();
        // the sleep in the background holds the pipes open: only the group's end closes them
        let done = run(&mut sh("sleep 30 & echo begun; wait"), Duration::from_millis(200), None).unwrap();
        assert_eq!((done.end, done.stdout.as_str()), (End::TimedOut, "begun\n"));
        assert!(started.elapsed() < LONG / 2);
    }

    #[test]
    fn called_off_it_is_stopped() {
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let done = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                stop.store(true, Ordering::Release);
            });
            run(&mut sh("sleep 30"), LONG, Some(&stop)).unwrap()
        });
        assert_eq!(done.end, End::Stopped);
        assert!(started.elapsed() < LONG / 2);
    }
}
