//! What Linux and macOS have in common.

use super::platform::{can_see_all_processes, is_running};
use super::{Owner, Process, Protocol, Socket, not_supported};
use crate::Signal;
use log::info;
use nix::errno::Errno;
use nix::sys::signal::{Signal as SystemSignal, kill};
use nix::unistd::{Pid, Uid, User};
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};

/// A socket that listens on a port. The system tells everyone about all of them, but not
/// which process they belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SystemSocket {
    pub port: u16,
    pub protocol: Protocol,
    /// The ID of the user that it belongs to.
    pub uid: u32,
}

/// Matches the sockets of the system with the processes that they belong to.
pub(super) struct Search {
    found: Vec<Socket>,
    /// The sockets that weren't seen in any process yet, with their IDs.
    unseen: HashMap<u64, SystemSocket>,
}

impl Search {
    /// Starts with the sockets that the system knows about, and their IDs.
    pub fn new(sockets: HashMap<u64, SystemSocket>) -> Self {
        Self {
            found: vec![],
            unseen: sockets,
        }
    }

    /// Writes down that a socket belongs to `process`.
    pub fn found(&mut self, id: u64, port: u16, protocol: Protocol, process: &Process) {
        self.unseen.remove(&id);
        let socket = Socket {
            port,
            protocol,
            owner: Owner::Process(process.clone()),
        };
        // Many programs have a socket for IPv4 and another one for IPv6.
        if !self.found.contains(&socket) {
            self.found.push(socket);
        }
    }

    /// Returns all sockets. `look_again` lists the ones that the system knows about now.
    pub fn finish(
        mut self,
        look_again: impl FnOnce() -> Result<HashMap<u64, SystemSocket>>,
    ) -> Result<Vec<Socket>> {
        if !self.unseen.is_empty() {
            // They may have been closed during the search.
            let current = look_again()?;
            self.unseen.retain(|id, _| current.contains_key(id));
        }
        for socket in self.unseen.into_values() {
            let uid = Uid::from_raw(socket.uid);
            let user = User::from_uid(uid).ok().flatten();
            let user = user.map_or_else(|| uid.to_string(), |user| user.name);
            let needs_permission = !can_see_all_processes();
            // Root can always see its own processes. So if this socket was opened by root, a
            // process of another user has got it from there.
            let is_inherited = needs_permission && uid.is_root() && Uid::effective().is_root();
            let socket = Socket {
                port: socket.port,
                protocol: socket.protocol,
                owner: Owner::Hidden {
                    user: (!is_inherited).then_some(user),
                    needs_permission,
                },
            };
            if !self.found.contains(&socket) {
                self.found.push(socket);
            }
        }
        Ok(self.found)
    }
}

/// Finds out whether `signal` could be sent to a process.
pub(super) fn check_signal(process: &Process, signal: Signal) -> Result<()> {
    send(process, signal, true)
}

/// Sends `signal` to a process. It's fine if the process is already gone.
pub(super) fn signal(process: &Process, signal: Signal) -> Result<()> {
    send(process, signal, false)
}

