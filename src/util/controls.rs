//! Control characters in what a radio sent. Names, messages and replies come
//! from the nodes of others: an escape sequence in them would drive the
//! terminal, and a line break in a name could pass for a line of output.

use serde_json::Value;

/// The fields shown on one line (`SINGLE_LINE_KEYS`); they lose tabs and line
/// breaks too.
const SINGLE_LINE_KEYS: [&str; 11] = [
    "adv_name",
    "channel_name",
    "chan_name",
    "name",
    "owner",
    "firmware_version",
    "scope",
    "scope_name",
    "model",
    "ver",
    "fw_build",
];

/// Whether a character is a C0 or C1 control character other than tab and
/// line feed (`CONTROL_CHARS`).
const fn is_control(c: char) -> bool {
    matches!(c, '\0'..='\x08' | '\x0b'..='\x1f' | '\u{80}'..='\u{9f}')
}

/// Removes the control characters of a text (`strip_controls`); tabs and line
/// feeds stay unless it is a `single_line`.
#[must_use]
pub fn strip(text: &str, single_line: bool) -> String {
    let stays = |c: &char| match c {
        '\t' | '\n' => !single_line,
        _ => !is_control(*c),
    };
    text.chars().filter(stays).collect()
}

/// Removes the control characters of all texts in a payload.
#[must_use]
pub fn strip_value(value: Value) -> Value {
    strip_nested(value, false)
}

fn strip_nested(value: Value, single_line: bool) -> Value {
    match value {
        Value::String(text) => Value::String(strip(&text, single_line)),
        Value::Array(items) => items
            .into_iter()
            .map(|item| strip_nested(item, single_line))
            .collect(),
        Value::Object(map) => map
            .into_iter()
            .map(|(key, item)| {
                let single_line = single_line || SINGLE_LINE_KEYS.contains(&key.as_str());
                (key, strip_nested(item, single_line))
            })
            .collect(),
        other => other,
    }
}

/// Indents the lines after the first one of a message (`indent_lines`), so
/// that they do not look like new messages.
#[must_use]
pub fn indent_lines(text: &str) -> String {
    text.replace('\n', "\n    ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The text of the reference's tests, with a title sequence, a C1 `CSI`,
    /// NUL, carriage return, tab and line feed.
    const DIRTY: &str = "a\x1b]0;x\x07\u{9b}2J\0\rb\tc\nd";

    #[test]
    fn texts_lose_their_control_characters() {
        assert_eq!(strip(DIRTY, false), "a]0;x2Jb\tc\nd");
        assert_eq!(strip(DIRTY, true), "a]0;x2Jbcd");
        // DEL and everything printable stay
        let kept = "\x7f \u{a0}äöü 🌍 \u{200b}";
        assert_eq!(strip(kept, true), kept);
    }

    #[test]
    fn payloads_are_cleaned_field_by_field() {
        let name = "a\n\r\tb";
        let payload = json!({
            "adv_name": name, "text": name, "n": 1, "none": null,
            "name": {"first": name}, "list": [name, {"owner": name, "x": name}],
            "fw_build": name,
        });
        assert_eq!(
            strip_value(payload),
            json!({
                "adv_name": "ab", "text": "a\n\tb", "n": 1, "none": null,
                "name": {"first": "ab"}, "list": ["a\n\tb", {"owner": "ab", "x": "a\n\tb"}],
                "fw_build": "ab",
            })
        );
    }

    #[test]
    fn later_lines_of_a_message_are_indented() {
        assert_eq!(
            indent_lines("hi\nPublic (0): fake"),
            "hi\n    Public (0): fake"
        );
        assert_eq!(indent_lines("hi"), "hi");
    }
}
