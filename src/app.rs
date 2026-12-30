//! Application state shared by commands, event handlers and the chat mode.
//!
//! The reference keeps its settings in function attributes and globals
//! (`process_event_message.color`, `msg_ack.max_attempts`, `ALIASES` ...).
//! Here they live in [`Settings`] and [`State`] inside [`App`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use meshcore::{Contact, MeshCore, PublicKey};
use serde::Serialize;
use serde_json::Value;

use crate::handlers::Handlers;
use crate::paths;
use crate::timers::Timers;
use crate::util::controls;

/// Converts a library value into the payload dict the reference prints,
/// without the control characters a radio may have sent in it: every event
/// is cleaned before anything sees it (`strip_received_controls`).
pub fn to_value<T: Serialize + ?Sized>(value: &T) -> Value {
    controls::strip_value(serde_json::to_value(value).unwrap_or(Value::Null))
}

/// A contact of the library without control characters in its name. Written
/// back to the device, it has the clean name there too, as in the reference.
fn cleaned(mut contact: Contact) -> Contact {
    contact.name = controls::strip(&contact.name, true);
    contact
}

/// The contacts `arg` can mean (`contact_matches`): the one whose key starts
/// with it, or those with that name. More than one makes it ambiguous.
fn contact_matches(contacts: &[Contact], arg: &str) -> Vec<Contact> {
    let is_key = !arg.is_empty() && arg.chars().all(|c| c.is_ascii_hexdigit());
    let prefix = arg.to_ascii_lowercase();
    let has_key = |c: &&Contact| is_key && c.public_key.to_string().starts_with(&prefix);
    let by_key = contacts.iter().find(has_key);
    // as many characters as the lists show are taken as a key
    if let Some(contact) = by_key
        && arg.len() >= 12
    {
        return vec![contact.clone()];
    }
    let name = arg.to_lowercase();
    let mut matches: Vec<Contact> = contacts
        .iter()
        .filter(|c| c.name.to_lowercase() == name)
        .cloned()
        .collect();
    if matches.is_empty() {
        matches.extend(by_key.cloned());
    } else {
        // a name that is also the start of someone else's key
        for contact in contacts.iter().filter(has_key) {
            if !matches.contains(contact) {
                matches.push(contact.clone());
            }
        }
    }
    matches
}

