//! Scripts, aliases, handlers and small helpers.

use std::sync::Arc;

use serde_json::{Value, json};

use super::{CmdError, CmdResult, Ctx};
use crate::app::{App, Target};
use crate::timers::{CancelError, Timer};

/// Seconds given to `sleep`, `trywait_msg` and `timer`, with a unit `s`,
/// `m`, `h` or `d` if wanted (`parse_duration`).
///
/// # Errors
///
/// Returns the message of Python's `float()` for text that is no number.
pub fn seconds(text: &str) -> Result<f64, CmdError> {
    crate::util::py::parse_duration(text, 's').map_err(CmdError::Failed)
}

/// What `asyncio.sleep` raises for NaN seconds.
pub const NAN_DELAY: &str = "Invalid delay: NaN (not a number)";

/// Waits like `asyncio.sleep(secs)`: zero or less only lets other tasks
/// run, infinity waits for good.
///
/// # Errors
///
/// [`NAN_DELAY`] for NaN.
pub async fn sleep_secs(secs: f64) -> Result<(), String> {
    if secs <= 0.0 {
        tokio::task::yield_now().await;
    } else if secs.is_nan() {
        return Err(NAN_DELAY.to_string());
    } else {
        tokio::time::sleep(crate::util::time::duration_from_secs(secs)).await;
    }
    Ok(())
}

/// `sleep <secs>`.
pub async fn sleep(c: &mut Ctx<'_>) -> CmdResult {
    let secs = seconds(c.arg(1)?)?;
    sleep_secs(secs).await.map_err(CmdError::Failed)?;
    Ok(1)
}

/// `wait_key`: waits for Enter.
pub async fn wait_key(c: &mut Ctx<'_>) -> CmdResult {
    let prompt = if c.json {
        String::new()
    } else {
        format!("Press Enter to continue ...{}", c.end)
    };
    c.flush_out();
    // Ctrl-C and Ctrl-D end the wait as Enter does, as in the reference
    let _ = crate::editor::read_line(&prompt).await;
    Ok(0)
}

/// `script [file]`.
pub async fn script(c: &mut Ctx<'_>) -> CmdResult {
    let (argnum, file) = if c.has(1) {
        (1, Some(c.arg(1)?.to_string()))
    } else {
        (0, crate::repeater::prompt_for_file().await)
    };
    let Some(file) = file else {
        return Err(CmdError::Cancelled);
    };
    // expanded as typed; process_script strips it afterwards
    let file = crate::paths::expand_user(&file).display().to_string();
    c.flush_out();
    let (app, json) = (c.app.clone(), c.json);
    let output = Box::pin(super::process_script(&app, &file, json, c.sink))
        .await
        .map_err(CmdError::Failed)?;
    c.emit(&output);
    Ok(argnum)
}

/// `alias [key [value]]`.
pub fn alias(c: &mut Ctx<'_>) -> CmdResult {
    if c.has(2) {
        let key = c.arg(1)?.to_string();
        let value = c.arg(2)?.to_string();
        let mut state = c.app.state();
        if value.is_empty() {
            state.remove_alias(&key);
        } else if crate::util::external::has_token(c.raw_arg(2)?) {
            log::error!("Cannot define an alias from an external value");
        } else if !crate::util::alnum::starts_alnum(&key) {
            // "@" and such a name would not be taken as the alias
            log::error!("Alias key must start with a letter or digit");
        } else {
            state.set_alias(&key, &value);
        }
        Ok(2)
    } else if c.has(1) {
        let key = c.arg(1)?.to_string();
        let value = c.app.state().alias(&key);
        match value {
            Some(value) => c.line(&value),
            None => log::error!("Alias not set"),
        }
        Ok(1)
    } else {
        let value = c.app.state().aliases_value();
        c.json_indent(&value);
        Ok(0)
    }
}

/// `aliases_load [file]`: loads aliases from a json object.
pub async fn aliases_load(c: &mut Ctx<'_>) -> CmdResult {
    let (argnum, file) = if c.has(1) {
        (1, Some(c.arg(1)?.to_string()))
    } else {
        (0, crate::repeater::prompt_for_file().await)
    };
    let Some(file) = file else {
        return Err(CmdError::Cancelled);
    };
    let Some(path) = crate::paths::resolve_existing(&file) else {
        log::error!("File not found {}", crate::util::py::strip(&file));
        return Ok(argnum);
    };
    // json.load(f): f.read() of the text, then json.loads
    let content = crate::util::py::read_text(&path, crate::util::py::TextRead::All)
        .map_err(|e| CmdError::Failed(e.message(&path.display().to_string())))?;
    let parsed = crate::util::json::py_loads(&crate::util::py::universal_newlines(&content))
        .map_err(CmdError::Failed)?;
    match parsed {
        Value::Object(map) if map.values().all(Value::is_string) => {
            let mut state = c.app.state();
            for (key, value) in map {
                state.set_alias(&key, value.as_str().unwrap_or_default());
            }
        }
        _ => log::error!("Malformed aliases file"),
    }
    Ok(argnum)
}

