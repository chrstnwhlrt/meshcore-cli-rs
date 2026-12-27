//! meshcore-cli-rs: command line interface to `MeshCore` companion radios,
//! a port of the Python meshcore-cli.

mod app;
mod args;
mod commands;
mod connect;
mod display;
mod editor;
mod handlers;
mod help;
mod history;
mod interactive;
mod output;
mod paths;
mod repeater;
mod signals;
mod timers;
mod unread;
mod util;

use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use log::LevelFilter;

use crate::app::{App, Settings, to_value, vint, vstr};
use crate::args::Opt;
use crate::output::{Logger, Sink};

/// How long the program waits for the connection to close and the handlers
/// to finish when it ends. Over BLE, `BlueZ` confirms a disconnect only once
/// the link is down, about 2 s later; the request is out long before and
/// `BlueZ` completes it alone.
const CLOSE_WAIT: Duration = Duration::from_millis(500);

/// How long the program waits at most for timers that go back to their
/// scope when it ends; another signal ends the wait at once.
const TIMERS_END_WAIT: Duration = Duration::from_secs(5);

/// The exit code after a signal, as a shell reports it for a program the
/// signal killed.
const fn signal_code(number: u8) -> u8 {
    128 + number
}

fn main() -> ExitCode {
    Logger::init();
    let mut argv = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(arg) => argv.push(arg),
            Err(arg) => {
                let arg = arg.display();
                return python_error(&format!("the argument '{arg}' is not UTF-8 text"));
            }
        }
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => return python_error(&e.to_string()),
    };
    let code = runtime.block_on(run_until_done(argv));
    // a prompt still waiting for input after Ctrl-C must not keep the
    // program alive; the reference exits at once
    runtime.shutdown_background();
    code
}

/// Ends the program after a signal it does not see, as while it waits for a
/// terminal or a pipe to take its output.
async fn end_blocked(session: Arc<OnceLock<Arc<App>>>, terminal: Arc<signals::Terminal>) {
    let number = signals::terminated().await;
    tokio::time::sleep(2 * CLOSE_WAIT).await;
    if let Some(app) = session.get() {
        let _ = tokio::time::timeout(CLOSE_WAIT, app.mc.disconnect()).await;
    }
    terminal.restore();
    std::process::exit(signal_code(number).into());
}

/// Ends the program after such a signal when no task goes on any more: one
/// that waits to print or log something can keep the runtime from seeing the
/// signal at all. This thread has a runtime of its own for it.
fn end_stuck(terminal: Arc<signals::Terminal>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build();
    if let Ok(runtime) = runtime {
        std::thread::spawn(move || {
            let number = runtime.block_on(signals::terminated());
            std::thread::sleep(4 * CLOSE_WAIT);
            terminal.restore();
            std::process::exit(signal_code(number).into());
        });
    }
}

/// Runs the program until it is done or a signal ends it, then closes the
/// connection.
async fn run_until_done(argv: Vec<String>) -> ExitCode {
    let session: Arc<OnceLock<Arc<App>>> = Arc::default();
    let terminal = Arc::new(signals::Terminal::save());
    tokio::spawn(end_blocked(Arc::clone(&session), Arc::clone(&terminal)));
    end_stuck(Arc::clone(&terminal));
    let mut signal = None;
    // timers are tasks of the commands' thread, as asyncio tasks are in the
    // reference: they run while the commands wait, never next to them
    let timers = tokio::task::LocalSet::new();
    let mut code = tokio::select! {
        // a signal that came while the program did not wait counts first
        biased;
        number = signals::ending() => {
            signal = Some(number);
            ExitCode::from(signal_code(number))
        }
        code = timers.run_until(run(argv, &session)) => code,
    };
    editor::close();
    // timers end with the commands, as asyncio.run cancels their tasks and
    // runs them to their end: one in the middle of its line goes back to
    // the scope there was, so that the device does not keep the timer's
    if let Some(app) = session.get() {
        // tasks that are ready go on first, as asyncio ends its round
        timers.run_until(tokio::task::yield_now()).await;
        tokio::select! {
            () = timers.run_until(app.timers.end_all()) => {}
            _ = signals::ending() => {}
            () = tokio::time::sleep(TIMERS_END_WAIT) => {}
        }
        app.timers.abort_all();
    }
    drop(timers);
    if signal == Some(signals::INTERRUPT) {
        // another signal ends the wait
        tokio::select! {
            () = interactive::processes_ended() => {}
            _ = signals::ending() => {}
        }
        if interactive::IN_LOOP.load(Ordering::Relaxed) {
            // the chat loop catches the cancellation in the reference, so
            // the program ends as after "quit"
            output::println("Exiting cli");
            code = ExitCode::SUCCESS;
        } else {
            output::println("\nExited cleanly");
        }
    }
    // closed however the program ends: BlueZ keeps a BLE link up after the
    // program is gone, and the device does not advertise while connected
    if let Some(app) = session.get() {
        let close = async { tokio::join!(app.handlers.close(), app.mc.disconnect()) };
        let _ = tokio::time::timeout(CLOSE_WAIT, close).await;
    } else if signal.is_some() {
        // a BLE link still being set up is closed by the library in the
        // background, which needs the runtime for a moment
        tokio::time::sleep(CLOSE_WAIT).await;
    }
    if terminal.restore() {
        // the prompt has also switched bracketed paste on
        output::write_stdout("\x1b[?2004l");
    }
    match (signal, output::stdout_error()) {
        // the reference is killed by the signal, before it says anything
        (Some(number), _) if number != signals::INTERRUPT => code,
        // the reference ends with this error
        (_, Some(error)) => {
            output::eprintln(&format!("Error: {error}"));
            ExitCode::FAILURE
        }
        _ => code,
    }
}

