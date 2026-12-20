//! Command lines repeated every few seconds (`timer`, `timer_cancel`,
//! `timers`).
//!
//! Each timer runs in a task of its own on the thread of the commands (a
//! `LocalSet`), like the reference's asyncio task: from the command line
//! while a command waits (`sleep`, `wk`, an answer of the device), in the
//! chat while the prompt waits for input. The chat holds [`App::cmd_lock`]
//! while it runs a line and a timer while its line runs, so the two take
//! turns; a `sleep` in the chat holds the timers up.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::app::{App, Target};
use crate::interactive::{Nav, process_redirected_line};
use crate::output::Sink;
use crate::util::json::{dumps, py_float_repr};

tokio::task_local! {
    /// The timer whose line runs in this task.
    static CURRENT: u64;
}

/// What a timer runs, and how.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // independent flags, as in the reference's dict
pub struct Timer {
    /// Its number (`timer_cancel <n>`).
    pub id: u64,
    /// Seconds between two runs.
    pub secs: f64,
    /// The line it runs, as typed in the chat.
    pub cmd: String,
    /// The scope the line runs in.
    pub scope: String,
    /// Where the line runs (`-c`), `None` at the root.
    pub contact: Option<Target>,
    /// Json output for the line (`-j`).
    pub json: bool,
    /// The first run comes at once instead of after the first wait (`-x`).
    pub exec: bool,
    /// What a process the line pipes to writes goes to the terminal at
    /// once (`-u`); without it, the process's output is printed when the
    /// process is done, above the prompt.
    pub stream: bool,
    /// The end after the last run is reported (`-f`, with `-n`).
    pub fin: bool,
    /// How many times the line runs (`-n`); `None` until it is cancelled.
    pub count: Option<u64>,
}

/// How a running timer is told to end, and its runs left.
#[derive(Debug)]
struct Control {
    /// Ends the timer at once, also in the middle of its line.
    cancelled: watch::Sender<bool>,
    /// Ends the timer after the line that runs now (it cancelled itself).
    last_run: AtomicBool,
    /// The runs left of a timer with a count (`timer["remaining"]`).
    remaining: Mutex<Option<u64>>,
}

impl Control {
    fn remaining(&self) -> Option<u64> {
        *crate::util::lock(&self.remaining)
    }

    /// Counts a run; true when it was the last one.
    fn count_run(&self) -> bool {
        let mut remaining = crate::util::lock(&self.remaining);
        match remaining.as_mut() {
            Some(left) => {
                *left = left.saturating_sub(1);
                *left == 0
            }
            None => false,
        }
    }
}

/// A started timer.
struct Running {
    timer: Timer,
    control: Arc<Control>,
    task: JoinHandle<Result<(), String>>,
}

#[derive(Default)]
struct Inner {
    last_id: u64,
    running: BTreeMap<u64, Running>,
    /// Tasks of timers cancelled at the end of the chat, which may still
    /// go back to the scope there was.
    ending: Vec<JoinHandle<Result<(), String>>>,
}

/// Why `timer_cancel` failed.
#[derive(Debug, PartialEq, Eq)]
pub enum CancelError {
    /// No such timer: never started, cancelled or done with its runs.
    Unknown,
    /// The timer had ended with this error before, which waiting for its
    /// task raises in the reference.
    Ended(String),
}

/// All timers (`TIMERS`).
#[derive(Default)]
pub struct Timers {
    inner: Mutex<Inner>,
}

impl Timers {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        crate::util::lock(&self.inner)
    }

    /// The number for a new timer (`LAST_TIMER_ID`); it is used up even
    /// when the timer then fails to start, as in the reference.
    pub fn next_id(&self) -> u64 {
        let mut inner = self.lock();
        inner.last_id += 1;
        inner.last_id
    }

    /// Starts a timer.
    pub fn start(&self, app: &Arc<App>, timer: Timer) {
        let control = Arc::new(Control {
            cancelled: watch::Sender::new(false),
            last_run: AtomicBool::new(false),
            remaining: Mutex::new(timer.count),
        });
        let task =
            tokio::task::spawn_local(run(Arc::clone(app), timer.clone(), Arc::clone(&control)));
        self.lock().running.insert(
            timer.id,
            Running {
                timer,
                control,
                task,
            },
        );
    }

    /// Ends a timer (`timer_cancel`) and waits until its task is done; a
    /// timer that cancels itself ends after the line that does it. Gives
    /// the timer and its runs left.
    ///
    /// # Errors
    ///
    /// [`CancelError::Unknown`] for a number no timer has, and the error a
    /// timer ended with before.
    pub async fn cancel(&self, id: u64) -> Result<(Timer, Option<u64>), CancelError> {
        let Running {
            timer,
            control,
            task,
        } = self
            .lock()
            .running
            .remove(&id)
            .ok_or(CancelError::Unknown)?;
        if CURRENT.try_with(|current| *current == id).unwrap_or(false) {
            control.last_run.store(true, Ordering::SeqCst);
            return Ok((timer, control.remaining()));
        }
        control.cancelled.send_replace(true);
        match task.await {
            Ok(Err(e)) => Err(CancelError::Ended(e)),
            _ => Ok((timer, control.remaining())),
        }
    }

    /// Takes a timer off the list after its last run.
    fn finish(&self, id: u64) {
        self.lock().running.remove(&id);
    }

    /// Ends all timers without waiting for them (the end of the chat);
    /// [`Timers::end_all`] waits for their tasks.
    pub fn cancel_all(&self) {
        let mut inner = self.lock();
        let running = std::mem::take(&mut inner.running);
        for timer in running.into_values() {
            timer.control.cancelled.send_replace(true);
            inner.ending.push(timer.task);
        }
    }

    /// Ends all timers and waits until their tasks are done (the end of
    /// the program, where `asyncio.run` cancels the tasks and runs them to
    /// their end): one in the middle of its line still goes back to the
    /// scope there was. The tasks only run while this is awaited in the
    /// commands' `LocalSet`.
    pub async fn end_all(&self) {
        self.cancel_all();
        let ending = std::mem::take(&mut self.lock().ending);
        for task in ending {
            let _ = task.await;
        }
    }

    /// Stops all timers at once.
    pub fn abort_all(&self) {
        let mut inner = self.lock();
        let running = std::mem::take(&mut inner.running);
        for timer in running.into_values() {
            timer.task.abort();
        }
        for task in inner.ending.drain(..) {
            task.abort();
        }
    }

    /// The timers as json text (`json.dumps(TIMERS)`).
    #[must_use]
    pub fn list(&self, app: &App) -> String {
        let timers: Vec<(Timer, Option<u64>)> = self
            .lock()
            .running
            .values()
            .map(|r| (r.timer.clone(), r.control.remaining()))
            .collect();
        let entries: Vec<String> = timers
            .iter()
            .map(|(timer, remaining)| {
                // shown with its external values in place, unlike the
                // other descriptions
                let shown = Timer {
                    cmd: crate::util::external::expand(&timer.cmd),
                    ..timer.clone()
                };
                format!(
                    "{}: {}",
                    dumps(&Value::from(timer.id.to_string())),
                    describe(app, &shown, *remaining)
                )
            })
            .collect();
        format!("{{{}}}", entries.join(", "))
    }
}

