// build.rs uses this file too, so it can't use anything from the rest of the crate.

use std::collections::BTreeSet;
use std::fmt;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::str::FromStr;

/// A port, or several consecutive ones.
///
/// ```
/// use killport::PortRange;
///
/// assert_eq!("8080".parse(), Ok(PortRange::from(8080)));
/// assert_eq!("3000-3010".parse(), Ok(PortRange::from(3000..=3010)));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PortRange {
    first: u16,
    last: u16,
}

impl PortRange {
    /// All ports that can be in use.
    pub const ALL: Self = Self {
        first: 1,
        last: u16::MAX,
    };

    /// Whether `port` is one of them.
    pub fn contains(self, port: u16) -> bool {
        (self.first..=self.last).contains(&port)
    }

    /// How many ports these are.
    pub fn count(self) -> usize {
        (self.first..=self.last).count()
    }

    /// Makes sure that these are ports that can be in use.
    pub(crate) fn check(self) -> Result<Self, ParsePortError> {
        if self.first == 0 || self.last == 0 {
            Err(ParsePortError(Problem::OutOfRange))
        } else if self.first > self.last {
            Err(ParsePortError(Problem::Reversed))
        } else {
            Ok(self)
        }
    }
}

impl From<u16> for PortRange {
    fn from(port: u16) -> Self {
        Self::from(port..=port)
    }
}

impl From<RangeInclusive<u16>> for PortRange {
    fn from(ports: RangeInclusive<u16>) -> Self {
        let (first, last) = ports.into_inner();
        Self { first, last }
    }
}

impl fmt::Display for PortRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.first == self.last {
            write!(f, "{}", self.first)
        } else {
            write!(f, "{}-{}", self.first, self.last)
        }
    }
}

/// The text doesn't say which ports are meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsePortError(Problem);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Problem {
    OutOfRange,
    Reversed,
    NotListed,
    NoList(String),
    Ambiguous(BTreeSet<u16>),
}

impl fmt::Display for ParsePortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = services_file();
        let file = file.display();
        match &self.0 {
            Problem::OutOfRange => write!(f, "ports go from 1 to 65535"),
            Problem::Reversed => write!(f, "the range ends before it starts"),
            Problem::NotListed => write!(
                f,
                "this isn't a port, a range such as 3000-3010, or a name from {file}"
            ),
            Problem::NoList(error) => write!(
                f,
                "this isn't a port or a range such as 3000-3010, and it can't be looked up in \
                 {file}: {error}"
            ),
            Problem::Ambiguous(ports) => {
                let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
                write!(
                    f,
                    "this name stands for several ports: {}",
                    ports.join(", ")
                )
            }
        }
    }
}

impl std::error::Error for ParsePortError {}

impl FromStr for PortRange {
    type Err = ParsePortError;

    /// Accepts a port such as `3000` or `:3000`, a range such as `3000-3010`, or the name
    /// of a service, such as `http`. Names are looked up in the list of the system, which
    /// is `/etc/services` on most of them.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.strip_prefix(':').unwrap_or(text);
        let is_number =
            |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        let port = |text: &str| {
            let port: Result<u16, _> = text.parse();
            port.map_err(|_| ParsePortError(Problem::OutOfRange))
        };
        if is_number(text) {
            return Self::from(port(text)?).check();
        }
        match text.split_once('-') {
            Some((first, last)) if is_number(first) && is_number(last) => {
                Self::from(port(first)?..=port(last)?).check()
            }
            _ => {
                let services = std::fs::read(services_file())
                    .map_err(|e| ParsePortError(Problem::NoList(e.to_string())))?;
                find_service(&String::from_utf8_lossy(&services), text).map(Self::from)
            }
        }
    }
}

/// The list that has the names of ports.
fn services_file() -> PathBuf {
    if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(windows).join(r"System32\drivers\etc\services")
    } else {
        "/etc/services".into()
    }
}