/// `handler_attach <rxlog|msgs|chan_data|telemetry> <cmd>`.
pub fn handler_attach(c: &mut Ctx<'_>) -> CmdResult {
    let kind = c.arg(1)?.to_string();
    let cmd = c.arg(2)?.to_string();
    // the program is started from the words as they came
    let raw = c.raw_arg(2)?.to_string();
    match c.app.handlers.attach(&kind, &cmd, &raw) {
        Ok(description) => {
            if c.json {
                c.json_line(&description);
            } else {
                let id = description.get("id").cloned().unwrap_or(Value::Null);
                c.line(&format!("New handler {id}"));
            }
        }
        Err(crate::handlers::AttachError::Logged(e)) => log::error!("{e}"),
        Err(crate::handlers::AttachError::Raised(e)) => return Err(CmdError::Failed(e)),
    }
    Ok(2)
}

/// The number of a handler or timer: `int(cmds[1])`, and the `KeyError`
/// of a number beyond what any has.
fn entry_number<T: TryFrom<i64>>(text: &str) -> Result<T, CmdError> {
    let number = crate::util::py::int(text, 10)
        .map_err(|e| CmdError::Failed(crate::util::py::int_text(text).unwrap_or(e)))?;
    T::try_from(number).map_err(|_| CmdError::Failed(number.to_string()))
}

/// `handler_detach <id>`.
pub async fn handler_detach(c: &mut Ctx<'_>) -> CmdResult {
    // int(cmds[1]) and the KeyError of an unknown number, as in the reference
    let id: u32 = entry_number(c.arg(1)?)?;
    match c.app.handlers.detach(id).await {
        Ok((description, cmd)) => {
            if c.json {
                c.json_line(&json!({"handler": description, "status": "detatched"}));
            } else {
                c.line(&format!("Successfully detached {id} of cmd {cmd}"));
            }
        }
        Err(e) => return Err(CmdError::Failed(e)),
    }
    Ok(1)
}

/// Where a timer's line runs (`-c<name>`): a contact, else `public`, `ch<n>`
/// or a channel name, as the reference looks them up. Reports a name that
/// nothing has, as [`App::contact_from_arg`] does one of several contacts.
async fn timer_target(app: &Arc<App>, name: &str) -> Result<Option<Target>, CmdError> {
    if let Some(contact) = app.contact_from_arg(name).await {
        return Ok(Some(Target::Contact(Box::new(contact))));
    }
    if app.is_ambiguous(name) {
        return Ok(None);
    }
    // mc.channels[n] once the channels are fetched, an IndexError beyond them
    let cached = app.state().channels.clone();
    if name == "public" {
        let name = match &cached {
            Some(channels) => channels.first().ok_or(CmdError::Params)?.name.clone(),
            None => name.to_string(),
        };
        return Ok(Some(Target::Channel { name, index: 0 }));
    }
    if let Some(number) = name
        .strip_prefix("ch")
        .filter(|n| super::channels::is_channel_number(n))
    {
        let index = crate::util::py::int(number, 10).unwrap_or(i64::MAX);
        let name = match &cached {
            Some(channels) => usize::try_from(index)
                .ok()
                .and_then(|i| channels.get(i))
                .ok_or(CmdError::Params)?
                .name
                .clone(),
            None => name.to_string(),
        };
        return Ok(Some(Target::Channel { name, index }));
    }
    let Some(channel) = app.channel_by_name(name).await else {
        log::error!("Unknown contact {name}");
        return Ok(None);
    };
    Ok(Some(Target::Channel {
        name: channel.name,
        index: i64::from(channel.index),
    }))
}

/// The count of `-n<count>`: digits as `str.isdigit()` takes them, for a
/// number above zero; `None` for anything else.
///
/// # Errors
///
/// The `ValueError` of `int()` for digits it does not read, like `²`, and
/// a number beyond 64 bits.
fn run_count(text: &str) -> Result<Option<u64>, CmdError> {
    if !crate::util::py::isdigit(text) {
        return Ok(None);
    }
    let number = crate::util::py::int(text, 10).map_err(CmdError::Failed)?;
    Ok(u64::try_from(number).ok().filter(|&n| n > 0))
}

