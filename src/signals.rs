//! Signals that end the program, or only the prompt it waits at.

use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use crate::util::lock;

/// Number of the signal Ctrl-C sends.
pub const INTERRUPT: u8 = 2;

/// The prompts [`interrupted_prompt`] waits for, the latest last.
static PROMPTS: Mutex<Vec<Arc<Notify>>> = Mutex::new(Vec::new());

/// Waits for a signal that ends the program and returns its number: Ctrl-C
/// or one of [`terminated`]. A Ctrl-C at a prompt goes to the prompt.
pub async fn ending() -> u8 {
    loop {
        tokio::select! {
            () = interrupted() => match lock(&PROMPTS).last() {
                Some(prompt) => prompt.notify_one(),
                None => return INTERRUPT,
            },
            number = terminated() => return number,
        }
    }
}

/// The settings of the terminal at the start of the program. A prompt that
/// still waits when the program ends, after a signal or in a timer's line,
/// would leave the terminal without echo and line editing.
#[cfg(unix)]
pub struct Terminal(Option<rustix::termios::Termios>);

#[cfg(unix)]
impl Terminal {
    /// Reads the settings; none without a terminal.
    pub fn save() -> Self {
        Self(rustix::termios::tcgetattr(std::io::stdin()).ok())
    }

    /// Sets them again when a prompt of this program is still waiting. In
    /// the background the terminal belongs to another program, and setting
    /// it would stop this one.
    pub fn restore(&self) {
        use rustix::termios::{OptionalActions, tcgetpgrp, tcsetattr};

        let stdin = std::io::stdin();
        if let Some(saved) = &self.0
            && crate::editor::has_terminal()
            && tcgetpgrp(&stdin).is_ok_and(|group| group == rustix::process::getpgrp())
        {
            let _ = tcsetattr(&stdin, OptionalActions::Now, saved);
            // rustyline has also switched bracketed paste on
            crate::output::write_stdout("\x1b[?2004l");
        }
    }
}

/// There is nothing to set here.
#[cfg(not(unix))]
pub struct Terminal;

#[cfg(not(unix))]
impl Terminal {
    pub const fn save() -> Self {
        Self
    }

    pub const fn restore(&self) {}
}

/// Waits for a Ctrl-C that comes as a signal, for a prompt that reads its
/// input without a terminal in raw mode; the program goes on after it, as
/// with the handler `prompt_toolkit` sets while it shows a prompt.
pub async fn interrupted_prompt() {
    struct Shown(Arc<Notify>);
    impl Drop for Shown {
        fn drop(&mut self) {
            lock(&PROMPTS).retain(|prompt| !Arc::ptr_eq(prompt, &self.0));
        }
    }
    let shown = Shown(Arc::default());
    lock(&PROMPTS).push(Arc::clone(&shown.0));
    shown.0.notified().await;
}

/// Waits for Ctrl-C.
#[cfg(unix)]
async fn interrupted() {
    received(tokio::signal::unix::SignalKind::interrupt()).await;
}

/// Waits for Ctrl-C.
#[cfg(not(unix))]
async fn interrupted() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Waits for SIGTERM (`kill`, `timeout`, a service that is stopped) or SIGHUP
/// (the terminal is gone) and returns its number. Without a handler they
/// would end the program before it closes its connection.
#[cfg(unix)]
pub async fn terminated() -> u8 {
    use tokio::signal::unix::SignalKind;

    tokio::select! {
        () = received(SignalKind::terminate()) => 15,
        () = received(SignalKind::hangup()) => 1,
    }
}

/// There are no such signals here.
#[cfg(not(unix))]
pub async fn terminated() -> u8 {
    std::future::pending().await
}

/// Waits for a signal; for ever when the program was started to ignore it.
#[cfg(unix)]
async fn received(kind: tokio::signal::unix::SignalKind) {
    if ignored() >> (kind.as_raw_value() - 1) & 1 == 0
        && let Ok(mut signal) = tokio::signal::unix::signal(kind)
    {
        signal.recv().await;
    } else {
        std::future::pending::<()>().await;
    }
}

/// The signals the program was started to ignore, signal 1 in the lowest
/// bit: `nohup` does that with SIGHUP, a shell without job control with
/// SIGINT for what it runs in the background. They stay ignored, as in
/// Python. Only Linux tells them in a file; elsewhere none are taken for
/// ignored.
#[cfg(unix)]
fn ignored() -> u64 {
    static IGNORED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *IGNORED.get_or_init(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| ignored_mask(&status))
            .unwrap_or(0)
    })
}

/// The mask of ignored signals in `/proc/self/status`.
#[cfg(unix)]
fn ignored_mask(status: &str) -> Option<u64> {
    let mask = status.lines().find_map(|l| l.strip_prefix("SigIgn:"))?;
    u64::from_str_radix(mask.trim(), 16).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn reads_the_ignored_signals() {
        let status = "Name:\tsh\nSigBlk:\t0000000000000000\nSigIgn:\t0000000000001001\n";
        assert_eq!(ignored_mask(status), Some(0x1001));
        assert_eq!(ignored_mask("Name:\tsh\n"), None);
        assert_eq!(ignored_mask("SigIgn:\tx\n"), None);
    }
}
