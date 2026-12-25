//! The `killport` command-line utility is designed to kill processes
//! listening on specified ports.
//!
//! The utility accepts a list of port numbers as input and attempts to
//! terminate any processes listening on those ports.

use clap::Parser;
use log::error;
use log::LevelFilter;
use std::io::{Error, Write};
use std::process::exit;

use killport::cli::{service_descriptors, KillPortArgs};
use killport::killport::{Killport, Outcome};

fn main() {
    // Reset SIGPIPE to default behavior so piping output (e.g., `killport 8080 | head`)
    // exits silently instead of panicking with a broken pipe error.
    #[cfg(unix)]
    unsafe {
        nix::libc::signal(nix::libc::SIGPIPE, nix::libc::SIG_DFL);
    }

    // Parse command-line arguments
    let args = KillPortArgs::parse();

    // Set up logging environment
    let log_level = args
        .verbose
        .log_level()
        .map(|level| level.to_level_filter())
        .unwrap_or(LevelFilter::Off);

    env_logger::builder()
        .format(move |buf, record| {
            if log_level <= LevelFilter::Info {
                writeln!(buf, "{}", record.args())
            } else {
                // Default format for lower levels
                writeln!(
                    buf,
                    "[{}] {}: {}",
                    record.target(),
                    record.level(),
                    record.args()
                )
            }
        })
        .format_module_path(log_level == log::LevelFilter::Trace)
        .format_target(log_level == log::LevelFilter::Trace)
        .format_timestamp(Option::None)
        .filter_level(log_level)
        .init();

    let (service_type_singular, _service_type_plural) = service_descriptors(args.mode);

    // Create an instance of Killport
    let killport = Killport::with_real_deps().unwrap_or_else(|e| {
        error!("Failed to initialize: {}", e);
        exit(1);
    });

    // Attempt to kill processes listening on specified ports. A failing
    // port must not prevent the remaining ports from being processed.
    let mut any_not_found = false;
    let mut any_error = false;
    let mut report_error = |port: u16, err: Error| {
        error!("Port {}: {}", port, err);
        any_error = true;
    };

    let signal = &args.signal;
    let results =
        killport.kill_services_by_ports(&args.ports, signal.clone(), args.mode, args.dry_run);

    for result in results {
        let port = result.port;
        match result.targets {
            Ok(targets) if targets.is_empty() => {
                println!("No {} found using port {}", service_type_singular, port);
                any_not_found = true;
            }
            Ok(targets) => {
                for target in targets {
                    let name = format!("{} '{}'", target.target_type, target.name);
                    match target.outcome {
                        Ok(Outcome::Killed) => {
                            println!("Successfully killed {name} listening on port {port}")
                        }
                        Ok(Outcome::WouldKill) => {
                            println!("Would kill {name} listening on port {port}")
                        }
                        Ok(Outcome::Signaled) => {
                            println!("Sent {signal} to {name} listening on port {port}")
                        }
                        Ok(Outcome::StoppedListening) => println!(
                            "Stopped {name} from listening on port {port}, but it's still running"
                        ),
                        Err(err) => report_error(port, err),
                    }
                }
            }
            Err(err) => report_error(port, err),
        }
    }

    // Exit with the worst outcome across all ports:
    // error (1) > nothing found (2, unless --no-fail) > success (0).
    if any_error {
        exit(1);
    }
    if any_not_found && !args.no_fail {
        exit(2);
    }
}
