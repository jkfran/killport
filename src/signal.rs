// build.rs uses this file too, so it can't use anything from the rest of the crate.

use std::fmt;
use std::str::FromStr;

/// The signals that killport knows. Not every system has all of them.
const NAMES: [&str; 33] = [
    "SIGHUP",
    "SIGINT",
    "SIGQUIT",
    "SIGILL",
    "SIGTRAP",
    "SIGABRT",
    "SIGBUS",
    "SIGFPE",
    "SIGKILL",
    "SIGUSR1",
    "SIGSEGV",
    "SIGUSR2",
    "SIGPIPE",
    "SIGALRM",
    "SIGTERM",
    "SIGCHLD",
    "SIGCONT",
    "SIGSTOP",
    "SIGTSTP",
    "SIGTTIN",
    "SIGTTOU",
    "SIGURG",
    "SIGXCPU",
    "SIGXFSZ",
    "SIGVTALRM",
    "SIGPROF",
    "SIGWINCH",
    "SIGIO",
    "SIGSYS",
    // Only on Linux
    "SIGPWR",
    "SIGSTKFLT",
    // Only on macOS
    "SIGEMT",
    "SIGINFO",
];

/// The numbers that mean the same signal on every system, according to POSIX.
///
/// Others don't have to. A 10 is a `SIGUSR1` on Linux, but a `SIGBUS` on macOS, and a
/// container runs Linux even if killport runs on a Mac.
const NUMBERS: [(&str, Signal); 7] = [
    ("1", Signal::HUP),
    ("2", Signal::INT),
    ("3", Signal::QUIT),
    ("6", Signal::ABRT),
    ("9", Signal::KILL),
    ("14", Signal("SIGALRM")),
    ("15", Signal::TERM),
];

/// A signal, such as `SIGTERM`.
///
/// ```
/// use killport::Signal;
///
/// for text in ["SIGTERM", "sigterm", "TERM", "15"] {
///     assert_eq!(text.parse(), Ok(Signal::TERM));
/// }
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Signal(&'static str);

impl Signal {
    /// `SIGKILL` ends a program immediately. It can't be ignored.
    pub const KILL: Self = Self("SIGKILL");
    /// `SIGTERM` asks a program to stop.
    pub const TERM: Self = Self("SIGTERM");
    /// `SIGINT` is what Ctrl+C sends.
    pub const INT: Self = Self("SIGINT");
    /// `SIGQUIT` asks a program to stop. Many write down their state for that.
    pub const QUIT: Self = Self("SIGQUIT");
    /// `SIGABRT` is what a program sends itself when something is wrong.
    pub const ABRT: Self = Self("SIGABRT");
    /// `SIGHUP` makes many servers reload their configuration, and ends other programs.
    pub const HUP: Self = Self("SIGHUP");

    /// The name of the signal, such as `"SIGTERM"`.
    pub fn name(self) -> &'static str {
        self.0
    }

    /// Whether this signal is meant to end the program that gets it.
    ///
    /// Programs are free to use the other signals for something else.
    pub fn ends_program(self) -> bool {
        [Self::KILL, Self::TERM, Self::INT, Self::QUIT, Self::ABRT].contains(&self)
    }
}

impl fmt::Debug for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.0)
    }
}

/// The text isn't a [`Signal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseSignalError {
    is_number: bool,
}

impl fmt::Display for ParseSignalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_number {
            "this number can mean something else on another system, so use the name"
        } else {
            "unknown signal, use a name such as SIGTERM"
        })
    }
}

impl std::error::Error for ParseSignalError {}

impl FromStr for Signal {
    type Err = ParseSignalError;

    /// Accepts a name with or without `SIG`, or a number.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if let Some((_, signal)) = NUMBERS.iter().find(|(number, _)| *number == text) {
            return Ok(*signal);
        }
        let name = text.to_ascii_uppercase();
        NAMES
            .into_iter()
            .find(|known| *known == name || known.strip_prefix("SIG") == Some(&name))
            .map(Signal)
            .ok_or_else(|| ParseSignalError {
                is_number: text.parse::<u8>().is_ok(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDING_SIGNALS: [Signal; 5] = [
        Signal::KILL,
        Signal::TERM,
        Signal::INT,
        Signal::QUIT,
        Signal::ABRT,
    ];

    #[test]
    fn names_can_be_parsed() {
        for name in NAMES {
            let signal = Signal(name);
            assert_eq!(name.parse(), Ok(signal));
            assert_eq!(name.to_lowercase().parse(), Ok(signal));
            assert_eq!(name["SIG".len()..].parse(), Ok(signal));
            assert_eq!(signal.to_string(), name);
        }
        for signal in ENDING_SIGNALS {
            assert_eq!(signal.name().parse(), Ok(signal));
        }
        for text in ["", "SIG", "SIGNOPE", "SIGSIGKILL", " SIGKILL", "-9"] {
            let error = text.parse::<Signal>().unwrap_err();
            assert_eq!(
                error.to_string(),
                "unknown signal, use a name such as SIGTERM",
                "{text:?}"
            );
        }
    }

    #[test]
    fn numbers_can_be_parsed() {
        assert_eq!("9".parse(), Ok(Signal::KILL));
        assert_eq!("15".parse(), Ok(Signal::TERM));
        for (_, signal) in NUMBERS {
            assert!(NAMES.contains(&signal.name()));
        }
        for text in ["0", "10", "30", "255"] {
            let error = text.parse::<Signal>().unwrap_err();
            assert_eq!(
                error.to_string(),
                "this number can mean something else on another system, so use the name",
                "{text:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn numbers_are_right() {
        for (number, signal) in NUMBERS {
            let real: nix::sys::signal::Signal = signal.name().parse().unwrap();
            assert_eq!(number, (real as i32).to_string());
        }
    }

    #[test]
    fn some_signals_end_a_program() {
        for signal in ENDING_SIGNALS {
            assert!(signal.ends_program(), "{signal}");
        }
        for name in ["SIGHUP", "SIGUSR1", "SIGCONT", "SIGSTOP", "SIGWINCH"] {
            let signal: Signal = name.parse().unwrap();
            assert!(!signal.ends_program(), "{signal}");
        }
    }
}
