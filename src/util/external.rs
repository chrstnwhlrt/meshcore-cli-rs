//! External values: the output of a `<|` command, the parameters of an
//! alias and the contact name an alias gets (`protect` and `expand` of the
//! reference).
//!
//! They are never read as meshcli syntax. While a line is parsed, such a
//! value stands as an opaque token `\u{e000}<n>\u{e001}`, and only where an
//! argument is finally used, the token is replaced by the value again. A
//! token cannot be a command, a program to run or the text of an alias.

use std::cmp::Ordering;
use std::sync::Mutex;

/// The values protected so far, each once, in the order they came
/// (`VALUES`); a token holds the position of its value.
static VALUES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Start and end of a token.
const OPEN: char = '\u{e000}';
const CLOSE: char = '\u{e001}';

/// Replaces an external value by its token (`protect`); the same value
/// always gets the same token.
#[must_use]
pub fn protect(value: &str) -> String {
    let mut values = crate::util::lock(&VALUES);
    let index = values.iter().position(|v| v == value).unwrap_or_else(|| {
        values.push(value.to_string());
        values.len() - 1
    });
    format!("{OPEN}{index}{CLOSE}")
}

/// The next token in `text` (`TOKEN_RE`: the start character, ASCII digits
/// and the end character): where it starts and ends, and its digits.
fn next_token(text: &str) -> Option<(usize, usize, &str)> {
    let mut from = 0;
    while let Some(found) = text[from..].find(OPEN) {
        let start = from + found;
        let after = start + OPEN.len_utf8();
        let digits = text[after..].bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && text[after + digits..].starts_with(CLOSE) {
            let end = after + digits + CLOSE.len_utf8();
            return Some((start, end, &text[after..after + digits]));
        }
        from = after;
    }
    None
}

/// True when `text` holds a token (`TOKEN_RE.search`), also one that no
/// value stands for.
#[must_use]
pub fn has_token(text: &str) -> bool {
    next_token(text).is_some()
}

