// build.rs uses this file too, so it can only use these parts of the crate.
use crate::{Mode, PortRange, Signal};

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{ArgAction, Parser, ValueHint};
use std::time::Duration;

/// How many ports a range can have if it isn't just listed. It's a protection against
/// typing errors.
pub const MAX_PORTS: usize = 1024;

/// Examples for the help and the man page.
pub const EXAMPLES: &str = "  \
  killport 3000               Kill what listens on port 3000
  killport 3000-3010 :8080    Kill what listens on any of these ports
  killport https              Kill what listens on the port of HTTPS
  killport --graceful 3000    Let it finish its work first, if that doesn't take too long
  killport --list             List all ports that are in use";

/// The meaning of the exit codes.
pub const EXIT_CODES: &str = "  \
  0  It worked
  1  Something went wrong, or something still uses a port
  2  Nothing uses one of the ports, or a whole range of them";

/// Kills the processes and containers that listen on a port
#[derive(Debug, Parser)]
#[command(
    name = "killport",
    version,
    after_help = format!("Examples:\n{EXAMPLES}\n\nExit codes:\n{EXIT_CODES}")
)]
pub struct Args {
    /// A port, a range such as 3000-3010, or the name of a service, such as http
    #[arg(
        value_name = "PORT",
        required_unless_present = "list",
        value_hint = ValueHint::Other
    )]
    pub ports: Vec<PortRange>,

    /// List what uses these ports, or any port, without killing it
    #[arg(
        short,
        long,
        conflicts_with_all = ["signal", "graceful", "timeout", "dry_run"]
    )]
    pub list: bool,

    /// Look for processes, containers, or both (auto)
    #[arg(
        short,
        long,
        value_parser = PossibleValuesParser::new(Mode::NAMES).try_map(|name| name.parse::<Mode>()),
        default_value_t
    )]
    pub mode: Mode,

    /// The signal to send, such as SIGTERM, TERM or 15
    #[arg(
        short,
        long,
        conflicts_with = "graceful",
        value_hint = ValueHint::Other,
        default_value_t = Signal::KILL
    )]
    pub signal: Signal,

    /// Send a SIGTERM first, and a SIGKILL to what is still running after the timeout. On
    /// Windows, only containers can finish their work first
    #[arg(long)]
    pub graceful: bool,

    /// How long to wait until everything has stopped, or 0 to not check it [default: 5, or 1
    /// for signals such as SIGHUP]
    #[arg(
        long,
        value_name = "SECONDS",
        value_parser = parse_seconds,
        value_hint = ValueHint::Other
    )]
    pub timeout: Option<Duration>,

    /// Show what would be killed, without killing it
    #[arg(long)]
    pub dry_run: bool,

    /// Don't treat it as a failure if nothing uses a port
    #[arg(long)]
    pub no_fail: bool,

    /// Print the results as JSON
    #[arg(long)]
    pub json: bool,

    /// Show what killport does. Repeat it for more details
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,

    /// Don't show warnings. Repeat it to hide errors, too
    #[arg(short, long, action = ArgAction::Count, conflicts_with = "verbose")]
    pub quiet: u8,
}

fn parse_seconds(text: &str) -> Result<Duration, &'static str> {
    let seconds = text.parse().ok();
    seconds
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .ok_or("this isn't a number of seconds")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use clap::error::ErrorKind;

    fn parse(arguments: &str) -> Result<Args, ErrorKind> {
        let arguments = ["killport"].into_iter().chain(arguments.split_whitespace());
        Args::try_parse_from(arguments).map_err(|e| e.kind())
    }

    #[test]
    fn the_definition_is_valid() {
        Args::command().debug_assert();
    }

    #[test]
    fn zsh_offers_options_after_a_port() {
        // build.rs corrects this. If this fails after an update of clap_complete, try it in zsh:
        // "killport 3000 --" and the Tab key.
        let completions = include_str!(concat!(env!("OUT_DIR"), "/completions/_killport"));
        assert!(completions.contains("'*:ports -- "), "{completions}");
    }

    #[test]
    fn ports_are_enough() {
        let args = parse("80 3000-3010 :8080").unwrap();
        assert_eq!(args.ports, [80.into(), (3000..=3010).into(), 8080.into()]);
        assert_eq!(args.mode, Mode::Auto);
        assert_eq!(args.signal, Signal::KILL);
        assert_eq!(args.timeout, None);
        assert!(!args.list && !args.graceful && !args.dry_run && !args.no_fail && !args.json);
        assert_eq!((args.verbose, args.quiet), (0, 0));
    }

    #[test]
    fn options_are_understood() {
        for arguments in [
            "80 --mode process --signal sigterm --verbose --verbose",
            "-m process -s TERM -vv 80",
            "-mprocess -s15 80 -vv",
        ] {
            let args = parse(arguments).unwrap();
            assert_eq!(args.ports, [80.into()], "{arguments}");
            assert_eq!(args.mode, Mode::Process, "{arguments}");
            assert_eq!(args.signal, Signal::TERM, "{arguments}");
            assert_eq!(args.verbose, 2, "{arguments}");
        }
        let args = parse("80 --graceful --timeout 2.5 --dry-run --no-fail --json -qq").unwrap();
        assert_eq!(args.timeout, Some(Duration::from_millis(2500)));
        assert!(args.graceful && args.dry_run && args.no_fail && args.json);
        assert_eq!(args.quiet, 2);
        assert_eq!(parse("80 --mode container").unwrap().mode, Mode::Container);
    }

    #[test]
    fn listing_works_without_ports() {
        assert_eq!(parse("--list").unwrap().ports, []);
        assert!(parse("-l 80 --json --mode process --no-fail").unwrap().list);
        assert_eq!(parse("").unwrap_err(), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn contradictions_are_rejected() {
        for arguments in [
            "80 --graceful --signal sigterm",
            "--list --graceful",
            "--list --signal sigterm",
            "--list --timeout 1",
            "--list --dry-run",
            "80 -v -q",
        ] {
            let error = parse(arguments).unwrap_err();
            assert_eq!(error, ErrorKind::ArgumentConflict, "{arguments}");
        }
    }

    #[test]
    fn mistakes_are_rejected() {
        for (arguments, expected) in [
            ("0", ErrorKind::ValueValidation),
            ("65536", ErrorKind::ValueValidation),
            ("no-such-service", ErrorKind::ValueValidation),
            ("-1", ErrorKind::UnknownArgument),
            ("80 --mode foo", ErrorKind::InvalidValue),
            ("80 --signal foo", ErrorKind::ValueValidation),
            ("80 --timeout foo", ErrorKind::ValueValidation),
            ("80 --timeout=-1", ErrorKind::ValueValidation),
            ("80 --timeout inf", ErrorKind::ValueValidation),
            ("80 --timeout nan", ErrorKind::ValueValidation),
        ] {
            assert_eq!(parse(arguments).unwrap_err(), expected, "{arguments}");
        }
    }
}
