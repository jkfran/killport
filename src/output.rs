//! Shows the results.

use killport::{
    KillError, KillResult, Listener, Mode, Outcome, PortRange, Refusal, Service, Signal,
};

use log::{error, warn};
use serde::Serialize;
use std::io::{self, ErrorKind, Write};

/// What killport found on a port, and what happened to it. The fields are the ones that the
/// JSON output has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    port: u16,
    protocols: Vec<String>,
    r#type: &'static str,
    name: Option<String>,
    pid: Option<u32>,
    status: Status,
    error: Option<String>,
    /// How the text output calls it.
    #[serde(skip)]
    service: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Listening,
    WouldKill,
    WouldSignal,
    Killed,
    Signaled,
    StoppedListening,
    Failed,
}

impl Entry {
    /// Something that is only listed.
    pub fn listed(listener: Listener) -> Self {
        let (r#type, name, pid) = match &listener.service {
            Service::Process(process) => ("process", Some(process.name.clone()), Some(process.pid)),
            Service::Container(container) => ("container", Some(container.name.clone()), None),
            _ => ("process", None, None),
        };
        Self {
            port: listener.port,
            protocols: listener.protocols.iter().map(ToString::to_string).collect(),
            r#type,
            name,
            pid,
            status: Status::Listening,
            error: None,
            service: listener.service.to_string(),
        }
    }

    /// Something that killport has tried to kill, or would try to kill if this wasn't a dry run.
    pub fn with_result(result: KillResult, is_dry_run: bool) -> Self {
        let mut candidates = vec![];
        if let Service::Hidden { candidates: c, .. } = &result.listener.service {
            candidates.extend(c.iter().map(|process| (process.name.clone(), process.pid)));
        }
        let mut entry = Self::listed(result.listener);
        entry.status = match result.result {
            Ok(Outcome::Signaled) if is_dry_run => Status::WouldSignal,
            Ok(_) if is_dry_run => Status::WouldKill,
            Ok(Outcome::Signaled) => Status::Signaled,
            Ok(Outcome::StoppedListening) => Status::StoppedListening,
            Ok(_) => Status::Killed,
            Err(e) => {
                let error = explain(&entry.service, entry.pid, &e);
                entry.error = Some(error + &name_candidates(&candidates));
                Status::Failed
            }
        };
        entry
    }

    /// Whether this went wrong.
    pub fn is_failed(&self) -> bool {
        self.status == Status::Failed
    }

    fn describe(&self, signal: Signal) -> String {
        let Self { service, port, .. } = self;
        match self.status {
            Status::Listening => format!("Found {service} listening on port {port}"),
            Status::WouldKill => format!("Would kill {service} listening on port {port}"),
            Status::WouldSignal => {
                format!("Would send {signal} to {service} listening on port {port}")
            }
            Status::Killed => format!("Successfully killed {service} listening on port {port}"),
            Status::Signaled => format!("Sent {signal} to {service} listening on port {port}"),
            Status::StoppedListening => {
                // The system doesn't tell that about all processes.
                let but = self.pid.map_or("", |_| ", but it's still running");
                format!("Stopped {service} from listening on port {port}{but}")
            }
            Status::Failed => {
                let error = self.error.as_deref().unwrap_or_default();
                format!("Port {port}: {error}")
            }
        }
    }
}