/// String field of a payload dict (empty when missing).
#[must_use]
pub fn vstr(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Integer field of a payload dict (0 when missing, floats truncated like
/// Python's `int()`).
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn vint(v: &Value, key: &str) -> i64 {
    v.get(key)
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

/// Float field of a payload dict (0.0 when missing).
#[must_use]
pub fn vf64(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// How often a channel slot is asked for again after an error.
const CHANNEL_RETRIES: u32 = 5;

/// The wait before that.
const CHANNEL_RETRY_WAIT: Duration = Duration::from_millis(200);

/// Settings changeable with `set` (display and behaviour).
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // independent on/off switches of the reference
pub struct Settings {
    /// Show SNR in received messages (`print_snr`).
    pub print_snr: bool,
    /// Show the scope of received channel messages (`print_scope`).
    pub print_scope: bool,
    /// Only the messages of the chat's destination are shown, the others
    /// held back (`focus`).
    pub focus: bool,
    /// ANSI colors (`color`, `-c`).
    pub color: bool,
    /// Show received channel data (`display_channel_data`).
    pub display_channel_data: bool,
    /// Timestamp display: "", "on", "off" or a strftime pattern.
    pub timestamp: String,
    /// Dump RX log packets as json (`json_log_rx`).
    pub json_log_rx: bool,
    /// Show repeats of channel messages (`channel_echoes`).
    pub channel_echoes: bool,
    /// Show repeats of adverts (`advert_echoes`).
    pub advert_echoes: bool,
    /// Also echo channels that cannot be decoded (`echo_unk_chans`).
    pub echo_unk_chans: bool,
    /// Show received adverts (`print_adverts`).
    pub print_adverts: bool,
    /// Show path updates (`print_path_updates`).
    pub print_path_updates: bool,
    /// Show new pending contacts (`print_new_contacts`).
    pub print_new_contacts: bool,
    /// Show incoming messages as json (`json_msgs`, `-j`).
    pub json_msgs: bool,
    /// Plain prompt without inversion (`classic_prompt`, `-C`).
    pub classic: bool,
    /// Arrow at the end of the prompt (`arrow_head`).
    pub arrow_head: String,
    /// Start of the slash between node and contact (`slash_start`).
    pub slash_start: String,
    /// End of the slash (`slash_end`).
    pub slash_end: String,
    /// Invert the slash colors (`invert_slash`).
    pub invert_slash: bool,
    /// Default output format of `lc`.
    pub lc_output_format: String,
    /// Default sort order of `lc`.
    pub lc_sort_order: String,
    /// Attempts when sending chat messages (`max_attempts`). The counts
    /// are kept as given, negative or large, as the reference keeps them.
    pub max_attempts: i64,
    /// Attempt after which the message goes flood (`flood_after`).
    pub flood_after: i64,
    /// Attempts in flood mode (`max_flood_attempts`).
    pub max_flood_attempts: i64,
}

impl Default for Settings {
    fn default() -> Self {
        let classic = cfg!(any(target_os = "macos", target_os = "windows"));
        Self {
            print_snr: false,
            print_scope: false,
            focus: false,
            color: true,
            display_channel_data: true,
            timestamp: String::new(),
            json_log_rx: false,
            channel_echoes: false,
            advert_echoes: false,
            echo_unk_chans: false,
            print_adverts: false,
            print_path_updates: false,
            print_new_contacts: false,
            json_msgs: false,
            classic,
            arrow_head: "\u{e0b0}".to_string(),
            slash_start: crate::util::ansi::GRAY_BACK.to_string(),
            slash_end: format!("\u{e0ba}{}", crate::util::ansi::RESET_BACK),
            invert_slash: false,
            lc_output_format: "tkah".to_string(),
            lc_sort_order: String::new(),
            max_attempts: 3,
            flood_after: 2,
            max_flood_attempts: 1,
        }
    }
}

/// A chat destination: a contact or a channel (`{"type": 0, "chan_nb": n}`).
#[derive(Debug, Clone)]
pub enum Target {
    /// A contact of the device.
    Contact(Box<Contact>),
    /// A channel slot.
    Channel {
        /// Channel name as shown on the prompt.
        name: String,
        /// Channel slot (`chan_nb`); negative after `to ch-<n>`, which the
        /// reference counts from the end of the channel list, and then no
        /// message can be sent to it.
        index: i64,
    },
}

impl Target {
    /// The displayed name (`adv_name`).
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Self::Contact(c) => c.name.clone(),
            Self::Channel { name, .. } => name.clone(),
        }
    }

    /// The type number of the reference (0 for channels).
    #[must_use]
    pub fn kind(&self) -> u8 {
        match self {
            Self::Contact(c) => contact_type(c),
            Self::Channel { .. } => 0,
        }
    }

    /// The contact, if this is one.
    #[must_use]
    pub fn contact(&self) -> Option<&Contact> {
        match self {
            Self::Contact(c) => Some(c),
            Self::Channel { .. } => None,
        }
    }
}

/// Type number of a contact (1 client, 2 repeater, 3 room, 4 sensor).
#[must_use]
pub fn contact_type(contact: &Contact) -> u8 {
    u8::try_from(vint(&to_value(contact), "type")).unwrap_or(0)
}

/// A channel slot as returned by `get_channel`, with the secret in hex.
#[derive(Debug, Clone)]
pub struct ChannelEntry {
    /// Slot number.
    pub index: u8,
    /// Channel name, empty for unused slots.
    pub name: String,
    /// The payload dict printed by `get_channel(s)`.
    pub value: Value,
}

impl ChannelEntry {
    /// Builds an entry from a channel info payload.
    #[must_use]
    pub fn from_value(value: Value) -> Self {
        let index = u8::try_from(vint(&value, "channel_idx")).unwrap_or(0);
        let name = vstr(&value, "channel_name");
        Self { index, name, value }
    }
}

/// Session state that is not a user setting.
#[derive(Debug, Default)]
pub struct State {
    /// Sender of the last displayed message (`process_event_message.last_node`).
    pub last_node: Option<Target>,
    /// Aliases in definition order.
    pub aliases: Vec<(String, String)>,
    /// Nodes found by the last `node_discover` that are not contacts.
    pub discovered: Vec<Value>,
    /// Per contact timeouts in seconds, keyed by public key (`contact_timeout`).
    pub timeouts: HashMap<String, f64>,
    /// Per channel scopes from `~/.config/meshcore/scopes`.
    pub scopes: HashMap<String, String>,
    /// True once the device reported that it has no scopes.
    pub no_scope: bool,
    /// Scope currently set on the device (`None` before the first one and
    /// after a reset to the reference's `None`).
    pub current_scope: Option<String>,
    /// Channel slots, fetched on first use.
    pub channels: Option<Vec<ChannelEntry>>,
    /// Message log file (`<name>.msgs`).
    pub message_log: Option<PathBuf>,
    /// Names of the device's custom variables (for completion).
    pub custom_vars: Vec<String>,
    /// Muted contacts and channels and the messages held back for them.
    pub unread: crate::unread::Unread,
}

impl State {
    /// Sets or replaces an alias, keeping its position.
    pub fn set_alias(&mut self, key: &str, value: &str) {
        if let Some(entry) = self.aliases.iter_mut().find(|(k, _)| k == key) {
            entry.1 = value.to_string();
        } else {
            self.aliases.push((key.to_string(), value.to_string()));
        }
    }

    /// Looks up an alias.
    #[must_use]
    pub fn alias(&self, key: &str) -> Option<String> {
        self.aliases
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    /// Removes an alias.
    pub fn remove_alias(&mut self, key: &str) {
        self.aliases.retain(|(k, _)| k != key);
    }

    /// Aliases as a json object in definition order.
    #[must_use]
    pub fn aliases_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        for (k, v) in &self.aliases {
            map.insert(k.clone(), Value::String(v.clone()));
        }
        Value::Object(map)
    }
}

/// Reads `~/.config/meshcore/scopes` (`<channel> <scope>` per line).
fn load_scopes() -> HashMap<String, String> {
    let mut scopes = HashMap::new();
    let path = paths::scopes_file();
    if !path.exists() {
        return scopes;
    }
    let content = match crate::util::py::read_text(&path, crate::util::py::TextRead::Lines) {
        Ok(content) => content,
        // the reference fails with these errors at startup
        Err(e) => {
            log::error!(
                "while reading scope file {}: {} ... proceeding",
                path.display(),
                e.message(&path.display().to_string())
            );
            return scopes;
        }
    };
    for line in crate::util::py::lines(&content) {
        let line = crate::util::py::strip(line);
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let parts: Vec<&str> = crate::util::py::split(line).collect();
        if let [channel, scope] = parts.as_slice() {
            scopes.insert((*channel).to_string(), (*scope).to_string());
        } else {
            // the ValueError of `channel, scope = line.split()`
            let problem = if parts.len() < 2 {
                "not enough"
            } else {
                "too many"
            };
            log::error!(
                "while reading scope file {}: {problem} values to unpack (expected 2, got {}) ... proceeding",
                path.display(),
                parts.len()
            );
        }
    }
    scopes
}

/// Everything a command needs.
pub struct App {
    /// The device connection.
    pub mc: MeshCore,
    settings: Mutex<Settings>,
    state: Mutex<State>,
    /// Attached handler processes.
    pub handlers: Handlers,
    /// Command lines repeated by `timer`.
    pub timers: Timers,
    /// Held while the chat runs a line and while a timer runs its line
    /// (`CMD_LOCK`), so that the two take turns.
    pub cmd_lock: tokio::sync::Mutex<()>,
    /// Incoming messages are displayed (`msgs_subscribe` or chat mode).
    pub msgs_subscribed: AtomicBool,
    /// Counts the messages the event task has shown, so that a command can
    /// wait until the messages it fetched are on screen.
    pub messages_shown: tokio::sync::watch::Sender<u64>,
    /// The companion understands `cli` commands (protocol 14 and later).
    pub has_cli_cmd: AtomicBool,
    /// Ctrl-C at a prompt that cannot report it itself (`login` in the
    /// chat), Python's `KeyboardInterrupt`: the command handler around it
    /// reports "Cancelled", or else the chat ends.
    pub interrupted: AtomicBool,
    /// Set by a login that worked: the chat clears it before its `login`
    /// and stores the password only if it is set after it.
    pub logged_in: AtomicBool,
    /// How many scripts are running, one inside the other.
    pub script_depth: AtomicUsize,
}

impl App {
    /// Creates the application state for a connected device.
    #[must_use]
    pub fn new(mc: MeshCore, settings: Settings) -> Self {
        let state = State {
            scopes: load_scopes(),
            ..State::default()
        };
        Self {
            mc,
            settings: Mutex::new(settings),
            state: Mutex::new(state),
            handlers: Handlers::default(),
            timers: Timers::default(),
            cmd_lock: tokio::sync::Mutex::new(()),
            msgs_subscribed: AtomicBool::new(false),
            messages_shown: tokio::sync::watch::Sender::new(0),
            has_cli_cmd: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            logged_in: AtomicBool::new(false),
            script_depth: AtomicUsize::new(0),
        }
    }

    /// Locks the settings.
    pub fn settings(&self) -> MutexGuard<'_, Settings> {
        crate::util::lock(&self.settings)
    }

    /// Locks the session state.
    pub fn state(&self) -> MutexGuard<'_, State> {
        crate::util::lock(&self.state)
    }

    /// True when the device has a `cli` command.
    #[must_use]
    pub fn has_cli(&self) -> bool {
        self.has_cli_cmd.load(Ordering::Relaxed)
    }

    /// Name of the connected node.
    #[must_use]
    pub fn self_name(&self) -> String {
        self.mc
            .self_info()
            .map(|i| vstr(&to_value(&i), "name"))
            .unwrap_or_default()
    }

    /// The node's own info as payload dict.
    #[must_use]
    pub fn self_info_value(&self) -> Value {
        self.mc.self_info().map_or(Value::Null, |i| to_value(&i))
    }

    /// The device's contacts, their names without control characters.
    #[must_use]
    pub fn contacts(&self) -> Vec<Contact> {
        self.mc.contacts().into_iter().map(cleaned).collect()
    }

    /// The contact with this key.
    #[must_use]
    pub fn contact(&self, key: &PublicKey) -> Option<Contact> {
        self.mc.contact(key).map(cleaned)
    }

    /// The first contact whose key starts with `prefix`.
    #[must_use]
    pub fn contact_by_key_prefix(&self, prefix: &str) -> Option<Contact> {
        self.mc.get_contact_by_key_prefix(prefix).map(cleaned)
    }

    /// The contacts waiting to be added.
    #[must_use]
    pub fn pending_contacts(&self) -> Vec<Contact> {
        self.mc
            .pending_contacts()
            .into_iter()
            .map(cleaned)
            .collect()
    }

    /// Takes a contact out of the ones waiting to be added.
    #[must_use]
    pub fn pop_pending_contact(&self, key: &PublicKey) -> Option<Contact> {
        self.mc.pop_pending_contact(key).map(cleaned)
    }

    /// Finds a contact by key prefix or name (`get_contact_from_arg`), an
    /// external value in `arg` put back first. Several that fit are
    /// reported, and none of them is taken.
    pub async fn contact_from_arg(&self, arg: &str) -> Option<Contact> {
        let arg = &crate::util::external::expand(arg);
        let _ = self.mc.ensure_contacts(false).await;
        let mut matches = contact_matches(&self.contacts(), arg);
        if matches.len() > 1 {
            let found: Vec<String> = matches
                .iter()
                .map(|c| {
                    let key: String = c.public_key.to_string().chars().take(12).collect();
                    format!("{} [{key}]", crate::util::json::py_repr_str(&c.name))
                })
                .collect();
            log::error!(
                "'{arg}' matches several contacts, use the key instead : {}",
                found.join(", ")
            );
            return None;
        }
        matches.pop()
    }

    /// Whether several contacts fit `arg` (`is_ambiguous`), so that
    /// [`contact_from_arg`](Self::contact_from_arg) took none.
    #[must_use]
    pub fn is_ambiguous(&self, arg: &str) -> bool {
        contact_matches(&self.contacts(), &crate::util::external::expand(arg)).len() > 1
    }

    /// A contact as the reference prints it: its payload dict, which also
    /// holds the timeout `contact_timeout` stored in it.
    #[must_use]
    pub fn contact_value(&self, contact: &Contact) -> Value {
        let mut value = to_value(contact);
        if let Some(timeout) = self
            .state()
            .timeouts
            .get(&contact.public_key.to_string())
            .copied()
            && let Value::Object(map) = &mut value
        {
            map.insert("timeout".into(), Value::from(timeout));
        }
        value
    }

    /// Timeout set with `contact_timeout` (None = suggested timeout). As in
    /// `meshcore_py`, 0 stands for the suggested timeout, and a negative or
    /// NaN value for none at all: the wait for the answer ends at once.
    #[must_use]
    pub fn timeout_for(&self, key: &PublicKey) -> Option<Duration> {
        self.state()
            .timeouts
            .get(&key.to_string())
            .copied()
            .filter(|t| *t != 0.0)
            .map(crate::util::time::duration_from_secs)
    }

    /// Request options honouring the contact's timeout.
    #[must_use]
    pub fn request_options(&self, key: &PublicKey) -> meshcore::RequestOptions {
        meshcore::RequestOptions {
            timeout: self.timeout_for(key),
            ..meshcore::RequestOptions::default()
        }
    }

    /// Returns the channel slots, fetching them on first use.
    pub async fn channels(&self, anim: bool) -> Vec<ChannelEntry> {
        if let Some(channels) = self.state().channels.clone() {
            return channels;
        }
        if anim {
            crate::output::print("Fetching channels ");
        }
        let mut channels = Vec::new();
        'slots: for idx in 0..=u8::MAX {
            let mut failures = 0;
            let info = loop {
                match self.mc.get_channel(idx).await {
                    Ok(info) => break info,
                    // "not found" or "unsupported" is the end of the list,
                    // anything else a stray error of another command
                    Err(meshcore::Error::Device(code)) if matches!(code.code(), 1 | 2) => {
                        break 'slots;
                    }
                    Err(e) => {
                        failures += 1;
                        // without any answer the link is gone
                        let answered =
                            matches!(e, meshcore::Error::Device(_) | meshcore::Error::Protocol(_));
                        if !answered || failures > CHANNEL_RETRIES {
                            log::warn!("Channel list is incomplete, stopped at {idx}");
                            break 'slots;
                        }
                        tokio::time::sleep(CHANNEL_RETRY_WAIT).await;
                    }
                }
            };
            channels.push(ChannelEntry::from_value(to_value(&info)));
            if anim {
                crate::output::print(".");
            }
        }
        if anim {
            crate::output::print(" Done\n");
        }
        self.state().channels = Some(channels.clone());
        channels
    }

    /// Finds a channel by name (`get_channel_by_name`), an external value in
    /// `name` put back first.
    pub async fn channel_by_name(&self, name: &str) -> Option<ChannelEntry> {
        let name = &crate::util::external::expand(name);
        self.channels(false)
            .await
            .into_iter()
            .find(|c| c.name == *name)
    }

    /// Name of a channel slot when channels have been fetched.
    #[must_use]
    pub fn cached_channel_name(&self, index: u8) -> Option<String> {
        self.state()
            .channels
            .as_ref()
            .and_then(|chans| chans.iter().find(|c| c.index == index))
            .map(|c| c.name.clone())
    }

    /// Updates the cached slot after `set_channel`.
    pub fn update_channel(&self, entry: ChannelEntry) {
        let mut state = self.state();
        if let Some(channels) = state.channels.as_mut() {
            if let Some(slot) = channels.iter_mut().find(|c| c.index == entry.index) {
                *slot = entry;
            } else {
                channels.push(entry);
            }
        }
    }

    /// Sets the flood scope (`set_scope`).
    ///
    /// `"None"`, `"0"`, `"clear"` and `""` select the default scope. `None`
    /// stands for the reference's `None`, the scope a failed change leaves
    /// in the chat: unless the current scope is `None` already, the device
    /// goes back to its default scope and `None` becomes the current scope.
    /// Returns the active scope, or `None` when scopes are unsupported or
    /// failed. An external value in `scope` is put back first.
    pub async fn set_scope(&self, scope: Option<&str>) -> Option<String> {
        let expanded = scope.map(crate::util::external::expand);
        let scope = expanded.as_deref();
        if self.state().no_scope {
            return None;
        }
        let scope = scope.map(|scope| {
            if matches!(scope, "None" | "0" | "clear" | "") {
                ""
            } else {
                scope
            }
        });
        if self.state().current_scope.as_deref() == scope {
            return scope.map(str::to_string);
        }
        let result = match scope {
            Some(scope) => self.mc.set_flood_scope_str(scope).await,
            // the reference's set_flood_scope(None): the zero key, where
            // reset_flood_scope sends the command without a key
            None => {
                self.mc
                    .set_flood_scope(&meshcore::FloodScope::Default)
                    .await
            }
        };
        match result {
            Ok(()) => {
                self.state().current_scope = scope.map(str::to_string);
                scope.map(str::to_string)
            }
            Err(meshcore::Error::Device(code)) => {
                if code == meshcore::ErrorCode::UnsupportedCmd {
                    self.state().no_scope = true;
                }
                None
            }
            Err(_) => None,
        }
    }

    /// Appends a message to the message log (`log_message`).
    ///
    /// # Errors
    ///
    /// The text of the `OSError` when the log cannot be written, which ends
    /// the command or the event handler in the reference.
    pub fn log_message(&self, mut msg: Value) -> Result<(), String> {
        let Some(file) = self.state().message_log.clone() else {
            return Ok(());
        };
        let kind = vstr(&msg, "type");
        if kind.is_empty() || kind == "DATA" {
            return Ok(());
        }
        if let Value::Object(map) = &mut msg {
            if kind == "PRIV" {
                let prefix = vstr(&Value::Object(map.clone()), "pubkey_prefix");
                let name = self
                    .contact_by_key_prefix(&prefix)
                    .map_or(prefix, |c| c.name.clone());
                map.insert("name".into(), Value::String(name.clone()));
                map.insert("sender".into(), Value::String(name));
            } else if kind == "CHAN" {
                let idx =
                    u8::try_from(vint(&Value::Object(map.clone()), "channel_idx")).unwrap_or(0);
                let sender = self
                    .cached_channel_name(idx)
                    .unwrap_or_else(|| format!("channel {idx}"));
                map.insert("sender".into(), Value::String(sender.clone()));
                map.insert("name".into(), Value::String(sender));
            }
            map.insert(
                "timestamp".into(),
                Value::from(crate::util::time::now_secs()),
            );
        }
        let line = format!("{}\n", crate::util::json::dumps(&msg));
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .map_err(|e| crate::util::py::os_error(&e, Some(&file.display().to_string())))?;
        std::io::Write::write_all(&mut log, line.as_bytes())
            .map_err(|e| crate::util::py::os_error(&e, None))
    }
}

