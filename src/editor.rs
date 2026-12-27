//! Line editing with history and nested completion.
//!
//! The reference uses `prompt_toolkit` with a `NestedCompleter`; this module
//! provides the same behaviour on top of rustyline:
//!
//! * completion candidates come from a [`CompletionTree`]; the first word is
//!   completed from the top level, later words from the subtree of the first
//!   word, recursively,
//! * history is read from and appended to a `prompt_toolkit` compatible file,
//! * output from other tasks goes through an external printer so that it
//!   appears above the prompt (`prompt_toolkit`'s `patch_stdout`),
//! * a password prompt shows a star for each character typed, and Ctrl-C
//!   at any prompt ends only that prompt, as it does there, also when it
//!   comes as a signal (`kill -INT`, or input from a pipe),
//! * a line pasted along with a command answers the command's prompt,
//! * Ctrl-Z, Ctrl-\, Ctrl-O and a single ESC act as there (see
//!   [`bind_keys`] and [`config`]).

use std::borrow::Cow;
use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustyline::completion::{Completer, FilenameCompleter, Pair};
use rustyline::config::Configurer as _;
use rustyline::error::ReadlineError;
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::Hinter;
use rustyline::history::DefaultHistory;
use rustyline::validate::Validator;
use rustyline::{
    Cmd, ColorMode, CompletionType, Config, Context, Editor, EventHandler, Helper, KeyEvent, Prompt,
};
use tokio::sync::oneshot;
use tokio::task::JoinError;

use crate::history::FileHistory;
use crate::output;
use crate::util::lock;
use crate::util::text::escape_ansi;

/// A line that was entered, or why there is none.
pub type Line = Result<String, ReadlineError>;

/// A prompt with a plain and a colored variant of the same width.
#[derive(Debug, Clone)]
pub struct StyledPrompt {
    raw: String,
    styled: String,
}

impl StyledPrompt {
    /// Builds a prompt from its colored form; the plain form strips ANSI.
    #[must_use]
    pub fn new(styled: &str, color: bool) -> Self {
        let raw = escape_ansi(styled);
        let styled = if color {
            styled.to_string()
        } else {
            raw.clone()
        };
        Self { raw, styled }
    }
}

impl Prompt for StyledPrompt {
    fn raw(&self) -> &str {
        &self.raw
    }

    fn styled(&self) -> &str {
        &self.styled
    }
}

/// Completion candidates organised like `prompt_toolkit`'s nested dicts.
#[derive(Debug, Clone, Default)]
pub struct CompletionTree {
    entries: Vec<(String, Option<CompletionTree>)>,
    /// The options of a command (the reference's `OptionsCompleter`); the
    /// entries are then what follows the options.
    options: Option<Vec<String>>,
}

/// The first two characters of a word (`word[:2]`).
fn first_two(word: &str) -> &str {
    let end = word.char_indices().nth(2).map_or(word.len(), |(i, _)| i);
    &word[..end]
}