fn send(process: &Process, signal: Signal, is_dry_run: bool) -> Result<()> {
    let Ok(system_signal) = signal.name().parse::<SystemSignal>() else {
        return Err(not_supported(signal));
    };
    // Zero and negative numbers would stand for groups of processes.
    let Some(pid) = i32::try_from(process.pid).ok().filter(|pid| *pid > 0) else {
        return Err(Error::new(ErrorKind::InvalidInput, "not a process ID"));
    };
    if pid == 1 && signal == Signal::KILL {
        // The system would ignore it, without an error.
        return Err(Error::new(
            ErrorKind::Unsupported,
            "it's the main process of a container, so it can only be killed from outside",
        ));
    }
    // Its process ID can belong to another process by now.
    if !is_running(process) {
        return Ok(());
    }

    // Without a signal, the system only checks the permission.
    let system_signal = (!is_dry_run).then_some(system_signal);
    if system_signal.is_some() {
        info!("Sending {signal} to '{}' (PID {pid})", process.name);
    }
    match kill(Pid::from_raw(pid), system_signal) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Role;
    use crate::system::platform::find_process;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command};
    use std::thread::sleep;
    use std::time::Duration;

    /// Starts a program that does nothing for a minute.
    fn start() -> (Child, Process) {
        let child = Command::new("sleep").arg("60").spawn().unwrap();
        let process = find_process(child.id()).unwrap();
        (child, process)
    }

    /// A process that doesn't exist.
    fn made_up(pid: u32) -> Process {
        Process {
            pid,
            name: "app".to_string(),
            started: 0,
            role: Role::Program,
        }
    }

    #[test]
    fn signals_reach_the_process() {
        let (mut child, process) = start();
        assert_eq!(process.pid, child.id());
        check_signal(&process, Signal::KILL).unwrap();
        sleep(Duration::from_millis(200));
        assert!(is_running(&process));

        signal(&process, Signal::KILL).unwrap();
        // The system still knows the process until its parent, this test, collects it.
        sleep(Duration::from_millis(200));
        assert!(!is_running(&process));
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(9));

        assert!(!is_running(&process));
        signal(&process, Signal::KILL).unwrap();
    }

    #[test]
    fn a_process_id_can_belong_to_another_process() {
        let (mut child, process) = start();
        let former = Process {
            started: process.started - 1,
            ..process.clone()
        };
        assert!(!is_running(&former));
        signal(&former, Signal::KILL).unwrap();
        sleep(Duration::from_millis(200));
        assert!(is_running(&process));

        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn groups_of_processes_never_get_a_signal() {
        // If this test ever fails, this signal does no harm.
        let harmless = "SIGCONT".parse().unwrap();
        for pid in [0, u32::MAX, 1 << 31] {
            let error = signal(&made_up(pid), harmless).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert!(check_signal(&made_up(pid), harmless).is_err());
        }
    }

    #[test]
    fn main_processes_can_not_be_killed() {
        // If this test ever fails, this isn't the process that has this ID.
        let main = Process {
            started: u64::MAX,
            ..made_up(1)
        };
        let error = check_signal(&main, Signal::KILL).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert!(signal(&main, Signal::KILL).is_err());
        // They decide themselves what the other signals do.
        check_signal(&main, Signal::TERM).unwrap();
        signal(&main, Signal::TERM).unwrap();
    }

    #[test]
    fn not_every_system_has_every_signal() {
        let is_macos = cfg!(target_os = "macos");
        let name = if is_macos { "SIGPWR" } else { "SIGINFO" };
        let missing: Signal = name.parse().unwrap();
        assert!(check_signal(&made_up(1 << 30), missing).is_err());
        let error = signal(&made_up(1 << 30), missing).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("this system can't send {name} to a process")
        );
        check_signal(&made_up(1 << 30), Signal::HUP).unwrap();
    }

    #[test]
    fn sockets_without_a_process_are_reported() {
        let on_port = |port| SystemSocket {
            port,
            protocol: Protocol::Tcp,
            uid: 4_000_000,
        };
        let known = [(1, on_port(80)), (2, on_port(81)), (3, on_port(82))];
        let mut search = Search::new(HashMap::from(known));
        // The program has two sockets on this port.
        search.found(1, 80, Protocol::Tcp, &made_up(42));
        search.found(9, 80, Protocol::Tcp, &made_up(42));
        // The third socket was closed during the search, and the fourth one is new.
        let later = HashMap::from([(2, on_port(81)), (4, on_port(83))]);

        let found = search.finish(|| Ok(later)).unwrap();
        let expected = [
            (80, Owner::Process(made_up(42))),
            (
                81,
                Owner::Hidden {
                    user: Some("4000000".to_string()),
                    needs_permission: !can_see_all_processes(),
                },
            ),
        ];
        assert_eq!(
            found,
            expected.map(|(port, owner)| Socket {
                port,
                protocol: Protocol::Tcp,
                owner,
            })
        );
    }
}
