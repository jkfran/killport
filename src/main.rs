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
    // This makes "killport --list | head" end quietly, instead of with a panic.
    #[cfg(unix)]
    // SAFETY: it's the default action, and there are no other threads yet.
    unsafe {
        nix::libc::signal(nix::libc::SIGPIPE, nix::libc::SIG_DFL);
    }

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
    env_logger::builder()
        .filter_level(level)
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
    } else if args.dry_run {
        let listeners = killport.find(ports.iter().copied(), args.mode)?;
        let signal = (!args.graceful).then_some(args.signal);
        let entry = |listener| Entry::planned(listener, signal);
        listeners.into_iter().map(entry).collect()
    } else {
        let mut options = KillOptions::default();
        options.method = if args.graceful {
            Method::Graceful
        } else {
            Method::Signal(args.signal)
        };
        options.timeout = args.timeout;
        let results = killport.kill(ports.iter().copied(), args.mode, &options)?;
        results.into_iter().map(Entry::done).collect()
    };

    let printed = if args.json {
        output::print_json(&entries)
    } else if args.list {
        output::print_table(&entries, ports, args.mode)
    } else {
        output::print_text(&entries, ports, args.mode, args.signal)
    };
    printed.map_err(|e| io::Error::new(e.kind(), format!("Can't print the results: {e}")))?;

    Ok(if entries.iter().any(Entry::is_failed) {
        FAILED
    } else if !args.no_fail && ports.iter().any(|ports| !output::is_used(*ports, &entries)) {
        NOT_FOUND
    } else {
        0
    })
}