impl CompletionTree {
    /// Creates an empty tree.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            options: None,
        }
    }

    /// Builds the options of a command, followed by the words of `then`.
    #[must_use]
    pub fn options<I, S>(options: I, then: Self) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            entries: then.entries,
            options: Some(options.into_iter().map(Into::into).collect()),
        }
    }

    /// Builds a tree whose entries are all leaves.
    #[must_use]
    pub fn leaves<I, S>(keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut tree = Self::new();
        for key in keys {
            tree.insert(key, None);
        }
        tree
    }

    /// Adds or replaces an entry, keeping the position of an existing key.
    pub fn insert(&mut self, key: impl Into<String>, child: Option<Self>) {
        let key = key.into();
        if let Some(entry) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            entry.1 = child;
        } else {
            self.entries.push((key, child));
        }
    }

    /// Adds a leaf entry.
    pub fn leaf(&mut self, key: impl Into<String>) {
        self.insert(key, None);
    }

    /// Adds an entry with a subtree.
    pub fn node(&mut self, key: impl Into<String>, child: Self) {
        self.insert(key, Some(child));
    }

    /// Merges all entries of `other` into this tree (`dict.update`).
    pub fn update(&mut self, other: &Self) {
        for (key, child) in &other.entries {
            self.insert(key.clone(), child.clone());
        }
    }

    /// Returns the subtree of an entry, if the entry exists and has one.
    #[must_use]
    pub fn child(&self, key: &str) -> Option<&Self> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, c)| c.as_ref())
    }

    /// Mutable access to the subtree of an entry.
    pub fn child_mut(&mut self, key: &str) -> Option<&mut Self> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .and_then(|(_, c)| c.as_mut())
    }

    /// Iterates over the keys in insertion order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }

    /// Completes `text` (the line before the cursor).
    ///
    /// Returns the byte offset in `text` where the completed word starts and
    /// the candidates. With `slash_paths`, a first word like `/Ali` is
    /// completed to `/Alice` from keys of the form `/Alice/cmd`, like the
    /// reference's `MyNestedCompleter`.
    #[must_use]
    pub fn complete(&self, text: &str, slash_paths: bool) -> (usize, Vec<String>) {
        match &self.options {
            Some(options) => self.complete_options(options, text),
            None => self.complete_nested(text, slash_paths),
        }
    }

    /// The reference's `OptionsCompleter`: the options as long as only
    /// options come before the word, each once by its first two characters
    /// (`-tall` also stands for `-trep`), and the entries for the words
    /// after the options. The word is all the text after the last space.
    fn complete_options(&self, options: &[String], text: &str) -> (usize, Vec<String>) {
        // the nested completer above hands the text on without leading
        // white space
        let words: Vec<&str> = crate::util::py::lstrip(text).split(' ').collect();
        let (current, before) = words.split_last().unwrap_or((&"", &[]));
        let done: Vec<&str> = before.iter().copied().filter(|w| !w.is_empty()).collect();
        let leading = done.iter().take_while(|w| w.starts_with('-')).count();
        let mut start = text.len() - current.len();
        let mut candidates = Vec::new();
        if leading == done.len() && (current.is_empty() || current.starts_with('-')) {
            let used: Vec<&str> = done.iter().map(|w| first_two(w)).collect();
            candidates.extend(
                options
                    .iter()
                    .filter(|o| !used.contains(&first_two(o)) && o.starts_with(current))
                    .cloned(),
            );
        }
        if !current.starts_with('-') {
            let mut rest = done[leading..].to_vec();
            rest.push(current);
            let rest = rest.join(" ");
            let (rest_start, more) = self.complete_nested(&rest, false);
            if !more.is_empty() {
                // the completed word ends both texts
                start = text.len() - (rest.len() - rest_start);
                candidates.extend(more);
            }
        }
        (start, candidates)
    }

    /// `prompt_toolkit`'s `NestedCompleter` (`MyNestedCompleter` at the top).
    fn complete_nested(&self, text: &str, slash_paths: bool) -> (usize, Vec<String>) {
        // prompt_toolkit's NestedCompleter: the first word goes to the
        // next level once the line holds a space
        let trimmed = crate::util::py::lstrip(text);
        let offset = text.len() - trimmed.len();

        if trimmed.contains(' ') {
            let first = crate::util::py::split(trimmed).next().unwrap_or_default();
            let Some(child) = self.child(first) else {
                return (text.len(), Vec::new());
            };
            let (start, candidates) = child.complete(&trimmed[first.len()..], false);
            return (offset + first.len() + start, candidates);
        }

        let word = trimmed;
        let keys: Vec<String> =
            if slash_paths && word.starts_with('/') && word.matches('/').count() == 1 {
                let mut options: Vec<String> = Vec::new();
                for key in self.keys().filter(|k| k.starts_with('/')) {
                    let head = key.split('/').nth(1).unwrap_or_default();
                    let option = format!("/{head}");
                    if !options.contains(&option) {
                        options.push(option);
                    }
                }
                options
            } else {
                self.keys().map(str::to_string).collect()
            };
        let lower = word.to_lowercase();
        let candidates = keys
            .into_iter()
            .filter(|k| k.to_lowercase().starts_with(&lower))
            .collect();
        (offset, candidates)
    }
}

/// What the editor offers on Tab.
#[derive(Debug, Clone, Default)]
pub enum Completion {
    /// No completion.
    #[default]
    None,
    /// Nested word completion.
    Nested {
        /// Candidates.
        tree: CompletionTree,
        /// Complete `/name` from `/name/cmd` keys for the first word.
        slash_paths: bool,
    },
    /// File name completion.
    Path,
}

