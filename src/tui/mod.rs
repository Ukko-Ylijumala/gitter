// Copyright (c) 2026 Mikko Tanner. All rights reserved.
// SPDX-License-Identifier: GPL-3.0-or-later

/*!
The TUI: every project a row, every host a column, and where each stands
as of the last fetch. It reads the repositories on disk, again every now
and then and when asked, and asks no remote anything.
*/

pub mod app;
#[cfg(test)]
pub(crate) mod fake;
pub mod query;
pub mod view;

use anyhow::{Context, Result};
use crossterm::event::{Event, KeyboardEnhancementFlags};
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
    app::{Action, App},
    view::draw,
};
use crate::{config::Config, report::Survey};

/// The longest the loop waits before a frame: the ages shown move on.
const TICK: Duration = Duration::from_secs(1);
/// How often the repositories are looked at without being asked.
const REREAD: Duration = Duration::from_secs(30);
/// How many frames in a row may fail before the terminal is taken for gone.
const GIVE_UP_AFTER: u64 = 100;
static PANIC_PREFIX: &str = "gitter";

/// Runs the TUI over the projects of `config` until it is quit.
pub fn run(config: &Config) -> Result<()> {
    let survey = Survey::take(config, true);
    let waker = Waker::new();
    let stop = Arc::new(AtomicBool::new(false));
    // before the guard: a signal from here on cannot strand the terminal
    SignalHandler::builder()
        .on_signal({
            let (waker, stop) = (waker.clone(), stop.clone());
            move |_| {
                stop.store(true, Ordering::Release);
                waker.wake();
            }
        })
        .install()
        .context("cannot listen for signals")?;
    let mut guard = TerminalGuard::builder()
        .keyboard_enhancement(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        .panic_prefix(PANIC_PREFIX)
        .build()
        .context("cannot take the terminal")?;
    let input = Input::spawn(&waker).context("cannot read the terminal")?;

    let mut app = App::new(config, survey);
    let mut errors = DrawErrors::new().give_up_after(GIVE_UP_AFTER);
    let (send, surveys): (Sender<Survey>, Receiver<Survey>) = mpsc::channel();
    let mut read: Instant = Instant::now();

    thread::scope(|scope| {
        while !stop.load(Ordering::Acquire) {
            let now = SystemTime::now();
            let drawn = guard.term.draw(|frame| draw(frame, &mut app, now)).map(|_| ());
            if let Some(report) = errors.record(drawn).context("the terminal is gone")? {
                app.toast.show(report.level(), report.to_string());
            }

            let mut reread: bool = false;
            let mut event: Option<Event> = input.next(TICK);
            // every key that is waiting, then one frame for them all
            while let Some(next) = event {
                if let Event::Key(key) = next {
                    match app.key(key) {
                        Action::Quit => return Ok(()),
                        Action::Reread => reread = true,
                        Action::None => {}
                    }
                }
                event = input.try_next();
            }

            if let Some(survey) = surveys.try_iter().last() {
                app.replace(survey);
                read = Instant::now();
            }
            if (reread || read.elapsed() >= REREAD) && !app.reading {
                app.reading = true;
                let (send, waker) = (send.clone(), waker.clone());
                scope.spawn(move || {
                    // nobody to tell when the loop has ended
                    _ = send.send(Survey::take(config, true));
                    waker.wake();
                });
            }
        }
        Ok(())
    })
}