/// Explains to the user why something still uses a port, and what to do about it.
fn explain(service: &str, pid: Option<u32>, error: &KillError) -> String {
    match error {
        KillError::Refused(Refusal::NoPermission) if is_root() => format!(
            "In use by {service}. In a container, root can only see it with the capability \
             SYS_PTRACE"
        ),
        KillError::Refused(Refusal::NoPermission) => {
            add_hint(ErrorKind::PermissionDenied, &format!("In use by {service}"))
        }
        KillError::Refused(Refusal::Unknown) if cfg!(windows) => format!(
            "In use by {service}. The one that opened the port has ended, but it has probably \
             started another one that still uses it"
        ),
        KillError::Refused(Refusal::Unknown) => format!(
            "In use by {service}, which killport can't see. \
             It can be a part of the kernel, or run in a container"
        ),
        KillError::Refused(Refusal::System) if cfg!(windows) => {
            let hint = match pid {
                // This one has the web server that is part of Windows.
                Some(4) => {
                    ". If it's a website, stop it in IIS or in the program that runs it".to_string()
                }
                Some(pid) if service.contains("svchost") => format!(
                    ". 'tasklist /svc /fi \"PID eq {pid}\"' shows which service it runs. If it's \
                     iphlpsvc, there is a rule for this port in 'netsh interface portproxy show all'"
                ),
                _ => String::new(),
            };
            format!("In use by {service}, which is a part of Windows{hint}")
        }
        KillError::Refused(Refusal::System) if cfg!(target_os = "macos") => format!(
            "In use by {service}, which starts a service when it's needed. \
             Turn off the service instead, in System Settings or with launchctl"
        ),
        KillError::Refused(Refusal::System) => {
            let user = if pid == Some(1) { "" } else { " --user" };
            format!(
                "In use by {service}, which starts a service when it's needed. \
                 Stop its socket unit instead, which 'systemctl{user} list-sockets' shows"
            )
        }
        KillError::Refused(Refusal::ContainerRuntime) => format!(
            "In use by {service}, which containers or virtual machines depend on. \
             Stop those instead, or use --mode process to kill it anyway"
        ),
        KillError::Refused(Refusal::SharedNetwork) => format!(
            "In use by {service}, or by another one that shares its network. killport can't tell \
             which one it is, so stop it yourself, for example with 'podman stop', or with \
             'podman pod stop' if it's a pod"
        ),
        KillError::Refused(Refusal::ForeignPort) => format!(
            "In use by {service}, which got the port from a program of another user. That can be \
             a trick to end it, so find out what it is before you use 'kill {}'",
            pid.unwrap_or_default()
        ),
        KillError::Refused(Refusal::PossibleForwarder) => format!(
            "In use by {service}, which could be what forwards the port to a container. \
             If it isn't, use --mode process to kill it"
        ),
        KillError::Failed { kind, message } => {
            add_hint(*kind, &format!("Failed to kill {service}: {message}"))
        }
        KillError::StillRunning { signal, .. } => {
            // Waiting rarely helps if it ignores the signal, or if Docker has restarted it.
            let graceful = if *signal == Signal::KILL {
                ""
            } else {
                "--graceful to kill it then, or "
            };
            format!("Failed to kill {service}: {error}. Use {graceful}--timeout to wait longer")
        }
        KillError::InUseAgain => {
            format!("In use by {service} now. Try again, or stop what starts it whenever it ends")
        }
        _ => format!("In use by {service}: {error}"),
    }
}

/// Says which processes it can be, if the system doesn't show the right one. They come with
/// their names and process IDs.
fn name_candidates(candidates: &[(String, u32)]) -> String {
    let Some((_, first)) = candidates.first() else {
        return String::new();
    };
    let names = candidates
        .iter()
        .map(|(name, pid)| format!("'{name}' (PID {pid})"));
    let names: Vec<String> = names.collect();
    let names = names.join(" or ");
    format!(": {names}. Use a command like 'taskkill /F /T /PID {first}' to end it")
}

/// Adds what to do if something isn't allowed.
pub fn add_hint(kind: ErrorKind, message: &str) -> String {
    match kind {
        ErrorKind::PermissionDenied if cfg!(windows) => {
            format!("{message}. Try again as Administrator")
        }
        ErrorKind::PermissionDenied if !is_root() => {
            format!("{message}. Try again with {}", sudo())
        }
        _ => message.to_string(),
    }
}