/// Reads an option value with `int()`, like the reference; whether the
/// number suits is found out when connecting.
fn int_option(value: &str) -> Result<i64, ExitCode> {
    util::py::int(value, 10).map_err(|e| python_error(&e))
}

/// Reads a time option with the reference's `parse_duration()`: seconds,
/// or with a unit `s`, `m`, `h` or `d`.
fn duration_option(value: &str) -> Result<f64, ExitCode> {
    util::py::parse_duration(value, 's').map_err(|e| python_error(&e))
}

/// Ends the program like the reference after an exception: `Error:` and
/// the message on stdout (the reference adds a traceback on stderr).
fn python_error(message: &str) -> ExitCode {
    output::println(&format!("Error: {message}"));
    ExitCode::FAILURE
}

/// Everything given on the command line.
#[allow(clippy::struct_excessive_bools)] // independent command line flags
struct Options {
    settings: Settings,
    json: bool,
    debug: bool,
    quiet: bool,
    force_interactive: bool,
    repeater_mode: bool,
    target: connect::Target,
    commands: Vec<String>,
}

/// Evaluates the options in order, like the reference does with getopt.
///
/// Returns `Err` with the exit code when the program is done (help,
/// version, listing, errors).
async fn parse_options(argv: &[String]) -> Result<Options, ExitCode> {
    let Ok((opts, commands)) = args::getopt(argv) else {
        output::println("Unrecognized option, use -h to get more help");
        output::print(&help::command_usage());
        return Err(ExitCode::FAILURE);
    };
    let mut o = Options {
        settings: Settings::default(),
        json: false,
        debug: false,
        quiet: false,
        force_interactive: false,
        repeater_mode: false,
        target: connect::Target {
            address: connect::default_address(),
            port: 5000,
            baudrate: 115_200,
            scan_timeout: 2.0,
            ..connect::Target::default()
        },
        commands,
    };
    for (opt, value) in opts {
        match opt {
            Opt::Short('i') => o.force_interactive = true,
            Opt::Short('c') => {
                if value == "off" {
                    o.settings.color = false;
                }
            }
            Opt::Short('C') => o.settings.classic = !o.settings.classic,
            Opt::Short('r') => o.repeater_mode = true,
            Opt::Short('a' | 'd') => o.target.address = value,
            Opt::Short('P') => o.target.pin = Some(connect::Pin::Ask),
            Opt::Long("pin") => o.target.pin = Some(connect::Pin::Given(value)),
            Opt::Short('s') => {
                let spec = args::parse_serial_spec(&value);
                for error in &spec.errors {
                    log::error!("{error}");
                }
                if let Some(baud) = spec.baudrate {
                    o.target.baudrate = baud;
                }
                // levels from an earlier -s stay unless given again
                if spec.dtr.is_some() {
                    o.target.dtr = spec.dtr;
                }
                if spec.rts.is_some() {
                    o.target.rts = spec.rts;
                }
                o.target.serial_port = Some(spec.port);
            }
            Opt::Short('b') => o.target.baudrate = int_option(&value)?,
            // host:port with exactly one colon, so an IPv6 address stays whole
            Opt::Short('t') => match value.split_once(':') {
                Some((host, port)) if !port.contains(':') => {
                    o.target.hostname = Some(host.to_string());
                    o.target.port_text = Some(port.to_string());
                }
                _ => o.target.hostname = Some(value),
            },
            Opt::Short('p') => {
                o.target.port = int_option(&value)?;
                o.target.port_text = None;
            }
            Opt::Short('j') => {
                o.json = true;
                o.settings.json_msgs = true;
            }
            Opt::Short('D') => o.debug = true,
            Opt::Short('h') => {
                output::println(&help::usage());
                return Err(ExitCode::SUCCESS);
            }
            Opt::Short('T') => o.target.scan_timeout = duration_option(&value)?,
            Opt::Short('v') => {
                output::println(&help::version());
                return Err(ExitCode::SUCCESS);
            }
            Opt::Short('f') => o.target.first_device = true,
            Opt::Short('q') => o.quiet = true,
            Opt::Short('l') => {
                connect::list_devices(o.target.scan_timeout, o.repeater_mode).await;
                return Err(ExitCode::SUCCESS);
            }
            Opt::Short('S') => {
                match connect::select_device(o.target.scan_timeout, o.repeater_mode).await {
                    Some(connect::Selection::Ble(address)) => o.target.address = address,
                    Some(connect::Selection::Serial(port)) => o.target.serial_port = Some(port),
                    None => return Err(ExitCode::FAILURE),
                }
            }
            Opt::Short(_) | Opt::Long(_) => {}
        }
    }
    Ok(o)
}