/// rustyline helper providing completion, and the stars of a password.
struct CliHelper {
    completion: Completion,
    files: FilenameCompleter,
    masked: bool,
}

impl Completer for CliHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        match &self.completion {
            Completion::None => Ok((pos, Vec::new())),
            Completion::Path => self.files.complete(line, pos, ctx),
            Completion::Nested { tree, slash_paths } => {
                let (start, candidates) = tree.complete(&line[..pos], *slash_paths);
                Ok((
                    start,
                    candidates
                        .into_iter()
                        .map(|c| Pair {
                            display: c.clone(),
                            replacement: c,
                        })
                        .collect(),
                ))
            }
        }
    }
}

impl Hinter for CliHelper {
    type Hint = String;
}

impl Highlighter for CliHelper {
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        _default: bool,
    ) -> Cow<'b, str> {
        Cow::Borrowed(prompt)
    }

    /// Shows a star for each character of a password, like `prompt_toolkit`
    /// does (`is_password=True`); a wide character gets as many stars as it
    /// takes columns, which rustyline needs to place the cursor.
    fn highlight<'l>(&self, line: &'l str, _pos: usize) -> Cow<'l, str> {
        use unicode_width::UnicodeWidthStr as _;
        if self.masked {
            Cow::Owned("*".repeat(line.width()))
        } else {
            Cow::Borrowed(line)
        }
    }

    fn highlight_char(&self, _line: &str, _pos: usize, kind: CmdKind) -> bool {
        self.masked && !matches!(kind, CmdKind::MoveCursor)
    }
}

impl Validator for CliHelper {}

impl Helper for CliHelper {}

/// The line editor while no prompt is shown. Every prompt uses the same one:
/// what was pasted after the line that answered the last prompt is in it, as
/// `prompt_toolkit` hands text typed ahead to the next prompt, whichever it
/// is.
static IDLE: Mutex<Option<LineEditor>> = Mutex::new(None);

/// Asks for a password (or PIN) without showing it. Ctrl-C and Ctrl-D end
/// the prompt like any other line editor prompt, instead of the program.
///
/// # Errors
///
/// Returns `Interrupted` on Ctrl-C and `Eof` on Ctrl-D.
pub async fn read_password(prompt: &str) -> Line {
    ask(prompt, Completion::None, Vec::new(), true).await
}

/// Reads a line at a prompt of its own, without completion and history.
///
/// # Errors
///
/// Returns `Interrupted` on Ctrl-C and `Eof` on Ctrl-D.
pub async fn read_line(prompt: &str) -> Line {
    ask(prompt, Completion::None, Vec::new(), false).await
}

/// Asks for a file name, with path completion and the names given before.
///
/// # Errors
///
/// Returns `Interrupted` on Ctrl-C and `Eof` on Ctrl-D.
pub async fn read_file_name(prompt: &str, history: Option<PathBuf>) -> Line {
    let mut history = history.map(FileHistory::new);
    let names = history.as_mut().map(FileHistory::load).unwrap_or_default();
    let name = ask(prompt, Completion::Path, names, false).await?;
    if let Some(history) = &mut history {
        history.append(&name);
    }
    Ok(name)
}

/// Reads a line at a prompt of its own.
async fn ask(prompt: &str, completion: Completion, history: Vec<String>, masked: bool) -> Line {
    let prompt = StyledPrompt::new(prompt, false);
    if reads_plain_lines() {
        return plain_line(&prompt).await;
    }
    let asked = tokio::task::spawn_blocking(move || {
        let mut editor = LineEditor::idle_or_new()?;
        let line = editor.ask(&prompt, completion, &history, masked);
        // not in place of the console's, which was lent meanwhile
        lock(&IDLE).get_or_insert(editor);
        line
    });
    asked
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e).into()))
}

/// The settings of all line editors. An ESC with nothing after it for half
/// a second is a key of its own, as with `prompt_toolkit`'s `ttimeoutlen`;
/// rustyline waits for the next key otherwise, and until then holds back
/// what other tasks print above the prompt.
fn config() -> rustyline::Result<Config> {
    Ok(Config::builder()
        .keyseq_timeout(Some(500))
        .completion_type(CompletionType::List)
        .auto_add_history(false)
        .history_ignore_dups(true)?
        .max_history_size(100_000)?
        .color_mode(ColorMode::Enabled)
        .build())
}

