// build.rs uses this file too, so it can't use anything from the rest of the crate.

use std::fmt;
use std::str::FromStr;

/// Where to look for what uses a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum Mode {
    /// Processes and containers.
    #[default]
    Auto,
    /// Processes only.
    Process,
    /// Containers only.
    ///
    /// If killport runs in a container that can use the Docker of its host, this is the only
    /// mode that finds the containers of the host.
    Container,
}

impl Mode {
    /// The names of all modes.
    pub const NAMES: &[&str] = &["auto", "process", "container"];
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Mode::Auto => "auto",
            Mode::Process => "process",
            Mode::Container => "container",
        })
    }
}

/// The text isn't the name of a [`Mode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseModeError(());

impl fmt::Display for ParseModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the modes are {}", Mode::NAMES.join(", "))
    }
}

impl std::error::Error for ParseModeError {}

impl FromStr for Mode {
    type Err = ParseModeError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        [Mode::Auto, Mode::Process, Mode::Container]
            .into_iter()
            .find(|mode| mode.to_string() == name)
            .ok_or(ParseModeError(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_can_be_parsed() {
        for name in Mode::NAMES {
            assert_eq!(name.parse::<Mode>().unwrap().to_string(), *name);
        }
        let error = "Auto".parse::<Mode>().unwrap_err();
        assert_eq!(error.to_string(), "the modes are auto, process, container");
    }
}