/// Runs an init script and prints its output.
///
/// # Errors
///
/// A script that cannot be read, or whose output cannot be written, ends the
/// program, as the exception does in the reference.
async fn run_init_script(
    app: &Arc<App>,
    path: &std::path::Path,
    json: bool,
) -> Result<(), ExitCode> {
    let mut sink = Sink::Stdout;
    let output = commands::process_script(app, &path.display().to_string(), json, &mut sink)
        .await
        .map_err(|e| python_error(&e))?;
    output::print(&output);
    if output::stdout_error().is_some() {
        return Err(ExitCode::FAILURE);
    }
    Ok(())
}

/// Runs the program; what is to be closed at its end goes to `session`.
async fn run(argv: Vec<String>, session: &OnceLock<Arc<App>>) -> ExitCode {
    let o = match parse_options(&argv).await {
        Ok(o) => o,
        Err(code) => return code,
    };

    if o.debug {
        Logger::set_level(LevelFilter::Debug);
    } else if o.json || o.quiet {
        Logger::set_level(LevelFilter::Error);
    }

    if o.repeater_mode {
        let Some(port) = o.target.serial_port.clone() else {
            log::error!("Repeater mode (-r) requires serial port (-s)");
            output::print(&help::command_usage());
            return ExitCode::FAILURE;
        };
        let (baudrate, color, commands) = (o.target.baudrate, o.settings.color, o.commands.clone());
        // a port that cannot be opened or stops working is a failed
        // connection (exit code 1)
        let connected =
            tokio::task::spawn_blocking(move || repeater::run(&port, baudrate, color, &commands))
                .await
                .unwrap_or(false);
        return if connected {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let Some(mc) = connect::connect(&o.target).await else {
        return ExitCode::FAILURE;
    };

    let app = Arc::new(App::new(mc, o.settings.clone()));
    let _ = session.set(app.clone());
    let _events = display::spawn_event_task(app.clone());
    app.mc.set_auto_update_contacts(true);
    app.mc.set_decrypt_channel_logs(true);

    let device = match app.mc.send_device_query().await {
        Ok(device) => to_value(&device),
        Err(e) => {
            log::error!("Error while querying device: {e}");
            return ExitCode::FAILURE;
        }
    };

    let name = app.self_name();
    if paths::existing_config_dir().is_some() {
        app.state().message_log = Some(paths::message_log_file(&name));
    }
    let fw_ver = vint(&device, "fw ver");
    app.has_cli_cmd.store(fw_ver >= 14, Ordering::Relaxed);

    if o.json || o.quiet {
        Logger::set_level(if o.debug {
            LevelFilter::Debug
        } else {
            LevelFilter::Error
        });
    } else if fw_ver > 2 {
        log::info!(
            "Connected to {name} running on a {} ({fw_ver}) fw.",
            vstr(&device, "ver")
        );
    } else {
        log::info!("Connected to {name}.");
    }

    let init = paths::init_script();
    if !o.json && init.exists() {
        log::debug!("Executing init script : {}", init.display());
        if let Err(code) = run_init_script(&app, &init, o.json).await {
            return code;
        }
    }
    let init = paths::device_init_script(&name);
    if init.exists() {
        log::info!("Executing device init script : {}", init.display());
        if let Err(code) = run_init_script(&app, &init, o.json).await {
            return code;
        }
    } else {
        log::debug!("No device init script for {name}");
    }

    let mut force_interactive = o.force_interactive;
    if !o.commands.is_empty() {
        if o.commands
            .last()
            .is_some_and(|c| matches!(c.as_str(), "interactive" | "chat" | "im"))
        {
            force_interactive = true;
        }
        let mut sink = Sink::Stdout;
        if !commands::process_cmds(&app, &o.commands, o.json, &mut sink, "\n").await {
            log::error!(
                "Problem while executing {}",
                util::json::py_str_list(&o.commands)
            );
            // also instead of chat mode
            return ExitCode::FAILURE;
        }
    }

    if (o.commands.is_empty() || force_interactive)
        && output::stdout_error().is_none()
        && let Err(e) = interactive::interactive_loop(&app, o.json).await
    {
        return python_error(&e);
    }
    ExitCode::SUCCESS
}