/// Keys that act as in `prompt_toolkit`, where rustyline does something
/// else. Ctrl-Z inserts itself instead of suspending the program: with more
/// than one thread rustyline sets the terminal back to raw mode before the
/// program has stopped, so after `fg` the first line was typed in cooked
/// mode, echoed twice and without line editing. Ctrl-\ does nothing instead
/// of ending the prompt like Ctrl-C, and Ctrl-O runs the line
/// (`operate-and-get-next`, here without fetching the next history line).
fn bind_keys(editor: &mut Editor<CliHelper, DefaultHistory>) {
    // a bound `SelfInsert` repeats the last insert, `Insert` keeps its text
    let ctrl_z = Cmd::Insert(1, "\x1a".to_string());
    for (key, cmd) in [
        (KeyEvent::ctrl('Z'), ctrl_z),
        (KeyEvent::ctrl('\\'), Cmd::Noop),
        (KeyEvent::ctrl('O'), Cmd::AcceptLine),
    ] {
        editor.bind_sequence(key, EventHandler::Simple(cmd));
    }
}

/// A line editor with `prompt_toolkit` compatible history.
pub struct LineEditor {
    editor: Editor<CliHelper, DefaultHistory>,
    history: Option<FileHistory>,
    /// Texts of other tasks are printed above the prompt.
    prints_above: bool,
    /// The printer for them until it is used. As long as there is one,
    /// rustyline waits in `select()`, which sees a SIGINT that another thread
    /// got; otherwise it waits in `read()` for the next key.
    printer: Option<output::BoxedPrinter>,
}

impl LineEditor {
    /// An editor for the lines of a console; their history is loaded from
    /// `history_path` if given.
    ///
    /// # Errors
    ///
    /// Returns an error if the terminal cannot be initialised.
    pub fn new(history_path: Option<PathBuf>) -> rustyline::Result<Self> {
        let mut editor = Self::idle_or_new()?;
        editor.history = history_path.map(|path| {
            let mut file = FileHistory::new(path);
            for entry in file.load() {
                let _ = editor.editor.add_history_entry(entry);
            }
            file
        });
        Ok(editor)
    }

    /// The idle editor, or a new one without history.
    fn idle_or_new() -> rustyline::Result<Self> {
        if let Some(editor) = Self::take_back() {
            return Ok(editor);
        }
        let mut editor: Editor<CliHelper, DefaultHistory> = Editor::with_config(config()?)?;
        bind_keys(&mut editor);
        let printer = editor
            .create_external_printer()
            .ok()
            .map(|printer| Box::new(printer) as output::BoxedPrinter);
        editor.set_helper(Some(CliHelper {
            completion: Completion::None,
            files: FilenameCompleter::new(),
            masked: false,
        }));
        Ok(Self {
            editor,
            history: None,
            prints_above: false,
            printer,
        })
    }

    /// Sets the completion used for the next lines; returns the one before.
    pub fn set_completion(&mut self, completion: Completion) -> Completion {
        self.editor
            .helper_mut()
            .map(|helper| std::mem::replace(&mut helper.completion, completion))
            .unwrap_or_default()
    }

    /// Lets the prompts of a command use the editor until
    /// [`take_back`](Self::take_back).
    pub fn lend(self) {
        *lock(&IDLE) = Some(self);
    }

    /// Takes the editor back that was lent.
    #[must_use]
    pub fn take_back() -> Option<Self> {
        lock(&IDLE).take()
    }

    /// Reads a line at a prompt of its own: with other completion and
    /// history, or masked.
    fn ask(
        &mut self,
        prompt: &StyledPrompt,
        completion: Completion,
        history: &[String],
        masked: bool,
    ) -> Line {
        let no_history = DefaultHistory::with_config(&config()?);
        let console_history = std::mem::replace(self.editor.history_mut(), no_history);
        for entry in history {
            let _ = self.editor.add_history_entry(entry.as_str());
        }
        let console_completion = self.set_completion(completion);
        self.set_masked(masked);
        let result = self.edit_line(prompt);
        self.set_masked(false);
        self.set_completion(console_completion);
        *self.editor.history_mut() = console_history;
        result
    }