/// `timer [-j] [-x] [-n<count>] [-c<contact>] [-s<scope>] [-u] [-f] <secs>
/// <line>`: runs the line every few seconds.
pub async fn timer(c: &mut Ctx<'_>) -> CmdResult {
    let mut argnum = 2;
    let mut contact = None;
    let mut scope = c.app.state().current_scope.clone().unwrap_or_default();
    let mut json = c.json;
    // None: runs until cancelled
    let mut count = None;
    let mut exec = false;
    let mut stream = false;
    // -f: the end after the last run is reported
    let mut fin = false;
    let mut valid = true;
    let mut pos = 1;
    while let Some(option) = super::next_option(&c.cmds[pos..])? {
        argnum += 1;
        if option.starts_with("-x") {
            exec = true;
        }
        if let Some(text) = option.strip_prefix("-n") {
            if let Some(number) = run_count(text)? {
                count = Some(number);
            } else {
                valid = false;
                log::error!(
                    "Invalid count {} for -n, expected a positive integer",
                    crate::util::json::py_repr(&Value::from(text))
                );
            }
        }
        if option.starts_with("-j") {
            json = true;
        }
        if let Some(name) = option.strip_prefix("-c") {
            if name == "~" || name == "/" {
                contact = None;
            } else if let Some(target) = timer_target(c.app, name).await? {
                contact = Some(target);
            } else {
                valid = false;
            }
        }
        if option.starts_with("-u") {
            stream = true;
        }
        if option.starts_with("-f") {
            fin = true;
        }
        if let Some(value) = option.strip_prefix("-s") {
            scope = value.to_string();
        }
        pos += 1;
    }
    if valid {
        let id = c.app.timers.next_id();
        let secs = seconds(c.arg(pos)?)?;
        // the line keeps its external values until it runs
        let cmd = c.raw_arg(pos + 1)?.to_string();
        let timer = Timer {
            id,
            secs,
            cmd,
            scope,
            contact,
            json,
            exec,
            stream,
            fin,
            count,
        };
        let text = if c.json {
            crate::timers::describe(c.app, &timer, timer.count)
        } else {
            format!("New timer {id}")
        };
        // shown before the timer can run, as the reference's task only
        // starts when the command is done
        c.line(&text);
        c.flush_out();
        c.app.timers.start(c.app, timer);
    }
    Ok(argnum)
}

/// `timer_cancel <n>`.
pub async fn timer_cancel(c: &mut Ctx<'_>) -> CmdResult {
    // int(cmds[1]), and the number as Python shows it, of any size
    let text = c.arg(1)?;
    let (id, shown) = match crate::util::py::int(text, 10) {
        Ok(number) => (u64::try_from(number).ok(), number.to_string()),
        Err(e) => match crate::util::py::int_text(text) {
            Some(big) => (None, big),
            None => return Err(CmdError::Failed(e)),
        },
    };
    let cancelled = match id {
        Some(id) => c.app.timers.cancel(id).await,
        None => Err(CancelError::Unknown),
    };
    match cancelled {
        Ok((timer, remaining)) => {
            if c.json {
                let text = format!(
                    "{{\"timer\": {}, \"status\": \"cancelled\"}}",
                    crate::timers::describe(c.app, &timer, remaining)
                );
                c.line(&text);
            } else {
                c.line(&format!("Cancelled timer {shown} of cmd {}", timer.cmd));
            }
            Ok(1)
        }
        Err(CancelError::Unknown) => {
            log::error!("No timer {shown} (unknown, cancelled or already finished)");
            // returned before the end of next_cmd, without its debug line
            c.early_return = true;
            Ok(1)
        }
        Err(CancelError::Ended(e)) => Err(CmdError::Failed(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_with_units() {
        assert_eq!(seconds("3").ok(), Some(3.0));
        assert_eq!(seconds(" 0.5 ").ok(), Some(0.5));
        assert_eq!(seconds("0.1m").ok(), Some(6.0));
        assert!(seconds("inf").is_ok_and(f64::is_infinite));
        assert!(
            matches!(seconds("x"), Err(CmdError::Failed(m)) if m == "could not convert string to float: 'x'")
        );
    }

    #[tokio::test]
    async fn sleeps_like_asyncio() {
        assert_eq!(sleep_secs(-1.0).await, Ok(()));
        assert_eq!(sleep_secs(0.0).await, Ok(()));
        assert_eq!(sleep_secs(f64::NAN).await, Err(NAN_DELAY.to_string()));
        assert_eq!(sleep_secs(0.001).await, Ok(()));
    }
}
