// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The TUI: every project a row, every host a column, and where each stands
as of the last fetch of each remote. It reads the repositories on disk,
again every now and then and when asked; it fetches when asked, and
brings a project and its remotes level when asked and the plan it shows
first is agreed to. A project that is not on this machine it clones.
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
    branch,
    config::Config,
    edit::{Change, RemoteStep},
    paths::RunDir,
    report::Survey,
    ssh::Ask,
    state::State,
    sweep::{Event, Sweeper},
    tag,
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
    /// Something that happened in the fetch or the sync under way.
    Sweep(Event<'a>),
}

/**
The configuration with what was toggled in the TUI laid over it, kept for
as long as the program runs: what was read while it was current points
into it. One is made at the start and one more whenever a key toggles
something, which is as often as a hand presses that key.
*/
fn laid(base: &Config, state: &State) -> &'static Config {
    let mut config: Config = base.clone();
    state.overlay(&mut config);
    Box::leak(Box::new(config))
}

/// Give what the state file keeps by the name of a project or of a remote the name `change` gave it.
fn remember(state: &State, change: &Change) -> Result<()> {
    let Change::Project(edit) = change else { return Ok(()) };
    for step in edit.remotes.iter().flat_map(|remotes| remotes.steps().unwrap_or_default()) {
        match step {
            RemoteStep::Remove(old) => state.rename_remote(&edit.project, &old, None)?,
            RemoteStep::Rename { old, new } => state.rename_remote(&edit.project, &old, Some(&new))?,
            RemoteStep::SetUrl { .. } | RemoteStep::Add { .. } => {}
        }
    }
    match &edit.rename {
        Some(new) => state.rename_project(&edit.project, new),
        None => Ok(()),
    }
}

/**
Runs the TUI over the projects of the configuration `base`, with what
`state` has toggled laid over it, until it is quit. With `no_prompt`
ssh's questions are never put to the user: a host that needs a
passphrase is locked.
*/
pub fn run(base: &Config, state: &State, state_error: Option<String>, no_prompt: bool) -> Result<()> {
    let mut base: &Config = base;
    let config: &Config = laid(base, state);
    let survey = Survey::take(config, true);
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
    let sweeper = Sweeper::new(state, server.as_ref().map(Ask::Server), run_dir.as_ref().map(RunDir::path), &halt);

    let mut guard = TerminalGuard::builder()
        .keyboard_enhancement(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        .panic_prefix(PANIC_PREFIX)
        .build()
        .context("cannot take the terminal")?;
    let input = Input::spawn(&waker).context("cannot read the terminal")?;

    let mut app = App::new(config, survey, state);
    app.base = base;
    if let Some(error) = state_error {
        app.log.warn(format!("nothing is remembered of this run: {error}"));
    }
    let mut errors = DrawErrors::new().give_up_after(GIVE_UP_AFTER);
    let (send, msgs): (Sender<Msg>, Receiver<Msg>) = mpsc::channel();
    let mut read: Instant = Instant::now();
    // the configuration changed under what was read: read again as soon as nothing else is
    let mut outdated: bool = false;

    thread::scope(|scope| {
        // what a sweep tells goes to the loop; nobody to tell when the loop has ended
        let tell = || {
            let (send, waker) = (send.clone(), waker.clone());
            move |event| {
                _ = send.send(Msg::Sweep(event));
                waker.wake();
            }
        };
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
                            let (tell, sweeper, config) = (tell(), &sweeper, app.config);
                            scope.spawn(move || sweeper.run(config, jobs, &tell));
                        }
                        Action::Sync(errand) => {
                            app.begin_sync(&errand);
                            let (tell, sweeper, config) = (tell(), &sweeper, app.config);
                            scope.spawn(move || sweeper.sync(config, &errand.projects, &errand.want, &tell));
                        }
                        Action::Clone(projects) => {
                            app.begin_clone(&projects);
                            // a clone may bring a host no column is there for yet
                            outdated = true;
                            let (tell, sweeper, config) = (tell(), &sweeper, app.config);
                            scope.spawn(move || sweeper.clone(config, &projects, &tell));
                        }
                        Action::Reconfigure => {
                            app.config = laid(base, state);
                            outdated = true;
                        }
                        Action::Look(look) => app.show(look.page()),
                        Action::Branches(project) => app.show_branches(project, branch::list(&project.path)),
                        Action::Switch(project, target) => {
                            app.switched(project, &target, branch::switch(&project.path, &target));
                            outdated = true;
                        }
                        Action::Prune(project, names, force) => {
                            let deleted = |name: String| {
                                let done: Result<()> = branch::delete(&project.path, &name, force);
                                (name, done)
                            };
                            app.pruned(project, names.into_iter().map(deleted).collect());
                            // the ones that are left, the cursor on the one checked out
                            app.show_branches(project, branch::list(&project.path));
                            outdated = true;
                        }
                        Action::Tags(project) => {
                            // what its remotes have of them is asked for at once
                            let asks = app.show_tags(project, tag::list(&project.path));
                            if !asks.is_empty() {
                                app.begin_sweep(&asks);
                                let (tell, sweeper, config) = (tell(), &sweeper, app.config);
                                scope.spawn(move || sweeper.run(config, asks, &tell));
                            }
                        }
                        Action::Edit(change) => {
                            let made: Result<()> = change.make(base).map(|new| {
                                // kept like the one laid over it: what is read while it is current points into it
                                base = Box::leak(Box::new(new));
                                app.base = base;
                                app.config = laid(base, state);
                                outdated = true;
                            });
                            // what is remembered of a project or a remote by its name goes with the name
                            let made: Result<()> = made.and_then(|()| remember(state, &change));
                            app.edited(&change, made);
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
            // while a fetch or a sync is under way its own readings are the news
            if (reread || outdated || read.elapsed() >= REREAD) && !app.reading && !app.sweeping {
                app.reading = true;
                outdated = false;
                let (send, waker, config) = (send.clone(), waker.clone(), app.config);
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