/// Finds the port that belongs to `name` in the text of a list such as `/etc/services`.
fn find_service(services: &str, name: &str) -> Result<u16, ParsePortError> {
    // http    80/tcp    www www-http    # World Wide Web HTTP
    let port = |line: &str| {
        let mut words = line.split('#').next()?.split_whitespace();
        let official_name = words.next()?;
        let (port, protocol) = words.next()?.split_once('/')?;
        let mut names = words.chain([official_name]);
        let is_match = names.any(|known| known.eq_ignore_ascii_case(name));
        let port = port.parse().ok().filter(|port| *port != 0)?;
        (is_match && ["tcp", "udp"].contains(&protocol)).then_some(port)
    };
    let ports: BTreeSet<u16> = services.lines().filter_map(port).collect();
    match ports.first() {
        None => Err(ParsePortError(Problem::NotListed)),
        Some(port) if ports.len() == 1 => Ok(*port),
        // It's safer to ask than to kill what uses all of them.
        Some(_) => Err(ParsePortError(Problem::Ambiguous(ports))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_and_ranges_can_be_parsed() {
        let parse = |text: &str| match text.parse::<PortRange>() {
            Ok(ports) => format!("{ports} ({})", ports.count()),
            Err(e) => e.to_string(),
        };
        assert_eq!(parse("1"), "1 (1)");
        assert_eq!(parse("65535"), "65535 (1)");
        assert_eq!(parse("0080"), "80 (1)");
        assert_eq!(parse(":3000"), "3000 (1)");
        assert_eq!(parse("3000-3010"), "3000-3010 (11)");
        assert_eq!(parse("3000-3000"), "3000 (1)");
        assert_eq!(parse("1-65535"), "1-65535 (65535)");
        for text in ["0", "65536", "99999999999999999999", "0-10", "1-65536"] {
            assert_eq!(parse(text), "ports go from 1 to 65535", "{text:?}");
        }
        assert_eq!(parse("3010-3000"), "the range ends before it starts");
        for text in [
            "", ":", "-", "3000-", "-3000", "1-2-3", "1..3", "+80", "::80",
        ] {
            let error = parse(text);
            assert!(error.starts_with("this isn't a port"), "{text:?}: {error}");
        }
    }

    #[test]
    fn ranges_contain_their_ends() {
        let ports = PortRange::from(3000..=3010);
        assert!(ports.contains(3000) && ports.contains(3010));
        assert!(!ports.contains(2999) && !ports.contains(3011));
        assert!(!PortRange::ALL.contains(0));
        assert!(PortRange::ALL.contains(1) && PortRange::ALL.contains(65535));
    }

    #[test]
    fn names_are_looked_up() {
        let services = "\
# The names of ports
http             80/udp     www www-http # World Wide Web HTTP
http             80/tcp     www www-http # World Wide Web HTTP
https\t443/tcp
3com-tsmux      106/tcp
shell           514/tcp     cmd
syslog          514/udp
rtmp              1/ddp
rtmp           1935/tcp
http-alt        591/tcp
http-alt       8008/tcp
http-alt       8080/tcp # Same as webcache
spr-itunes        0/tcp
broken
broken too/many
";
        let find = |name| match find_service(services, name) {
            Ok(port) => port.to_string(),
            Err(e) => e.to_string(),
        };
        for (name, port) in [
            ("http", "80"),
            ("HTTP", "80"),
            ("www-http", "80"),
            ("https", "443"),
            ("3com-tsmux", "106"),
            ("cmd", "514"),
            ("rtmp", "1935"),
            (
                "http-alt",
                "this name stands for several ports: 591, 8008, 8080",
            ),
        ] {
            assert_eq!(find(name), port, "{name}");
        }
        for name in [
            "",
            "webcache",
            "World",
            "#",
            "80/tcp",
            "spr-itunes",
            "broken",
        ] {
            assert!(find(name).starts_with("this isn't a port"), "{name}");
        }
    }
}