    /// Shows stars for what is typed, also on a terminal without colors.
    fn set_masked(&mut self, masked: bool) {
        self.editor.set_color_mode(if masked {
            ColorMode::Forced
        } else {
            ColorMode::Enabled
        });
        if let Some(helper) = self.editor.helper_mut() {
            helper.masked = masked;
        }
    }

    /// Reads one line of the console, for which the editor is given away and
    /// comes back with it.
    ///
    /// # Errors
    ///
    /// Fails when the editor is lost. The line is `Interrupted` on Ctrl-C and
    /// `Eof` on Ctrl-D.
    pub async fn readline(mut self, prompt: &StyledPrompt) -> Result<(Self, Line), JoinError> {
        if reads_plain_lines() {
            return Ok((self, plain_line(prompt).await));
        }
        let prompt = prompt.clone();
        tokio::task::spawn_blocking(move || {
            let line = self.edit_line(&prompt);
            (self, line)
        })
        .await
    }

    /// Lets the user edit a line at the terminal. While another prompt has
    /// it, as when a timer's line asks for a password in chat mode, this one
    /// waits until that is done.
    fn edit_line(&mut self, prompt: &StyledPrompt) -> Line {
        let _turn = lock(&TERMINAL);
        let _shown = self.prints_above.then(output::PromptShown::new);
        while !closed() {
            EDITING.store(true, Ordering::SeqCst);
            let line = self.editor.readline(prompt);
            EDITING.store(false, Ordering::SeqCst);
            if line.is_err() && terminal_gone() {
                std::thread::sleep(HANGUP_WAIT);
            }
            if !is_unreadable(&line) {
                return line;
            }
        }
        Err(ReadlineError::Interrupted)
    }

    /// Adds a line to the in-memory and the file history.
    pub fn remember(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        let _ = self.editor.add_history_entry(line);
        if let Some(history) = &mut self.history {
            history.append(line);
        }
    }

    /// Prints the texts of other tasks above the prompt while reading,
    /// unless input or output is no terminal.
    pub fn print_above_prompt(&mut self) {
        if let Some(printer) = self.printer.take() {
            output::start_printer(printer);
            self.prints_above = true;
        }
    }
}

/// Set when the program ends.
static CLOSED: AtomicBool = AtomicBool::new(false);

/// Lets no prompt start any more, for threads that still run when the
/// program ends.
pub fn close() {
    CLOSED.store(true, Ordering::SeqCst);
}

/// Whether the program ends.
pub fn closed() -> bool {
    CLOSED.load(Ordering::SeqCst)
}

/// Held by the prompt that has the terminal; rustyline takes only one.
static TERMINAL: Mutex<()> = Mutex::new(());

/// True while rustyline has the terminal in raw mode for a prompt.
static EDITING: AtomicBool = AtomicBool::new(false);

/// Whether a prompt has set the terminal up for itself and not back yet.
#[cfg(unix)]
pub fn has_terminal() -> bool {
    EDITING.load(Ordering::SeqCst)
}

/// How long a prompt waits for the SIGHUP that ends the program when its
/// terminal is gone. The next command would run before it otherwise, as after
/// Ctrl-D: closing the window at `wait_key reboot` rebooted the device.
const HANGUP_WAIT: Duration = Duration::from_secs(1);

/// Whether the terminal is gone, as when its window was closed.
#[cfg(unix)]
fn terminal_gone() -> bool {
    rustix::termios::tcgetattr(std::io::stdin()).err() == Some(rustix::io::Errno::IO)
}

/// Not found out here.
#[cfg(not(unix))]
const fn terminal_gone() -> bool {
    false
}

/// Whether rustyline reads whole lines instead of keys: from a pipe or a
/// file, and on the terminals it does not know how to edit lines on.
fn reads_plain_lines() -> bool {
    let unknown = |term: String| {
        ["dumb", "cons25", "emacs"]
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&term))
    };
    !std::io::stdin().is_terminal() || std::env::var("TERM").is_ok_and(unknown)
}

