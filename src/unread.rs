//! Muted contacts and channels, the focus mode and the messages they hold
//! back (`mute`, `unmute`, `focus`, `unfocus` and `unread` of the
//! reference).
//!
//! A message from a contact or channel that is hidden, because it is muted
//! or because the focus mode shows only the current destination, is not
//! shown. It is appended to `~/.config/meshcore/<node>.unread/<key>.jsonl`,
//! the key being `ch<n>` for a channel and the first 12 hex digits of the
//! public key for a contact. Once the key is no longer hidden, the stored
//! messages are shown in the order they were sent and the file goes.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::app::{App, Target};
use crate::commands::{CmdError, CmdResult, Ctx};
use crate::util::external;
use crate::util::json::dumps;
use crate::util::py;

/// What is muted and what is held back.
#[derive(Debug, Default)]
pub struct Unread {
    /// Muted keys (`process_event_message.muted`).
    pub muted: BTreeSet<String>,
    /// Stored messages per key, in the order of the dict the reference
    /// keeps; `None` before the files were read.
    pub counts: Option<Vec<(String, usize)>>,
    /// Key of the current destination of the chat; the only one the focus
    /// mode shows (`process_event_message.current`).
    pub current: Option<String>,
}

/// A value as Python's `str()` writes it into an f-string.
#[must_use]
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) if n.is_f64() => crate::display::py_float(n.as_f64().unwrap_or(0.0)),
        Value::String(s) => s.clone(),
        other => crate::util::json::py_repr(other),
    }
}

/// The key of the contact or channel a message is from (`chat_key`): `ch`
/// and the channel number, else the first 12 characters of the sender's
/// key, `None` for neither.
#[must_use]
pub fn payload_key(payload: &Value) -> Option<String> {
    let map = payload.as_object()?;
    if map.contains_key("channel_idx") || map.contains_key("chan_nb") {
        let number = map
            .get("channel_idx")
            .or_else(|| map.get("chan_nb"))
            .unwrap_or(&Value::Null);
        return Some(format!("ch{}", py_str(number)));
    }
    let text = |key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let key: String = text("pubkey_prefix")
        .or_else(|| text("public_key"))
        .unwrap_or_default()
        .chars()
        .take(12)
        .collect();
    (!key.is_empty()).then_some(key)
}

/// The key of a destination of the chat (`chat_key` of a contact dict).
#[must_use]
pub fn target_key(target: Option<&Target>) -> Option<String> {
    match target? {
        Target::Channel { index, .. } => Some(format!("ch{index}")),
        Target::Contact(contact) => {
            let key: String = contact.public_key.to_string().chars().take(12).collect();
            (!key.is_empty()).then_some(key)
        }
    }
}

/// True when messages for this key are held back (`hidden`): not the
/// current destination, and muted or in focus mode.
#[must_use]
pub fn hidden(app: &App, key: Option<&str>) -> bool {
    let Some(key) = key else {
        return false;
    };
    let focus = app.settings().focus;
    let state = app.state();
    state.unread.current.as_deref() != Some(key) && (focus || state.unread.muted.contains(key))
}

/// Held while the files and the counts are read or changed. The event task
/// may hold back a message while a command reads or shows them, which the
/// reference's single thread never does.
static FILES: Mutex<()> = Mutex::new(());

/// The directory of the held back messages (`unread_dir`), with the slash
/// at the end that the reference's messages show.
fn unread_dir(app: &App) -> String {
    let mut dir = crate::paths::config_file(format!("{}.unread", app.self_name()))
        .display()
        .to_string();
    dir.push('/');
    dir
}

/// The entries of the directory as `os.listdir` gives them, nothing when
/// it is no directory.
fn list_dir(dir: &str) -> Result<Vec<(String, PathBuf)>, String> {
    if !std::path::Path::new(dir).is_dir() {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(dir).map_err(|e| py::os_error(&e, Some(dir)))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| py::os_error(&e, Some(dir)))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        names.push((name, entry.path()));
    }
    Ok(names)
}

/// The lines of a stored file as a loop over it gives them, with their
/// line ends.
fn read_lines(path: &std::path::Path, shown: &str) -> Result<Vec<String>, String> {
    let text = py::read_text(path, py::TextRead::Lines).map_err(|e| e.message(shown))?;
    Ok(py::universal_newlines(&text)
        .split_inclusive('\n')
        .map(str::to_string)
        .collect())
}

