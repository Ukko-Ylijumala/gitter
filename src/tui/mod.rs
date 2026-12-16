// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The TUI: every project a row, every host a column, and where each stands
as of the last fetch of each remote. It reads the repositories on disk,
again every now and then and when asked, and fetches when asked: nothing
else of a remote is touched.
*/

pub mod app;
#[cfg(test)]
pub(crate) mod fake;
pub mod query;
pub mod view;

use anyhow::{Context, Result};
use crossterm::event::{Event as TermEvent, KeyboardEnhancementFlags};
use minitui::{DrawErrors, Input, SignalHandler, TerminalGuard, Waker};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use self::{
    app::{Action, App, Asked},
    view::draw,
};
use crate::{
    askpass::AskServer,
    config::Config,
    paths::{RunDir, state_file},
    report::Survey,
    ssh::Ask,
    state::State,
    sweep::{Event, Sweeper},
};

/// The longest the loop waits before a frame: the ages shown move on.
const TICK: Duration = Duration::from_secs(1);
/// How often the repositories are looked at without being asked.
const REREAD: Duration = Duration::from_secs(30);
/// How many frames in a row may fail before the terminal is taken for gone.
const GIVE_UP_AFTER: u64 = 100;
static PANIC_PREFIX: &str = "gitter";

/// What the threads at work send the loop.
enum Msg<'a> {
    /// The repositories, looked at again.
    Survey(Survey<'a>),
    /// Something that happened in the fetch under way.
    Sweep(Event<'a>),
}

/**
Runs the TUI over the projects of `config` until it is quit. With
`no_prompt` ssh's questions are never put to the user: a host that needs
a passphrase is locked.
*/
pub fn run(config: &Config, no_prompt: bool) -> Result<()> {
    let survey = Survey::take(config, true);
    let (state, state_error): (State, Option<String>) = match State::open(state_file()) {
        Ok(state) => (state, None),
        Err(e) => (State::default(), Some(format!("{e:#}"))),
    };
    let waker = Waker::new();
    let quit = Arc::new(AtomicBool::new(false));
    // before the guard: a signal from here on cannot strand the terminal
    SignalHandler::builder()
        .on_signal({
            let (waker, quit) = (waker.clone(), quit.clone());
            move |_| {
                quit.store(true, Ordering::Release);
                waker.wake();
            }
        })
        .install()
        .context("cannot listen for signals")?;

    // what ssh asks comes here, to be asked in a dialog; without a place for the socket, nothing is asked
    let run_dir: Option<RunDir> = RunDir::create().ok();
    let (ask, questions): (Sender<Asked>, Receiver<Asked>) = mpsc::channel();
    let put = {
        let waker = waker.clone();
        move |question| {
            let (reply, answer) = mpsc::channel();
            ask.send(Asked { question, reply }).ok()?;
            waker.wake();
            answer.recv().ok().flatten()
        }
    };
    let server: Option<AskServer> = match (&run_dir, no_prompt) {
        (Some(dir), false) => AskServer::start(dir.path(), put).ok(),
        _ => None,
    };
    let halt = AtomicBool::new(false);
    let sweeper = Sweeper::new(config, &state, server.as_ref().map(Ask::Server), run_dir.as_ref().map(RunDir::path), &halt);

    let mut guard = TerminalGuard::builder()
        .keyboard_enhancement(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        .panic_prefix(PANIC_PREFIX)
        .build()
        .context("cannot take the terminal")?;
    let input = Input::spawn(&waker).context("cannot read the terminal")?;

    let mut app = App::new(config, survey, &state);
    if let Some(error) = state_error {
        app.log.warn(format!("nothing is remembered of this run's fetches: {error}"));
    }
    let mut errors = DrawErrors::new().give_up_after(GIVE_UP_AFTER);
    let (send, msgs): (Sender<Msg>, Receiver<Msg>) = mpsc::channel();
    let mut read: Instant = Instant::now();

    thread::scope(|scope| {
        let mut turn = || -> Result<bool> {
            let now = SystemTime::now();
            let drawn = guard.term.draw(|frame| draw(frame, &mut app, now)).map(|_| ());
            if let Some(report) = errors.record(drawn).context("the terminal is gone")? {
                app.log.push(report.level(), report.to_string());
            }

            let mut reread: bool = false;
            let mut event: Option<TermEvent> = input.next(TICK);
            // every key that is waiting, then one frame for them all
            while let Some(next) = event {
                if let TermEvent::Key(key) = next {
                    match app.key(key) {
                        Action::Quit => return Ok(false),
                        Action::Reread => reread = true,
                        Action::Stop => halt.store(true, Ordering::Release),
                        Action::Fetch(jobs) => {
                            app.begin_sweep(&jobs);
                            let (send, waker, sweeper) = (send.clone(), waker.clone(), &sweeper);
                            scope.spawn(move || {
                                sweeper.run(jobs, &|event| {
                                    // nobody to tell when the loop has ended
                                    _ = send.send(Msg::Sweep(event));
                                    waker.wake();
                                });
                            });
                        }
                        Action::None => {}
                    }
                }
                event = input.try_next();
            }

            for msg in msgs.try_iter() {
                match msg {
                    Msg::Survey(survey) => {
                        app.replace(survey);
                        read = Instant::now();
                    }
                    Msg::Sweep(event) => {
                        if matches!(event, Event::Finished) {
                            halt.store(false, Ordering::Release);
                        }
                        app.sweep_event(event);
                    }
                }
            }
            if let Ok(asked) = questions.try_recv() {
                app.ask(asked);
            }
            // while a fetch is under way its own readings are the news
            if (reread || read.elapsed() >= REREAD) && !app.reading && !app.sweeping {
                app.reading = true;
                let (send, waker) = (send.clone(), waker.clone());
                scope.spawn(move || {
                    _ = send.send(Msg::Survey(Survey::take(config, true)));
                    waker.wake();
                });
            }
            Ok(!quit.load(Ordering::Acquire))
        };
        let ended: Result<()> = loop {
            match turn() {
                Ok(true) => {}
                Ok(false) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        // the scope waits for the fetch: end it, and whoever waits for an answer gets none
        halt.store(true, Ordering::Release);
        app.asked = None;
        ended
    })
}