/// Reports a line that is no UTF-8, from a file or a terminal with another
/// encoding; the prompt starts anew.
fn is_unreadable(line: &Line) -> bool {
    match line {
        Err(ReadlineError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
            log::error!("Unexpected error: {e}");
            true
        }
        _ => false,
    }
}

/// The lines read where [`reads_plain_lines`] holds.
struct PlainLines {
    /// The prompts that wait for one, the latest last: it gets the next
    /// line, as in the reference.
    waiting: Vec<oneshot::Sender<Line>>,
    /// A line that came when no prompt waited for it any more; the next one
    /// gets it, as the reference leaves the input unread.
    left: Option<Line>,
    /// A blocking task waits for the next line.
    reading: bool,
}

static PLAIN_LINES: Mutex<PlainLines> = Mutex::new(PlainLines {
    waiting: Vec::new(),
    left: None,
    reading: false,
});

/// Reads a line where [`reads_plain_lines`] holds. A blocking task reads it,
/// so that a Ctrl-C can end the prompt meanwhile.
async fn plain_line(prompt: &StyledPrompt) -> Line {
    loop {
        if std::io::stdin().is_terminal() {
            output::write_stdout(prompt.raw());
        }
        let line = match next_plain_line() {
            Ok(left) => left,
            Err(mut line) => tokio::select! {
                biased;
                read = &mut line => read.unwrap_or(Err(ReadlineError::Eof)),
                () = crate::signals::interrupted_prompt() => Err(ReadlineError::Interrupted),
            },
        };
        if line.is_err() && terminal_gone() {
            tokio::time::sleep(HANGUP_WAIT).await;
        }
        if !is_unreadable(&line) {
            return line;
        }
    }
}

/// The line that is left, or else where the next one will arrive.
fn next_plain_line() -> Result<Line, oneshot::Receiver<Line>> {
    let mut lines = lock(&PLAIN_LINES);
    if let Some(left) = lines.left.take() {
        return Ok(left);
    }
    let (sender, line) = oneshot::channel();
    lines.waiting.push(sender);
    if !std::mem::replace(&mut lines.reading, true) {
        tokio::task::spawn_blocking(hand_out_lines);
    }
    Err(line)
}