/// The command that runs killport as root.
fn sudo() -> String {
    // On most Linux distributions, sudo only finds programs in the folders of the system, and
    // not where Cargo, Homebrew or `install.sh` put them.
    let path = std::env::current_exe().unwrap_or_default();
    if cfg!(target_os = "linux") && !path.starts_with("/usr/bin") {
        format!("sudo {}", quoted(&path.to_string_lossy()))
    } else {
        "sudo".to_string()
    }
}

/// Returns what to type in a shell for this path.
fn quoted(path: &str) -> String {
    if path
        .chars()
        .all(|c| c.is_alphanumeric() || "/._-+@".contains(c))
    {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// Whether the user is root. Windows doesn't have that.
fn is_root() -> bool {
    #[cfg(unix)]
    return nix::unistd::Uid::effective().is_root();
    #[cfg(windows)]
    return false;
}

/// Replaces characters that can do something to the terminal. They can be in the names of
/// programs.
pub fn printable(text: &str) -> String {
    let replace = |c: char| match c {
        '\n' | '\r' | '\t' => ' ',
        c if c.is_control() => char::REPLACEMENT_CHARACTER,
        c => c,
    };
    text.chars().map(replace).collect()
}

/// Whether anything was found on `ports`.
pub fn is_used(ports: PortRange, entries: &[Entry]) -> bool {
    entries.iter().any(|entry| ports.contains(entry.port))
}

/// Returns the message for ports that nothing uses.
fn not_found(ports: PortRange, mode: Mode) -> String {
    let service = match mode {
        Mode::Process => "process",
        Mode::Container => "container",
        _ => "service",
    };
    let word = if ports.count() == 1 { "port" } else { "ports" };
    format!("No {service} found using {word} {ports}")
}

/// Prints one line for each entry, in the order in which the user has asked for the ports.
/// `signal` is the one that they got, unless they were killed gracefully.
///
/// The errors go to stderr. They are shown even if nobody can read the rest.
pub fn print_text(
    entries: &[Entry],
    ports: &[PortRange],
    mode: Mode,
    signal: Signal,
) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let mut printed = Ok(());
    let mut print = |line: &str| {
        if printed.is_ok() {
            printed = writeln!(stdout, "{}", printable(line));
        }
    };
    for (i, range) in ports.iter().enumerate() {
        let is_done = |port| ports[..i].iter().any(|earlier| earlier.contains(port));
        for entry in entries
            .iter()
            .filter(|e| range.contains(e.port) && !is_done(e.port))
        {
            if entry.is_failed() {
                error!("{}", entry.describe(signal));
            } else {
                print(&entry.describe(signal));
            }
        }
        if !is_used(*range, entries) && !ports[..i].contains(range) {
            print(&not_found(*range, mode));
        }
    }
    printed
}

/// Prints a table with all entries.
pub fn print_table(entries: &[Entry], ports: &[PortRange], mode: Mode) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    if !entries.is_empty() {
        let titles = ["PORT", "PROTOCOL", "TYPE", "PID", "NAME"];
        writeln!(stdout, "{}", table_line(titles))?;
    }
    for entry in entries {
        let name = entry
            .name
            .clone()
            .unwrap_or_else(|| format!("({})", entry.service));
        let line = table_line([
            &entry.port.to_string(),
            &entry.protocols.join(","),
            entry.r#type,
            &entry.pid.map_or("-".to_string(), |pid| pid.to_string()),
            &printable(&name),
        ]);
        writeln!(stdout, "{line}")?;
    }
    // This isn't a part of the table, so it's a message.
    for range in ports.iter().filter(|range| !is_used(**range, entries)) {
        warn!("{}", not_found(*range, mode));
    }
    Ok(())
}