/// Reads the counts from the files, when they were not read yet or
/// `reload` asks for it (`unread_counts`): the lines that are not blank.
/// The caller holds [`FILES`].
fn load_counts(app: &App, reload: bool) -> Result<(), String> {
    if !reload && app.state().unread.counts.is_some() {
        return Ok(());
    }
    let dir = unread_dir(app);
    let mut counts: Vec<(String, usize)> = Vec::new();
    for (name, path) in list_dir(&dir)? {
        let Some(key) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let lines = read_lines(&path, &format!("{dir}{name}"))?;
        let count = lines.iter().filter(|l| !py::strip(l).is_empty()).count();
        set_count(&mut counts, key, count);
    }
    app.state().unread.counts = Some(counts);
    Ok(())
}

/// `counts[key] = count`: a new key goes to the end.
fn set_count(counts: &mut Vec<(String, usize)>, key: &str, count: usize) {
    match counts.iter_mut().find(|(k, _)| k == key) {
        Some(entry) => entry.1 = count,
        None => counts.push((key.to_string(), count)),
    }
}

/// Holds a message back: appends it to the file of its key.
///
/// # Errors
///
/// The text of the `OSError` or `UnicodeDecodeError` that the reference
/// raises, from reading the counts or writing the file.
fn store(app: &App, key: &str, payload: &Value) -> Result<(), String> {
    let _files = crate::util::lock(&FILES);
    // read before writing, so the new message is not counted twice
    load_counts(app, false)?;
    let dir = unread_dir(app);
    py::makedirs(&dir)?;
    let file = format!("{dir}{key}.jsonl");
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .map_err(|e| py::os_error(&e, Some(&file)))?;
    let line = format!("{}\n", dumps(payload));
    std::io::Write::write_all(&mut out, line.as_bytes()).map_err(|e| py::os_error(&e, None))?;
    let mut state = app.state();
    let counts = state.unread.counts.get_or_insert_with(Vec::new);
    let count = counts.iter().find(|(k, _)| k == key).map_or(0, |(_, n)| *n);
    set_count(counts, key, count + 1);
    Ok(())
}

/// Shows a received message, or holds it back when its key is hidden
/// (`process_event_message` for a message event).
///
/// # Errors
///
/// A message that could not be held back, as [`store`] says.
pub async fn process_event_message(
    app: &App,
    payload: &Value,
    json: bool,
    end: &str,
) -> Result<String, String> {
    let key = payload_key(payload);
    if hidden(app, key.as_deref()) {
        store(app, key.as_deref().unwrap_or_default(), payload)?;
        return Ok(String::new());
    }
    // sender names come from the contact list, which json leaves out
    if !json {
        let _ = app.mc.ensure_contacts(false).await;
    }
    Ok(crate::display::format_message(app, payload, json, end))
}

/// The type name Python gives a json value.
fn py_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Reads and removes the files whose key is no longer hidden; their
/// messages in the order of the files and lines.
fn take_unhidden(app: &App) -> Result<Vec<Value>, String> {
    let _files = crate::util::lock(&FILES);
    let dir = unread_dir(app);
    load_counts(app, false)?;
    let mut messages: Vec<Value> = Vec::new();
    for (name, path) in list_dir(&dir)? {
        let Some(key) = name.strip_suffix(".jsonl") else {
            continue;
        };
        if hidden(app, Some(key)) {
            continue;
        }
        let shown = format!("{dir}{name}");
        for line in read_lines(&path, &shown)? {
            // a file of an earlier version may still hold control characters
            let message = crate::util::json::py_loads(&line)?;
            messages.push(crate::util::controls::strip_value(message));
        }
        std::fs::remove_file(&path).map_err(|e| py::os_error(&e, Some(&shown)))?;
        if let Some(counts) = app.state().unread.counts.as_mut() {
            counts.retain(|(k, _)| k != key);
        }
    }
    Ok(messages)
}

/// Shows the stored messages whose key is no longer hidden and removes
/// their files (`flush_unread`). The messages of all such files are shown
/// together, by the time they were sent.
///
/// # Errors
///
/// The exception the reference raises for a file that cannot be read,
/// parsed or removed, or for a message that is no object.
pub async fn flush(app: &App, json: bool) -> Result<String, String> {
    let messages = take_unhidden(app)?;
    // msgs.sort(key=lambda m: m.get("sender_timestamp", 0)), stable
    let mut sorted = Vec::with_capacity(messages.len());
    for message in messages {
        let Value::Object(map) = &message else {
            return Err(format!(
                "'{}' object has no attribute 'get'",
                py_type(&message)
            ));
        };
        let time = match map.get("sender_timestamp") {
            None => 0.0,
            Some(Value::Bool(b)) => f64::from(u8::from(*b)),
            Some(other) => other.as_f64().unwrap_or(0.0),
        };
        sorted.push((time, message));
    }
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = String::new();
    for (_, message) in sorted {
        out.push_str(&process_event_message(app, &message, json, "\n").await?);
    }
    Ok(out)
}