/// Puts the values back in place of their tokens (`expand`), in one pass:
/// a value that looks like a token itself stays as it is. A token no value
/// stands for stays too.
#[must_use]
pub fn expand(text: &str) -> String {
    if !text.contains(OPEN) {
        return text.to_string();
    }
    let values = crate::util::lock(&VALUES);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((start, end, digits)) = next_token(rest) {
        out.push_str(&rest[..start]);
        // int() of any length; a number beyond the values keeps the token
        match digits.parse::<usize>().ok().and_then(|n| values.get(n)) {
            Some(value) => out.push_str(value),
            None => out.push_str(&rest[start..end]),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Why the argv of a program could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramError {
    /// `shlex`'s `ValueError`, with its message.
    Parse(String),
    /// The program name is an external value (`PermissionError`).
    External,
}

/// The argv of a program to run (`program_args`): the command split like a
/// shell does, the program name not from an external value, the other
/// words expanded.
///
/// # Errors
///
/// A command that cannot be split, or a program name with a token.
pub fn program_args(command: &str) -> Result<Vec<String>, ProgramError> {
    let args =
        crate::util::shlex::split(command).map_err(|e| ProgramError::Parse(e.to_string()))?;
    if args.first().is_some_and(|program| has_token(program)) {
        return Err(ProgramError::External);
    }
    Ok(args.iter().map(|arg| expand(arg)).collect())
}

/// Why the output of a `<|` command could not be split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitError {
    /// A malformed template or a field number `int()` does not read
    /// (`ValueError`).
    Value(String),
    /// Fewer fields than placeholders (`IndexError`), with its message.
    Index(String),
}

/// A number of fields as Python's `int`, of any size: its decimal digits
/// without leading zeros.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Count(String);

impl Count {
    fn of(n: usize) -> Self {
        Self(n.to_string())
    }

    /// The number after the one written with these ASCII digits.
    fn after(digits: &str) -> Self {
        let mut bytes: Vec<u8> = digits.trim_start_matches('0').bytes().collect();
        let mut carry = true;
        for byte in bytes.iter_mut().rev() {
            if *byte == b'9' {
                *byte = b'0';
            } else {
                *byte += 1;
                carry = false;
                break;
            }
        }
        if carry {
            bytes.insert(0, b'1');
        }
        Self(String::from_utf8(bytes).unwrap_or_default())
    }

    /// The number when it fits, else as many as there can be.
    fn value(&self) -> usize {
        self.0.parse().unwrap_or(usize::MAX)
    }
}

impl Ord for Count {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0
            .len()
            .cmp(&other.0.len())
            .then_with(|| self.0.cmp(&other.0))
    }
}

impl PartialOrd for Count {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The values for the positional placeholders of a `<|` line
/// (`split_output`): one placeholder gets the whole output, stripped, and
/// more placeholders get one field each. The fields are counted as
/// `string.Formatter().parse` gives them: `{}` each, `{n}` up to its number.
///
/// # Errors
///
/// A malformed template, a field number `int()` does not read, or fewer
/// fields than placeholders.
pub fn split_output(
    template: &str,
    output: &str,
    sep: Option<&str>,
) -> Result<Vec<String>, SplitError> {
    let fields =
        crate::util::text::field_names(template).map_err(|e| SplitError::Value(e.message))?;
    let mut count = Count::of(fields.iter().filter(|f| f.is_empty()).count());
    for field in fields.iter().filter(|f| crate::util::py::isdigit(f)) {
        // int(f) of a digit like "²" is a ValueError
        let Some(number) = crate::util::py::int_text(field) else {
            return Err(SplitError::Value(format!(
                "invalid literal for int() with base 10: {}",
                crate::util::json::py_repr_str(field)
            )));
        };
        count = count.max(Count::after(&number));
    }
    if count < Count::of(2) {
        return Ok(vec![protect(crate::util::py::strip(output))]);
    }
    split_count(output, &count, sep)
}

/// Splits the output into `count` values, the last one gets the remainder
/// (`split_fields`). Without a separator any run of white space separates
/// two fields and the output is stripped, with one only line ends are
/// stripped and empty fields stay.
///
/// # Errors
///
/// Fewer fields than wanted, as Python's `IndexError`.
pub fn split_fields(
    output: &str,
    count: usize,
    sep: Option<&str>,
) -> Result<Vec<String>, SplitError> {
    split_count(output, &Count::of(count), sep)
}

fn split_count(output: &str, count: &Count, sep: Option<&str>) -> Result<Vec<String>, SplitError> {
    let wanted = count.value();
    let values: Vec<&str> = match sep {
        None => {
            crate::util::py::split_max(crate::util::py::strip(output), wanted.saturating_sub(1))
        }
        Some(sep) => output
            .trim_matches(['\r', '\n'])
            .splitn(wanted, sep)
            .collect(),
    };
    if Count::of(values.len()) < *count {
        return Err(SplitError::Index(format!(
            "expected {} fields, got {}",
            count.0,
            values.len()
        )));
    }
    Ok(values.into_iter().map(protect).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_back_where_they_are_used() {
        let value = "x\" | $$echo INJECTED";
        let token = protect(value);
        assert!(has_token(&token));
        assert!(!token.contains('"'));
        assert_eq!(protect(value), token);
        assert_eq!(expand(&format!("echo {token}!")), format!("echo {value}!"));
        // one pass: a value that looks like a token stays
        let lookalike = protect(&token);
        assert_eq!(expand(&lookalike), token);
        // tokens no value stands for stay
        let unknown = format!("{OPEN}99999999999999999999999{CLOSE}");
        assert!(has_token(&unknown));
        assert_eq!(expand(&unknown), unknown);
        assert!(!has_token(&format!("{OPEN}{CLOSE}")));
        assert!(!has_token(&format!("{OPEN}12")));
        assert_eq!(expand(&format!("{OPEN}{OPEN}x")), format!("{OPEN}{OPEN}x"));
        // Python's repr escapes the characters of a token
        assert_eq!(
            crate::util::json::py_repr_str(&format!("{OPEN}7{CLOSE}")),
            "'\\ue0007\\ue001'"
        );
    }

    #[test]
    fn program_names_are_never_external() {
        let token = protect("./prog");
        assert_eq!(program_args(&token), Err(ProgramError::External));
        assert_eq!(
            program_args(&format!("x{token}")),
            Err(ProgramError::External)
        );
        let arg = protect("a b \"c");
        assert_eq!(
            program_args(&format!("echo {arg}")).unwrap(),
            vec!["echo".to_string(), "a b \"c".to_string()]
        );
        assert!(matches!(
            program_args("echo \"x"),
            Err(ProgramError::Parse(_))
        ));
        assert_eq!(program_args("").unwrap(), Vec::<String>::new());
    }

    fn fields(template: &str, output: &str, sep: Option<&str>) -> Result<Vec<String>, SplitError> {
        split_output(template, output, sep).map(|v| v.iter().map(|t| expand(t)).collect())
    }

    #[test]
    fn output_splits_per_placeholder() {
        assert_eq!(fields("echo {}", " a b \n", None).unwrap(), vec!["a b"]);
        assert_eq!(
            fields("{} {}", "a  b  c\n", None).unwrap(),
            vec!["a", "b  c"]
        );
        assert_eq!(fields("{1}{0}", "a b", None).unwrap(), vec!["a", "b"]);
        assert_eq!(fields("{0}{0}", "a b", None).unwrap(), vec!["a b"]);
        assert_eq!(fields("{q}-{p}", "a b", None).unwrap(), vec!["a b"]);
        assert_eq!(fields("{1}{0}", "a,b", Some(",")).unwrap(), vec!["a", "b"]);
        assert_eq!(fields("{}{}", ",b\n", Some(",")).unwrap(), vec!["", "b"]);
        assert_eq!(fields("{}{}", "a  b", Some(" ")).unwrap(), vec!["a", " b"]);
        assert_eq!(
            fields("{}{}", "a", None),
            Err(SplitError::Index("expected 2 fields, got 1".to_string()))
        );
        assert_eq!(
            fields("{99999999999999999999}", "a b", None),
            Err(SplitError::Index(
                "expected 100000000000000000000 fields, got 2".to_string()
            ))
        );
        assert_eq!(
            fields("{²}", "a b", None),
            Err(SplitError::Value(
                "invalid literal for int() with base 10: '²'".to_string()
            ))
        );
        assert!(matches!(fields("{", "a", None), Err(SplitError::Value(_))));
        // Arabic-Indic digits count as their number
        assert_eq!(fields("{١}", "a b", None).unwrap(), vec!["a", "b"]);
    }

    #[test]
    fn counts_compare_as_numbers() {
        assert_eq!(Count::after("9").0, "10");
        assert_eq!(Count::after("0099").0, "100");
        assert_eq!(Count::after("0").0, "1");
        assert!(Count::of(9) < Count::of(10));
        assert!(Count::after("99999999999999999999") > Count::of(usize::MAX));
    }
}