/// A timer as the reference dumps its dict, without the asyncio task: the
/// seconds as Python's float, also `NaN` and `Infinity`, which a json
/// value cannot hold, and the runs left as given.
#[must_use]
pub fn describe(app: &App, timer: &Timer, remaining: Option<u64>) -> String {
    let contact = match &timer.contact {
        None => Value::Null,
        Some(Target::Contact(contact)) => app.contact_value(contact),
        Some(Target::Channel { name, index }) => {
            json!({"adv_name": name, "type": 0, "chan_nb": index})
        }
    };
    format!(
        "{{\"id\": {}, \"secs\": {}, \"cmd\": {}, \"scope\": {}, \"contact\": {}, \"json\": {}, \
         \"exec\": {}, \"stream\": {}, \"fin\": {}, \"count\": {}, \"remaining\": {}}}",
        timer.id,
        py_float_repr(timer.secs),
        dumps(&Value::from(timer.cmd.as_str())),
        dumps(&Value::from(timer.scope.as_str())),
        dumps(&contact),
        timer.json,
        timer.exec,
        timer.stream,
        timer.fin,
        dumps(&Value::from(timer.count)),
        dumps(&Value::from(remaining))
    )
}

/// Waits until the timer is cancelled.
async fn cancelled(control: &Control) {
    let mut receiver = control.cancelled.subscribe();
    let _ = receiver.wait_for(|cancelled| *cancelled).await;
}

/// The task of a timer (`run_timer`): waits, then runs the line in the
/// timer's scope and goes back to the scope there was; with a count it
/// ends after the last run.
async fn run(app: Arc<App>, timer: Timer, control: Arc<Control>) -> Result<(), String> {
    // -x: the first run without the wait
    let mut wait = !timer.exec;
    loop {
        if wait {
            tokio::select! {
                biased;
                () = cancelled(&control) => return Ok(()),
                slept = crate::commands::sleep_secs(timer.secs) => slept?,
            }
        }
        wait = true;
        let lock = tokio::select! {
            biased;
            () = cancelled(&control) => return Ok(()),
            lock = app.cmd_lock.lock() => lock,
        };
        let base = app.state().current_scope.clone().unwrap_or_default();
        let switch = timer.scope != base;
        let line = async {
            if switch {
                app.set_scope(Some(&timer.scope)).await;
            }
            let nav = Nav {
                contact: timer.contact.clone(),
                scope: Some(timer.scope.clone()),
                prev_contact: None,
                prev_scope: Some(base.clone()),
            };
            let mut sink = Sink::Stdout;
            Box::pin(process_redirected_line(
                &app,
                &timer.cmd,
                nav,
                timer.json,
                &mut sink,
                "\n",
                timer.stream,
            ))
            .await
        };
        let result = tokio::select! {
            biased;
            () = cancelled(&control) => None,
            result = CURRENT.scope(timer.id, line) => Some(result),
        };
        // reported before the scope goes back, as except comes before finally
        if let Some(Err(raised)) = &result {
            log::error!("Timer {}: {}", timer.id, raised.message());
        }
        if switch {
            app.set_scope(Some(&base)).await;
        }
        drop(lock);
        if result.is_none() || control.last_run.load(Ordering::SeqCst) {
            return Ok(());
        }
        // -n: the run counts, and the timer is gone after the last one
        if control.count_run() {
            app.timers.finish(timer.id);
            if timer.fin {
                crate::output::println(&format!("Timer {} finished", timer.id));
            }
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(count: Option<u64>) -> Control {
        Control {
            cancelled: watch::Sender::new(false),
            last_run: AtomicBool::new(false),
            remaining: Mutex::new(count),
        }
    }

    #[test]
    fn counts_runs_down() {
        let three = control(Some(3));
        assert!(!three.count_run());
        assert_eq!(three.remaining(), Some(2));
        assert!(!three.count_run());
        assert!(three.count_run());
        assert_eq!(three.remaining(), Some(0));
        let endless = control(None);
        assert!(!endless.count_run());
        assert_eq!(endless.remaining(), None);
    }
}
