//! Exit codes of the program, which are those of the reference: 0 when the
//! commands ran, 1 for wrong options, a failed connection or a word that is
//! no command, 130 after Ctrl-C, 143 after SIGTERM.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};

const PROGRAM: &str = env!("CARGO_BIN_EXE_meshcore-cli-rs");

/// The program with a home of its own, so that no init script and no history
/// of the user gets in.
fn program(args: &[&str]) -> Command {
    at_home(Command::new(PROGRAM), args)
}

fn at_home(mut command: Command, args: &[&str]) -> Command {
    command
        .args(args)
        .env("HOME", env!("CARGO_TARGET_TMPDIR"))
        .stdin(Stdio::null());
    command
}

fn run(args: &[&str]) -> (Option<i32>, String) {
    let output = program(args).output().expect("the program runs");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    (output.status.code(), text)
}

/// A companion that answers what the program asks at its start (`APP_START`
/// and the device query) and refuses the rest. Returns its port.
fn companion() -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
    let port = listener.local_addr().expect("the port").port();
    std::thread::spawn(move || {
        for link in listener.incoming().flatten() {
            std::thread::spawn(move || answer(link));
        }
    });
    port.to_string()
}

/// Reads frames (`<`, length, payload) and answers each until the end.
fn answer(mut link: TcpStream) {
    let mut head = [0; 3];
    while link.read_exact(&mut head).is_ok() {
        let mut payload = vec![0; usize::from(u16::from_le_bytes([head[1], head[2]]))];
        if link.read_exact(&mut payload).is_err() {
            return;
        }
        let reply = match payload.first() {
            // self info: type, power, key, position, settings, radio, name
            Some(1) => {
                let mut info = vec![5, 1, 22, 22];
                info.extend([0x22; 32]);
                info.extend([0; 12]);
                info.extend(869_618_u32.to_le_bytes());
                info.extend(62_500_u32.to_le_bytes());
                info.extend([7, 5]);
                info.extend(b"TestNode");
                info
            }
            // device info: firmware 14, sizes, PIN, build date, model, version
            Some(22) => {
                let mut info = vec![13, 14, 175, 8];
                info.extend([0; 4]);
                info.extend([b"15 Oct 2026\0".as_slice(), &[0; 40], b"v1.19.0", &[0; 13]].concat());
                info.extend([0, 0]);
                info
            }
            // unsupported command
            _ => vec![1, 1],
        };
        let size = u16::try_from(reply.len()).expect("a short reply");
        let frame = [b">", size.to_le_bytes().as_slice(), &reply].concat();
        if link.write_all(&frame).is_err() {
            return;
        }
    }
}

#[test]
fn help_and_version_end_with_0() {
    assert_eq!(run(&["-h"]).0, Some(0));
    assert_eq!(run(&["-v"]).0, Some(0));
}

#[test]
fn wrong_options_end_with_1() {
    for args in [
        &["--not-an-option"][..],
        &["-t"],
        &["-b", "abc", "infos"],
        &["-r", "ver"],
    ] {
        assert_eq!(run(args).0, Some(1), "{args:?}");
    }
}

#[test]
fn a_failed_connection_ends_with_1() {
    // a port that was free a moment ago
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
    let port = listener.local_addr().expect("the port").port().to_string();
    drop(listener);
    assert_eq!(run(&["-t", "127.0.0.1", "-p", &port, "infos"]).0, Some(1));
    assert_eq!(run(&["-s", "/nonexistent/port", "infos"]).0, Some(1));
}

#[test]
fn commands_decide_the_exit_code() {
    let port = companion();
    let connect = ["-q", "-t", "127.0.0.1", "-p", &port];
    let cases: [(&[&str], i32, &str); 5] = [
        (&["echo", "a", "echo", "b"], 0, "a\nb\n"),
        // an error of a command is none of the program
        (&["echo", "a", "msg"], 0, "a\n"),
        (&["echo", "a", "bogus", "echo", "b"], 1, "a\n"),
        // no chat mode after a word that is no command
        (&["-i", "bogus"], 1, ""),
        (&["bogus", "chat"], 1, ""),
    ];
    for (args, code, text) in cases {
        let result = run(&[&connect[..], args].concat());
        assert_eq!(result, (Some(code), text.to_string()), "{args:?}");
    }
}

/// The [`program`] with SIGINT as a terminal starts it. A shell without job
/// control lets what it runs in the background ignore the signal, the tests and
/// what they start too, and the program then leaves it ignored. Only GNU's
/// `env` changes that; without it the program starts as it is.
#[cfg(unix)]
fn program_with_sigint(args: &[&str]) -> Command {
    let option = "--default-signal=INT";
    let known = Command::new("env").args([option, "true"]).output();
    if !known.is_ok_and(|output| output.status.success()) {
        return program(args);
    }
    let mut command = Command::new("env");
    command.args([option, PROGRAM]);
    at_home(command, args)
}

/// Starts the program with open input, waits until it printed "start" and
/// sends it a signal.
#[cfg(unix)]
fn signalled(signal: &str, args: &[&str]) -> (Child, BufReader<std::process::ChildStdout>) {
    let port = companion();
    let connect = ["-q", "-t", "127.0.0.1", "-p", &port, "echo", "start"];
    let mut child = program_with_sigint(&[&connect[..], args].concat())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the program starts");
    let mut output = BufReader::new(child.stdout.take().expect("a pipe"));
    let mut line = String::new();
    output.read_line(&mut line).expect("the first line");
    assert_eq!(line, "start\n");
    // the command after it has to be running
    std::thread::sleep(std::time::Duration::from_secs(2));
    // the kill utility sends it without unsafe code
    let sent = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success());
    (child, output)
}

#[cfg(unix)]
#[test]
fn signals_tell_their_number() {
    for (signal, code, text) in [("-INT", 130, "\nExited cleanly\n"), ("-TERM", 143, "")] {
        let (mut child, mut output) = signalled(signal, &["sleep", "60", "echo", "after"]);
        let mut rest = String::new();
        output.read_to_string(&mut rest).expect("the rest");
        assert_eq!(rest, text);
        assert_eq!(child.wait().expect("the end").code(), Some(code));
    }
}

#[cfg(unix)]
#[test]
fn ctrl_c_at_a_prompt_ends_only_the_prompt() {
    let (mut child, mut output) = signalled("-INT", &["wait_key", "echo", "one", "wait_key"]);
    let mut line = String::new();
    output.read_line(&mut line).expect("the next line");
    assert_eq!(line, "one\n");
    // the line the first prompt was waiting for goes to the second one
    let mut input = child.stdin.take().expect("a pipe");
    input.write_all(b"\n").expect("the input is read");
    let mut rest = String::new();
    output.read_to_string(&mut rest).expect("the rest");
    assert_eq!(rest, "");
    assert_eq!(child.wait().expect("the end").code(), Some(0));
}