/// Reads lines as long as prompts wait for them.
fn hand_out_lines() {
    loop {
        let mut line = config()
            .and_then(Editor::<(), DefaultHistory>::with_config)
            .and_then(|mut editor| editor.readline(""));
        let mut lines = lock(&PLAIN_LINES);
        loop {
            let Some(prompt) = lines.waiting.pop() else {
                lines.left = Some(line);
                break;
            };
            // a prompt that a Ctrl-C ended takes it no more
            match prompt.send(line) {
                Ok(()) => break,
                Err(unread) => line = unread,
            }
        }
        lines.waiting.retain(|prompt| !prompt.is_closed());
        if lines.waiting.is_empty() {
            lines.reading = false;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> CompletionTree {
        let mut set = CompletionTree::new();
        set.leaf("name");
        set.node("radio", CompletionTree::leaves(["f,bw,sf,cr"]));
        set.leaf("bridge.enabled");
        let mut root = CompletionTree::new();
        root.node("set", set);
        root.leaf("sync_msgs");
        root.leaf("script");
        root.leaf("/Alice/login");
        root.leaf("/Alice/logout");
        root.leaf("/Bob/cmd");
        root.leaf("/infos");
        root
    }

    #[test]
    fn completes_first_word() {
        let (start, c) = tree().complete("s", false);
        assert_eq!(start, 0);
        assert_eq!(c, vec!["set", "sync_msgs", "script"]);
        let (start, c) = tree().complete("  SY", false);
        assert_eq!(start, 2);
        assert_eq!(c, vec!["sync_msgs"]);
    }

    #[test]
    fn completes_nested_words() {
        let (start, c) = tree().complete("set ", false);
        assert_eq!(start, 4);
        assert_eq!(c, vec!["name", "radio", "bridge.enabled"]);
        let (start, c) = tree().complete("set bridge.e", false);
        assert_eq!(start, 4);
        assert_eq!(c, vec!["bridge.enabled"]);
        let (start, c) = tree().complete("set  radio f", false);
        assert_eq!(start, 11);
        assert_eq!(c, vec!["f,bw,sf,cr"]);
        let (_, c) = tree().complete("unknown x", false);
        assert_eq!(c, Vec::<String>::new());
        // the first word ends at any white space, the level changes at a space
        let (start, c) = tree().complete("set\tradio f", false);
        assert_eq!(start, 10);
        assert_eq!(c, vec!["f,bw,sf,cr"]);
    }

    fn options_tree() -> CompletionTree {
        let none = CompletionTree::new;
        let mut root = CompletionTree::new();
        root.node(
            "timer",
            CompletionTree::options(["-j", "-x", "-n", "-c", "-s", "-u", "-f"], none()),
        );
        root.node(
            "node_discover",
            CompletionTree::options(
                [
                    "-f", "-tall", "-tsens", "-trep", "-tcomp", "-troom", "-tcli",
                ],
                none(),
            ),
        );
        let then = CompletionTree::leaves(["abcdef0123456789", "ABCDEF0011223344", "zz"]);
        root.node(
            "add_discovered",
            CompletionTree::options(["-a", "-n"], then),
        );
        root
    }

    /// Cases as the reference's `OptionsCompleter` completes them.
    #[test]
    fn completes_options_like_the_reference() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("timer ", "", &["-j", "-x", "-n", "-c", "-s", "-u", "-f"]),
            ("timer -j -", "-", &["-x", "-n", "-c", "-s", "-u", "-f"]),
            ("timer -j -x -n5 ", "", &["-c", "-s", "-u", "-f"]),
            ("timer -f -u ", "", &["-j", "-x", "-n", "-c", "-s"]),
            ("timer -fu ", "", &["-j", "-x", "-n", "-c", "-s", "-u"]),
            ("timer -u -f -", "-", &["-j", "-x", "-n", "-c", "-s"]),
            ("timer -f", "-f", &["-f"]),
            ("timer -n", "-n", &["-n"]),
            ("timer -nab", "", &[]),
            ("timer -j 10 ", "", &[]),
            ("timer  -j  ", "", &["-x", "-n", "-c", "-s", "-u", "-f"]),
            ("timer\t-j ", "", &["-x", "-n", "-c", "-s", "-u", "-f"]),
            ("timer -j\t-x ", "", &["-x", "-n", "-c", "-s", "-u", "-f"]),
            (
                "timer -\u{e4}b -",
                "-",
                &["-j", "-x", "-n", "-c", "-s", "-u", "-f"],
            ),
            (
                "node_discover -t",
                "-t",
                &["-tall", "-tsens", "-trep", "-tcomp", "-troom", "-tcli"],
            ),
            ("node_discover -tall -", "-", &["-f"]),
            (
                "add_discovered ",
                "",
                &["-a", "-n", "abcdef0123456789", "ABCDEF0011223344", "zz"],
            ),
            ("add_discovered -", "-", &["-a", "-n"]),
            (
                "add_discovered -a ",
                "",
                &["-n", "abcdef0123456789", "ABCDEF0011223344", "zz"],
            ),
            (
                "add_discovered  -a  ab",
                "ab",
                &["abcdef0123456789", "ABCDEF0011223344"],
            ),
            ("add_discovered -a abc ", "", &[]),
            ("add_discovered x -", "", &[]),
        ];
        for (text, word, expected) in cases {
            let (start, candidates) = options_tree().complete(text, false);
            assert_eq!(candidates, *expected, "{text:?}");
            if !expected.is_empty() {
                assert_eq!(&text[start..], *word, "{text:?}");
            }
        }
    }

    #[test]
    fn slash_paths_collapse_to_destinations() {
        let (_, c) = tree().complete("/", true);
        assert_eq!(c, vec!["/Alice", "/Bob", "/infos"]);
        let (_, c) = tree().complete("/Alice/lo", true);
        assert_eq!(c, vec!["/Alice/login", "/Alice/logout"]);
    }

    #[test]
    fn styled_prompt_strips_ansi() {
        let p = StyledPrompt::new("\x1b[1;32mnode\x1b[0m> ", true);
        assert_eq!(p.raw(), "node> ");
        assert_eq!(p.styled(), "\x1b[1;32mnode\x1b[0m> ");
        let p = StyledPrompt::new("\x1b[1;32mnode\x1b[0m> ", false);
        assert_eq!(p.styled(), "node> ");
    }
}