/// The mark at the start of the prompt (`unread_indicator`): `F` in focus
/// mode, then the number of messages held back, as `[F/3]`, `[3]` or `[F]`.
#[must_use]
pub fn indicator(app: &App) -> String {
    let counts = app.state().unread.counts.clone().unwrap_or_default();
    let held: usize = counts
        .iter()
        .filter(|(key, _)| hidden(app, Some(key)))
        .map(|(_, n)| n)
        .sum();
    let mut mark = String::new();
    if app.settings().focus {
        mark.push('F');
        if held > 0 {
            mark.push('/');
        }
    }
    if held > 0 {
        mark.push_str(&held.to_string());
    }
    if mark.is_empty() {
        mark
    } else {
        format!("[{mark}]")
    }
}

/// The name of a contact or channel for a key, the key if none is known
/// (`chat_name`).
fn chat_name(app: &App, key: &str) -> String {
    if key.starts_with("ch") {
        let channels = app.state().channels.clone().unwrap_or_default();
        return channels
            .iter()
            .find(|c| format!("ch{}", c.index) == key)
            .map_or_else(|| key.to_string(), |c| c.name.clone());
    }
    app.contact_by_key_prefix(key)
        .map_or_else(|| key.to_string(), |c| c.name.clone())
}

/// The key for a contact or channel name, `public` or `ch<n>`
/// (`get_chat_key`); `None` when there is none.
async fn chat_key_for(app: &App, name: &str) -> Option<String> {
    if let Some(contact) = app.contact_from_arg(name).await {
        return target_key(Some(&Target::Contact(Box::new(contact))));
    }
    let name = external::expand(name);
    if name == "public" {
        return Some("ch0".to_string());
    }
    // re.fullmatch(r"ch\d+"): decimal digits of any script
    if name
        .strip_prefix("ch")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| py::decimal(c).is_some()))
    {
        return Some(name);
    }
    app.channel_by_name(&name)
        .await
        .map(|channel| format!("ch{}", channel.index))
}

/// Shows the held back messages that are no longer hidden after a command
/// changed what is hidden.
async fn flush_into(c: &mut Ctx<'_>) -> Result<(), CmdError> {
    let out = flush(c.app, c.json).await.map_err(CmdError::Failed)?;
    c.emit(&out);
    Ok(())
}

/// `mute [contact|channel]`: hides its messages; lists the muted ones
/// without an argument.
pub async fn mute(c: &mut Ctx<'_>, name: &str) -> CmdResult {
    if !c.has(1) {
        let _ = c.app.mc.ensure_contacts(false).await;
        c.app.channels(false).await;
        let muted = c.app.state().unread.muted.clone();
        let entries: Vec<(String, String)> = muted
            .into_iter()
            .map(|key| {
                let shown = chat_name(c.app, &key);
                (key, shown)
            })
            .collect();
        if c.json {
            let list: Vec<Value> = entries
                .iter()
                .map(|(key, shown)| json!({"key": key, "name": shown}))
                .collect();
            c.json_line(&Value::Array(list));
        } else if !entries.is_empty() {
            let lines: Vec<String> = entries
                .iter()
                .map(|(key, shown)| format!("{shown} ({key})"))
                .collect();
            c.line(&lines.join("\n"));
        }
        return Ok(0);
    }
    let target = c.arg(1)?.to_string();
    match chat_key_for(c.app, &target).await {
        None => log::error!("Unknown contact or channel for {name}"),
        Some(key) => {
            c.app.state().unread.muted.insert(key);
        }
    }
    Ok(1)
}

/// `unmute [contact|channel]`: shows its held back messages and stops
/// muting it; unmutes all without an argument.
pub async fn unmute(c: &mut Ctx<'_>, name: &str) -> CmdResult {
    if !c.has(1) {
        c.line("Unmuting all contacts");
        c.app.state().unread.muted.clear();
        flush_into(c).await?;
        return Ok(0);
    }
    let target = c.arg(1)?.to_string();
    match chat_key_for(c.app, &target).await {
        None => log::error!("Unknown contact or channel for {name}"),
        Some(key) => {
            c.app.state().unread.muted.remove(&key);
            flush_into(c).await?;
        }
    }
    Ok(1)
}