fn table_line([port, protocol, r#type, pid, name]: [&str; 5]) -> String {
    format!("{port:<5}  {protocol:<8}  {type:<9}  {pid:<7}  {name}")
}

/// Converts all entries to a JSON array.
fn to_json(entries: &[Entry]) -> io::Result<String> {
    let json = serde_json::to_string_pretty(entries)?;
    // JSON allows some characters that can do something to the terminal, but it's the same text
    // without them.
    let escape = |c: char| match c {
        '\n' => "\n".to_string(),
        c if c.is_control() => format!("\\u{:04x}", u32::from(c)),
        c => c.to_string(),
    };
    Ok(json.chars().map(escape).collect())
}

/// Prints all entries as a JSON array.
pub fn print_json(entries: &[Entry]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    write!(stdout, "{}", to_json(entries)?)?;
    writeln!(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn paths_are_quoted_if_necessary() {
        for (path, expected) in [
            (
                "/home/me/.cargo/bin/killport",
                "/home/me/.cargo/bin/killport",
            ),
            (
                "/opt/killport-2.1.0/killport",
                "/opt/killport-2.1.0/killport",
            ),
            ("/home/josé/killport", "/home/josé/killport"),
            ("/home/me/my tools/killport", "'/home/me/my tools/killport'"),
            ("/tmp/$(id);it's/killport", r"'/tmp/$(id);it'\''s/killport'"),
        ] {
            assert_eq!(quoted(path), expected);
        }
    }

    fn entry(status: Status) -> Entry {
        Entry {
            port: 3000,
            protocols: vec!["tcp".to_string(), "udp".to_string()],
            r#type: "process",
            name: Some("node".to_string()),
            pid: Some(42),
            status,
            error: None,
            service: "process 'node' (PID 42)".to_string(),
        }
    }

    #[test]
    fn results_are_described() {
        for (status, expected) in [
            (
                Status::WouldKill,
                "Would kill process 'node' (PID 42) listening on port 3000",
            ),
            (
                Status::WouldSignal,
                "Would send SIGHUP to process 'node' (PID 42) listening on port 3000",
            ),
            (
                Status::Killed,
                "Successfully killed process 'node' (PID 42) listening on port 3000",
            ),
            (
                Status::Signaled,
                "Sent SIGHUP to process 'node' (PID 42) listening on port 3000",
            ),
            (
                Status::StoppedListening,
                "Stopped process 'node' (PID 42) from listening on port 3000, \
                 but it's still running",
            ),
        ] {
            assert_eq!(entry(status).describe(Signal::HUP), expected);
        }
        let failed = Entry {
            error: Some("In use".to_string()),
            ..entry(Status::Failed)
        };
        assert_eq!(failed.describe(Signal::KILL), "Port 3000: In use");
        let hidden = Entry {
            pid: None,
            service: "a process of user 'root'".to_string(),
            ..entry(Status::StoppedListening)
        };
        assert_eq!(
            hidden.describe(Signal::KILL),
            "Stopped a process of user 'root' from listening on port 3000"
        );
    }

    #[test]
    fn errors_say_what_to_do() {
        let explain = |error: KillError| explain("process 'node' (PID 42)", Some(42), &error);
        let still_running = |signal| {
            explain(KillError::StillRunning {
                signal,
                waited: Duration::from_millis(1500),
            })
        };
        assert_eq!(
            still_running(Signal::TERM),
            "Failed to kill process 'node' (PID 42): it's still running 1.5 seconds after it \
             got a SIGTERM. Use --graceful to kill it then, or --timeout to wait longer"
        );
        assert_eq!(
            still_running(Signal::KILL),
            "Failed to kill process 'node' (PID 42): it's still running 1.5 seconds after it \
             got a SIGKILL. Use --timeout to wait longer"
        );
        assert_eq!(
            explain(KillError::InUseAgain),
            "In use by process 'node' (PID 42) now. Try again, or stop what starts it whenever \
             it ends"
        );
        assert_eq!(
            explain(KillError::Refused(Refusal::ContainerRuntime)),
            "In use by process 'node' (PID 42), which containers or virtual machines depend \
             on. Stop those instead, or use --mode process to kill it anyway"
        );
        let failed = explain(KillError::Failed {
            kind: ErrorKind::Other,
            message: "No idea".to_string(),
        });
        assert_eq!(failed, "Failed to kill process 'node' (PID 42): No idea");
    }

    #[test]
    fn candidates_are_named() {
        assert_eq!(name_candidates(&[]), "");
        let one = ("python.exe".to_string(), 42);
        let two = ("node.exe".to_string(), 43);
        assert_eq!(
            name_candidates(std::slice::from_ref(&one)),
            ": 'python.exe' (PID 42). Use a command like 'taskkill /F /T /PID 42' to end it"
        );
        assert_eq!(
            name_candidates(&[one, two]),
            ": 'python.exe' (PID 42) or 'node.exe' (PID 43). Use a command like \
             'taskkill /F /T /PID 42' to end it"
        );
    }

    #[cfg(windows)]
    #[test]
    fn parts_of_windows_are_different() {
        let explain = |name: &str, pid| {
            let error = KillError::Refused(Refusal::System);
            explain(&format!("process '{name}' (PID {pid})"), Some(pid), &error)
        };
        assert!(explain("System", 4).contains("IIS"));
        assert!(explain("svchost.exe", 42).contains("'tasklist /svc /fi \"PID eq 42\"'"));
        let lsass = "In use by process 'lsass.exe' (PID 42), which is a part of Windows";
        assert_eq!(explain("lsass.exe", 42), lsass);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_of_a_user_is_different() {
        let explain = |pid| {
            let error = KillError::Refused(Refusal::System);
            explain("process 'systemd'", Some(pid), &error)
        };
        assert!(explain(1).contains("'systemctl list-sockets'"));
        assert!(explain(1234).contains("'systemctl --user list-sockets'"));
    }

    #[test]
    fn unused_ports_are_mentioned() {
        assert_eq!(
            not_found(3000.into(), Mode::Auto),
            "No service found using port 3000"
        );
        assert_eq!(
            not_found((3000..=3010).into(), Mode::Process),
            "No process found using ports 3000-3010"
        );
        assert_eq!(
            not_found(80.into(), Mode::Container),
            "No container found using port 80"
        );
        let entries = [entry(Status::Killed)];
        assert!(is_used(3000.into(), &entries));
        assert!(is_used((2000..=4000).into(), &entries));
        assert!(!is_used(3001.into(), &entries));
    }

    #[test]
    fn names_can_not_change_the_terminal() {
        assert_eq!(printable("a\x1b[31mb\u{9b}c"), "a\u{fffd}[31mb\u{fffd}c");
        assert_eq!(printable("sh -c 'a\n\tb'"), "sh -c 'a  b'");
        assert_eq!(printable("Größe"), "Größe");
    }

    #[test]
    fn json_always_has_all_fields() {
        let entries = [
            entry(Status::StoppedListening),
            Entry {
                protocols: vec!["tcp".to_string()],
                name: None,
                pid: None,
                error: Some("In use".to_string()),
                ..entry(Status::Failed)
            },
        ];
        let expected = r#"[
  {
    "port": 3000,
    "protocols": [
      "tcp",
      "udp"
    ],
    "type": "process",
    "name": "node",
    "pid": 42,
    "status": "stopped_listening",
    "error": null
  },
  {
    "port": 3000,
    "protocols": [
      "tcp"
    ],
    "type": "process",
    "name": null,
    "pid": null,
    "status": "failed",
    "error": "In use"
  }
]"#;
        assert_eq!(to_json(&entries).unwrap(), expected);
    }

    #[test]
    fn json_has_no_control_characters() {
        let name = "a\x1b\u{7f}\u{9b}2J\n\"\\Größe\u{65e5}";
        let entries = [Entry {
            name: Some(name.to_string()),
            ..entry(Status::Listening)
        }];
        let json = to_json(&entries).unwrap();
        assert!(
            json.contains(r#""name": "a\u001b\u007f\u009b2J\n\"\\Größe日","#),
            "{json}"
        );
        assert!(!json.contains(|c: char| c.is_control() && c != '\n'));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["name"], name);
    }
}
