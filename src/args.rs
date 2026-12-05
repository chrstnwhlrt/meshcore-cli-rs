//! Command line arguments, parsed like Python's `getopt.getopt`.
//!
//! The reference uses
//! `getopt.getopt(argv, "a:d:s:ht:p:b:fjDhvSlT:Pc:Crqi", ["pin="])`: short
//! options may be combined (`-jD`), an option argument is either the rest of
//! the word (`-s/dev/ttyUSB0`) or the next word, and parsing stops at the
//! first word that is not an option. A long option takes its argument after
//! `=` or as the next word, and any start of its name will do (`--pi 1234`).
//! Everything after the options is the list of commands, which keep their
//! own dash options (`msg -a Bob hi`).

use std::fmt;

/// Option letters that take an argument.
const WITH_ARGUMENT: &[char] = &['a', 'd', 's', 't', 'p', 'b', 'T', 'c'];
/// Option letters without argument.
const FLAGS: &[char] = &['h', 'f', 'j', 'D', 'v', 'S', 'l', 'P', 'C', 'r', 'q', 'i'];
/// Long options, with `=` when they take an argument; none takes an
/// optional one (`=?`).
const LONG_OPTIONS: &[&str] = &["pin="];

/// An option as getopt gives it: a letter (`-a`) or a long name (`--pin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opt {
    /// `-a`.
    Short(char),
    /// `--pin`, by its full name.
    Long(&'static str),
}

/// A parsing error, worded like Python's `GetoptError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetoptError(pub String);

impl fmt::Display for GetoptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GetoptError {}

/// Parsed options (option and argument, in order) and remaining arguments.
pub type Parsed = (Vec<(Opt, String)>, Vec<String>);

/// Parses `argv` into options (in order) and the remaining arguments.
///
/// # Errors
///
/// Returns an error for unknown options or a missing option argument.
pub fn getopt(argv: &[String]) -> Result<Parsed, GetoptError> {
    let mut opts = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        if arg == "--" {
            i += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            // do_longs: the argument after "=", else the next word
            let (name, mut value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (long, None),
            };
            let (with_argument, name) = long_has_args(name)?;
            if with_argument {
                if value.is_none() {
                    i += 1;
                    let next = argv
                        .get(i)
                        .cloned()
                        .ok_or_else(|| GetoptError(format!("option --{name} requires argument")))?;
                    value = Some(next);
                }
            } else if value.is_some() {
                return Err(GetoptError(format!(
                    "option --{name} must not have an argument"
                )));
            }
            opts.push((Opt::Long(name), value.unwrap_or_default()));
            i += 1;
            continue;
        }
        let letters: Vec<char> = arg[1..].chars().collect();
        let mut j = 0;
        while j < letters.len() {
            let letter = letters[j];
            if WITH_ARGUMENT.contains(&letter) {
                let rest: String = letters[j + 1..].iter().collect();
                let value = if rest.is_empty() {
                    i += 1;
                    argv.get(i)
                        .cloned()
                        .ok_or_else(|| GetoptError(format!("option -{letter} requires argument")))?
                } else {
                    rest
                };
                opts.push((Opt::Short(letter), value));
                break;
            } else if FLAGS.contains(&letter) {
                opts.push((Opt::Short(letter), String::new()));
                j += 1;
            } else {
                return Err(GetoptError(format!("option -{letter} not recognized")));
            }
        }
        i += 1;
    }
    Ok((opts, argv[i.min(argv.len())..].to_vec()))
}