/// `focus`: only the messages of the current destination are shown.
/// Takes no argument.
pub fn focus(c: &mut Ctx<'_>) -> usize {
    if c.app.settings().focus && !c.json {
        c.line("Already focused");
    }
    c.app.settings().focus = true;
    0
}

/// `unfocus`: ends the focus mode.
pub async fn unfocus(c: &mut Ctx<'_>) -> CmdResult {
    c.app.settings().focus = false;
    flush_into(c).await?;
    Ok(0)
}

/// `set focus <on|off|1|0|toggle>`.
pub async fn set_focus(c: &mut Ctx<'_>, value: &str) -> Result<(), CmdError> {
    if value == "toggle" {
        let focus = {
            let mut settings = c.app.settings();
            settings.focus = !settings.focus;
            settings.focus
        };
        if c.json {
            c.json_line(&json!({ "focus": focus }));
        } else {
            c.line(&format!("focus: {}", if focus { "on" } else { "off" }));
        }
    } else {
        c.app.settings().focus = value == "on" || value == "1";
    }
    if !c.app.settings().focus {
        flush_into(c).await?;
    }
    Ok(())
}

/// `unread`: the hidden contacts and channels with the number of messages
/// held back for each, the most first.
pub async fn unread(c: &mut Ctx<'_>) -> CmdResult {
    let _ = c.app.mc.ensure_contacts(false).await;
    c.app.channels(false).await;
    // an explicit command reads the files again
    {
        let _files = crate::util::lock(&FILES);
        load_counts(c.app, true)
    }
    .map_err(CmdError::Failed)?;
    let counts = c.app.state().unread.counts.clone().unwrap_or_default();
    let focus = c.app.settings().focus;
    let keys: Vec<String> = if focus {
        // everything but the current destination is hidden: only those
        // with messages
        counts
            .iter()
            .filter(|(key, n)| *n > 0 && hidden(c.app, Some(key)))
            .map(|(key, _)| key.clone())
            .collect()
    } else {
        let mut keys = c.app.state().unread.muted.clone();
        keys.extend(
            counts
                .iter()
                .filter(|(key, _)| hidden(c.app, Some(key)))
                .map(|(key, _)| key.clone()),
        );
        keys.into_iter().collect()
    };
    let mut entries: Vec<(String, String, usize)> = keys
        .into_iter()
        .map(|key| {
            let shown = chat_name(c.app, &key);
            let n = counts
                .iter()
                .find(|(k, _)| *k == key)
                .map_or(0, |(_, n)| *n);
            (key, shown, n)
        })
        .collect();
    // sort(key=lambda e: (-e["unread"], e["name"].lower())), stable
    entries.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    if c.json {
        let list: Vec<Value> = entries
            .iter()
            .map(|(key, shown, n)| json!({"key": key, "name": shown, "unread": n}))
            .collect();
        c.json_line(&json!({"focus": focus, "unread": list}));
        return Ok(0);
    }
    let mut lines = Vec::new();
    if entries.is_empty() {
        if focus {
            lines.push("Focus mode".to_string());
            lines.push(" No unread messages".to_string());
        } else {
            lines.push("No muted recipient".to_string());
        }
    } else {
        lines.push(
            if focus {
                "Focus mode"
            } else {
                "Muted recipients"
            }
            .to_string(),
        );
        lines.extend(
            entries
                .iter()
                .map(|(key, shown, n)| format!(" {shown} ({key}): {n}")),
        );
    }
    c.line(&lines.join("\n"));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_messages() {
        assert_eq!(
            payload_key(&json!({"type": "CHAN", "channel_idx": 3})).as_deref(),
            Some("ch3")
        );
        assert_eq!(
            payload_key(&json!({"type": "PRIV", "pubkey_prefix": "0123456789abcdef"})).as_deref(),
            Some("0123456789ab")
        );
        assert_eq!(
            payload_key(&json!({"adv_name": "x", "type": 0, "chan_nb": -1})).as_deref(),
            Some("ch-1")
        );
        assert_eq!(
            payload_key(&json!({"channel_idx": null})).as_deref(),
            Some("chNone")
        );
        assert_eq!(payload_key(&json!({"pubkey_prefix": ""})), None);
        assert_eq!(payload_key(&json!({"text": "x"})), None);
    }
}