/// Hex encoding of bytes.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    crate::util::text::hex_lower(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn value_accessors() {
        let v = json!({"s": "x", "i": 3, "f": 1.5, "n": null});
        assert_eq!(vstr(&v, "s"), "x");
        assert_eq!(vstr(&v, "i"), "3");
        assert_eq!(vstr(&v, "n"), "");
        assert_eq!(vint(&v, "i"), 3);
        assert_eq!(vint(&v, "f"), 1);
        assert!((vf64(&v, "f") - 1.5).abs() < f64::EPSILON);
        assert_eq!(vint(&v, "missing"), 0);
    }

    /// A contact whose key starts with these bytes.
    fn contact(key: &[u8], name: &str) -> Contact {
        let mut bytes = [0x11; 32];
        bytes[..key.len()].copy_from_slice(key);
        Contact::new(PublicKey::new(bytes), meshcore::ContactType::Repeater, name)
    }

    /// The names of the contacts that fit, by the reference's tests.
    fn fits(contacts: &[Contact], arg: &str) -> Vec<String> {
        let found = contact_matches(contacts, arg);
        found.into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn contacts_by_key_or_name() {
        let contacts = [
            contact(&[0xca, 0xfe], "other"),
            contact(&[0x9a], "Cafe"),
            contact(&[1], "Node"),
            contact(&[2], "node"),
        ];
        // a name that is also the start of another key, and one of two
        assert_eq!(fits(&contacts, "Cafe"), ["Cafe", "other"]);
        assert_eq!(fits(&contacts, "NODE"), ["Node", "node"]);
        // the start of a key alone, in either case
        assert_eq!(fits(&contacts, "caf"), ["other"]);
        assert_eq!(fits(&contacts, "CAFE11"), ["other"]);
        assert_eq!(fits(&contacts, "other"), ["other"]);
        assert_eq!(fits(&contacts, ""), Vec::<String>::new());
        assert_eq!(fits(&contacts, "nobody"), Vec::<String>::new());
        // its own key does not make a name ambiguous
        assert_eq!(fits(&[contact(&[0xca, 0xfe], "Cafe")], "cafe"), ["Cafe"]);
        // several keys with the same start: the first one, as before
        let same = [contact(&[0xca, 1], "a1"), contact(&[0xca, 2], "a2")];
        assert_eq!(fits(&same, "ca"), ["a1"]);
    }

    #[test]
    fn a_long_key_counts_before_a_name() {
        let named = contact(&[0x77], "cafe11111111");
        let contacts = [contact(&[0xca, 0xfe], "other"), named];
        assert_eq!(fits(&contacts, "cafe11111111"), ["other"]);
        assert_eq!(fits(&contacts, "cafe1111111"), ["other"]);
        assert_eq!(fits(&contacts, "cafe11111112"), Vec::<String>::new());
    }

    #[test]
    fn contacts_and_payloads_lose_control_characters() {
        let contact = cleaned(contact(&[1], "Al\x1b[2Jice\n"));
        assert_eq!(contact.name, "Al[2Jice");
        assert_eq!(vstr(&to_value(&contact), "adv_name"), "Al[2Jice");
        let payload = to_value(&json!({"text": "a\x07\n\tb", "scope": "a\x07\n\tb"}));
        assert_eq!(payload, json!({"text": "a\n\tb", "scope": "ab"}));
    }

    #[test]
    fn aliases_keep_order() {
        let mut state = State::default();
        state.set_alias("b", "1");
        state.set_alias("a", "2");
        state.set_alias("b", "3");
        assert_eq!(state.alias("b").as_deref(), Some("3"));
        assert_eq!(
            crate::util::json::dumps(&state.aliases_value()),
            r#"{"b": "3", "a": "2"}"#
        );
        state.remove_alias("b");
        assert_eq!(state.alias("b"), None);
    }
}