/// Python's `long_has_args`: whether the long option that `name` starts
/// takes an argument, and its full name.
fn long_has_args(name: &str) -> Result<(bool, &'static str), GetoptError> {
    let possibilities: Vec<&'static str> = LONG_OPTIONS
        .iter()
        .copied()
        .filter(|option| option.starts_with(name))
        .collect();
    if possibilities.is_empty() {
        return Err(GetoptError(format!("option --{name} not recognized")));
    }
    if let Some(exact) = possibilities.iter().find(|&&option| option == name) {
        return Ok((false, exact));
    }
    if let Some(exact) = possibilities
        .iter()
        .find_map(|option| option.strip_suffix('=').filter(|&full| full == name))
    {
        return Ok((true, exact));
    }
    let [only] = possibilities[..] else {
        return Err(GetoptError(format!("option --{name} not a unique prefix")));
    };
    Ok(match only.strip_suffix('=') {
        Some(full) => (true, full),
        None => (false, only),
    })
}

/// Serial port options given as `-s <port>:rts=..,dtr=..,baud=..`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SerialSpec {
    /// Device path.
    pub port: String,
    /// Forced DTR level.
    pub dtr: Option<bool>,
    /// Forced RTS level.
    pub rts: Option<bool>,
    /// Baud rate override, any whole number like the reference's `int()`;
    /// one no serial port takes fails when connecting.
    pub baudrate: Option<i64>,
    /// Problems found while parsing, reported by the caller.
    pub errors: Vec<String>,
}

