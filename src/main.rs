//! The `killport` command.

mod cli;
mod output;

use killport::{KillOptions, Killport, Method, Mode, PortRange, Signal};

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use cli::Args;
use log::{LevelFilter, error};
use output::Entry;
use std::io::{self, Write};
use std::process::ExitCode;

/// Something went wrong, or something still uses a port.
const FAILED: u8 = 1;
/// Nothing was found on one of the ports.
const NOT_FOUND: u8 = 2;

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            let _ = e.print();
            // clap would use 2 for mistakes, but that means "nothing found" here.
            return ExitCode::from(if e.use_stderr() { FAILED } else { 0 });
        }
    };
    set_up_log(&args);

    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            error!("{}", output::add_hint(e.kind(), &e.to_string()));
            ExitCode::from(FAILED)
        }
    }
}

fn parse_args() -> Result<Args, clap::Error> {
    let args = Args::try_parse()?;
    if args.graceful && args.timeout.is_some_and(|timeout| timeout.is_zero()) {
        // Windows can't ask a program to stop, but Docker can.
        let message = if cfg!(windows) {
            "with --graceful, the --timeout can't be 0, because containers need time to stop"
        } else {
            "with --graceful, the --timeout can't be 0, because programs need time to stop.\n\n  \
             Use --signal SIGTERM --timeout 0 to ask them to stop, without waiting for it"
        };
        return Err(Args::command().error(ErrorKind::ArgumentConflict, message));
    }
    let mut ranges = args.ports.iter();
    match ranges.find(|ports| ports.count() > cli::MAX_PORTS && !args.list) {
        Some(ports) => Err(Args::command().error(
            ErrorKind::ValueValidation,
            format!(
                "{ports} are too many ports to kill something on all of them. The limit is {}.\n\n  \
                 Use --list to see what uses them",
                cli::MAX_PORTS
            ),
        )),
        None => Ok(args),
    }
}

fn set_up_log(args: &Args) {
    let level = match i16::from(args.verbose) - i16::from(args.quiet) {
        ..=-2 => LevelFilter::Off,
        -1 => LevelFilter::Error,
        0 => LevelFilter::Warn,
        1 => LevelFilter::Info,
        2 => LevelFilter::Debug,
        3.. => LevelFilter::Trace,
    };
    // The details from other crates include all that Docker says about the containers, even the
    // passwords in their environment. Nobody expects that, so RUST_LOG has to ask for it.
    env_logger::builder()
        .filter_level(level.min(LevelFilter::Info))
        .filter_module("killport", level)
        .format(move |buffer, record| {
            let message = output::printable(&record.args().to_string());
            if level <= LevelFilter::Info {
                writeln!(buffer, "{message}")
            } else {
                writeln!(
                    buffer,
                    "[{}] {}: {message}",
                    record.target(),
                    record.level()
                )
            }
        })
        .init();
}

/// Does what the arguments say. Returns the exit code.
fn run(args: &Args) -> io::Result<u8> {
    let killport = Killport::new();
    let ports = match args.ports.as_slice() {
        [] => &[PortRange::ALL],
        ports => ports,
    };

    let entries: Vec<Entry> = if args.list {
        let listeners = killport.find(ports.iter().copied(), args.mode)?;
        listeners.into_iter().map(Entry::listed).collect()
    } else {
        let mut options = KillOptions::default();
        options.method = if args.graceful {
            Method::Graceful
        } else {
            Method::Signal(args.signal)
        };
        options.timeout = args.timeout;
        options.dry_run = args.dry_run;
        let results = killport.kill(ports.iter().copied(), args.mode, &options)?;
        let entry = |result| Entry::with_result(result, args.dry_run);
        results.into_iter().map(entry).collect()
    };

    let printed = if args.json {
        output::print_json(&entries)
    } else if args.list {
        output::print_table(&entries, ports, args.mode)
    } else {
        output::print_text(&entries, ports, args.mode, args.signal)
    };
    if let Err(e) = printed {
        // Nobody has to read all of it: "killport --list | head -5" is fine.
        if e.kind() != io::ErrorKind::BrokenPipe {
            let message = format!("Can't print the results: {e}");
            return Err(io::Error::new(e.kind(), message));
        }
    }

    Ok(if entries.iter().any(Entry::is_failed) {
        FAILED
    } else if !args.no_fail && ports.iter().any(|ports| !output::is_used(*ports, &entries)) {
        NOT_FOUND
    } else {
        0
    })
}