/// Parses the argument of `-s`.
#[must_use]
pub fn parse_serial_spec(arg: &str) -> SerialSpec {
    let Some((port, options)) = arg.split_once(':') else {
        return SerialSpec {
            port: arg.to_string(),
            ..SerialSpec::default()
        };
    };
    let mut spec = SerialSpec {
        port: port.to_string(),
        ..SerialSpec::default()
    };
    for opt in options.split(',') {
        // opt.split('=')[1] in the reference: the text up to a second '='
        let mut parts = opt.split('=');
        let name = crate::util::py::strip(&parts.next().unwrap_or("").to_lowercase()).to_string();
        let value = parts.next();
        let flag = |v: &str| matches!(v.to_lowercase().as_str(), "true" | "1" | "on");
        match (name.as_str(), value) {
            ("dtr", Some(v)) => spec.dtr = Some(flag(v)),
            ("rts", Some(v)) => spec.rts = Some(flag(v)),
            ("baudrate" | "baud" | "b", Some(v)) => match crate::util::py::int(v, 10) {
                Ok(b) => spec.baudrate = Some(b),
                Err(e) => spec.errors.push(format!("Bad option format {opt}: {e}")),
            },
            ("dtr" | "rts" | "baudrate" | "baud" | "b", None) => {
                spec.errors
                    .push(format!("Bad option format {opt}: list index out of range"));
            }
            _ => spec
                .errors
                .push(format!("Unrecognized serial option {opt}")),
        }
    }
    spec
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_string()).collect()
    }

    #[test]
    fn combined_flags_and_arguments() {
        let (opts, rest) = getopt(&v(&["-jD", "-s/dev/ttyUSB0", "-b", "9600", "infos"])).unwrap();
        assert_eq!(
            opts,
            vec![
                (Opt::Short('j'), String::new()),
                (Opt::Short('D'), String::new()),
                (Opt::Short('s'), "/dev/ttyUSB0".to_string()),
                (Opt::Short('b'), "9600".to_string())
            ]
        );
        assert_eq!(rest, v(&["infos"]));
    }

    #[test]
    fn stops_at_first_command() {
        let (opts, rest) = getopt(&v(&["-s", "x", "msg", "-a", "Bob", "hi"])).unwrap();
        assert_eq!(opts, vec![(Opt::Short('s'), "x".to_string())]);
        assert_eq!(rest, v(&["msg", "-a", "Bob", "hi"]));
    }

    #[test]
    fn flag_followed_by_argument_option() {
        let (opts, rest) = getopt(&v(&["-js", "/dev/ttyACM0"])).unwrap();
        assert_eq!(
            opts,
            vec![
                (Opt::Short('j'), String::new()),
                (Opt::Short('s'), "/dev/ttyACM0".to_string())
            ]
        );
        assert_eq!(rest, Vec::<String>::new());
    }

    #[test]
    fn double_dash_ends_options() {
        let (opts, rest) = getopt(&v(&["-i", "--", "-x"])).unwrap();
        assert_eq!(opts, vec![(Opt::Short('i'), String::new())]);
        assert_eq!(rest, v(&["-x"]));
    }

    #[test]
    fn errors() {
        assert_eq!(
            getopt(&v(&["-x"])).unwrap_err().0,
            "option -x not recognized"
        );
        assert_eq!(
            getopt(&v(&["-s"])).unwrap_err().0,
            "option -s requires argument"
        );
        assert_eq!(
            getopt(&v(&["--long"])).unwrap_err().0,
            "option --long not recognized"
        );
        // the name before "=", as Python reports it
        assert_eq!(
            getopt(&v(&["--long=5"])).unwrap_err().0,
            "option --long not recognized"
        );
        assert_eq!(
            getopt(&v(&["--pinx", "1"])).unwrap_err().0,
            "option --pinx not recognized"
        );
        assert_eq!(
            getopt(&v(&["-j", "--pi"])).unwrap_err().0,
            "option --pin requires argument"
        );
        assert_eq!(
            getopt(&v(&["---"])).unwrap_err().0,
            "option --- not recognized"
        );
    }

    #[test]
    fn long_option_like_python() {
        let pin = |value: &str| (Opt::Long("pin"), value.to_string());
        for (argv, value) in [
            (&["--pin", "123456"][..], "123456"),
            (&["--pin=123456"][..], "123456"),
            (&["--p", "12"][..], "12"),
            (&["--pi=1=2"][..], "1=2"),
            (&["--pin="][..], ""),
            (&["--pin", "-j"][..], "-j"),
            // an empty name is a start of every long name
            (&["--=7"][..], "7"),
        ] {
            let (opts, rest) = getopt(&v(argv)).unwrap();
            assert_eq!(opts, vec![pin(value)], "{argv:?}");
            assert!(rest.is_empty(), "{argv:?}");
        }
        let (opts, rest) = getopt(&v(&["-P", "--pin", "1", "-js", "x", "infos"])).unwrap();
        assert_eq!(
            opts,
            vec![
                (Opt::Short('P'), String::new()),
                pin("1"),
                (Opt::Short('j'), String::new()),
                (Opt::Short('s'), "x".to_string()),
            ]
        );
        assert_eq!(rest, v(&["infos"]));
    }

    #[test]
    fn serial_options() {
        let spec = parse_serial_spec("/dev/ttyUSB0:dtr=off,rts=1,baud=57600");
        assert_eq!(spec.port, "/dev/ttyUSB0");
        assert_eq!(spec.dtr, Some(false));
        assert_eq!(spec.rts, Some(true));
        assert_eq!(spec.baudrate, Some(57600));
        assert_eq!(spec.errors, Vec::<String>::new());

        let spec = parse_serial_spec("/dev/x:foo=1");
        assert_eq!(
            spec.errors,
            vec!["Unrecognized serial option foo=1".to_string()]
        );

        assert_eq!(parse_serial_spec("COM3").port, "COM3");

        // messages of the reference's ValueError and IndexError
        assert_eq!(
            parse_serial_spec("/dev/x:baud=fast").errors,
            vec!["Bad option format baud=fast: invalid literal for int() with base 10: 'fast'"]
        );
        assert_eq!(
            parse_serial_spec("/dev/x:dtr").errors,
            vec!["Bad option format dtr: list index out of range"]
        );
        assert_eq!(parse_serial_spec("/dev/x:dtr=1=2").dtr, Some(true));
        // any whole number, like int(); the port refuses it when connecting
        let spec = parse_serial_spec("/dev/x:baud=-5");
        assert_eq!((spec.baudrate, spec.errors.len()), (Some(-5), 0));
    }
}
