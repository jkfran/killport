use crate::killable::{check_other_owner, Killable, KillableType, PERMISSION_HINT};
#[cfg(target_os = "linux")]
use crate::linux::is_running;
#[cfg(target_os = "macos")]
use crate::macos::is_running;
use crate::signal::KillportSignal;
use log::info;
use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::unistd::{Pid, Uid};
use std::collections::HashSet;
use std::io::Error;
use std::path::Path;

/// Process type shared amongst unix-like operating systems
#[derive(Debug)]
pub struct UnixProcess {
    /// System native process ID.
    pid: Pid,
    name: String,
}

impl UnixProcess {
    pub fn new(pid: Pid, name: String) -> Self {
        Self { pid, name }
    }
}

impl Killable for UnixProcess {
    /// Entry point to kill the linux native process.
    ///
    /// # Arguments
    ///
    /// * `signal` - A enum value representing the signal type.
    fn kill(&self, signal: KillportSignal) -> Result<bool, Error> {
        info!("Killing process '{}' with PID {}", self.name, self.pid);

        match kill(self.pid, signal.0) {
            Ok(()) => Ok(true),
            // It exited after it was found.
            Err(Errno::ESRCH) => Ok(false),
            Err(e) => {
                let mut message = format!(
                    "Failed to kill process '{}' with PID {}: {}",
                    self.name, self.pid, e
                );
                if e == Errno::EPERM && !Uid::effective().is_root() {
                    message = format!("{message}. {PERMISSION_HINT}");
                }
                Err(Error::new(Error::from(e).kind(), message))
            }
        }
    }

    /// Returns the type of the killable target.
    ///
    /// Returns the type of the killable target (process or container).
    fn get_type(&self) -> KillableType {
        KillableType::Process
    }

    fn get_name(&self) -> String {
        self.name.to_string()
    }

    fn get_pid(&self) -> Option<u32> {
        self.pid.as_raw().try_into().ok()
    }

    fn is_running(&self) -> Result<bool, Error> {
        Ok(is_running(self.pid))
    }
}

/// Whether the process is the one that runs the services of the system or, with
/// systemd, those of a user.
///
/// It listens for services that only start when they are needed. A signal can make
/// it reboot the system, or end everything that the user runs.
fn is_service_manager(process: &UnixProcess) -> bool {
    let is_first = process.pid == Pid::from_raw(1);
    if cfg!(target_os = "macos") {
        return is_first;
    }
    // In a container, PID 1 can be any program.
    let program = process.name.split_whitespace().next().unwrap_or_default();
    program.rsplit('/').next() == Some("systemd")
        || (is_first && Path::new("/run/systemd/system").exists())
}

/// Completes the search for the processes that listen on `port`.
///
/// It's an error if the port is in use, but only by something that can't be seen or
/// shouldn't be killed.
///
/// # Arguments
///
/// * `processes` - The processes that were found.
/// * `port` - The port that was searched for.
/// * `unseen_sockets` - The sockets on the port that weren't found in any process.
///   The system tells everyone which sockets are in use, but not by whom.
/// * `list_sockets` - Lists all sockets that listen on a port.
pub(crate) fn finish_search(
    processes: Vec<UnixProcess>,
    port: u16,
    unseen_sockets: &HashSet<u64>,
    list_sockets: impl Fn(u16) -> HashSet<u64>,
) -> Result<Vec<UnixProcess>, Error> {
    let (managers, processes): (Vec<_>, Vec<_>) =
        processes.into_iter().partition(is_service_manager);
    let manager = managers.first().map(|manager| {
        if cfg!(target_os = "macos") {
            return "launchd, which starts a service when it's needed. \
                    Turn off the service instead, in System Settings or with launchctl"
                .to_string();
        }
        let user = if manager.pid == Pid::from_raw(1) {
            ""
        } else {
            " --user"
        };
        format!(
            "systemd, which starts a service when it's needed. \
             Stop its socket unit instead, which 'systemctl{user} list-sockets' shows"
        )
    });
    let processes = check_other_owner(port, processes, manager)?;

    // They may have been closed during the search, so look again.
    let is_unseen = !unseen_sockets.is_empty() && !unseen_sockets.is_disjoint(&list_sockets(port));
    let unseen = is_unseen.then(|| {
        if Uid::effective().is_root() {
            "the kernel or by a process that killport can't see".to_string()
        } else {
            format!("a process that you don't have permission to access. {PERMISSION_HINT}")
        }
    });
    check_other_owner(port, processes, unseen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::signal::Signal;
    use std::io::ErrorKind;

    #[test]
    fn test_unix_process_new() {
        let pid = Pid::from_raw(1234);
        let process = UnixProcess::new(pid, "test_process".to_string());
        assert_eq!(process.get_name(), "test_process");
        assert_eq!(process.get_type(), KillableType::Process);
    }

    #[test]
    fn test_unix_process_get_type() {
        let process = UnixProcess::new(Pid::from_raw(1), "test".to_string());
        assert_eq!(process.get_type(), KillableType::Process);
    }

    #[test]
    fn test_unix_process_get_name() {
        let process = UnixProcess::new(Pid::from_raw(1), "my_process".to_string());
        assert_eq!(process.get_name(), "my_process");
    }

    #[test]
    fn test_unix_process_get_name_empty() {
        let process = UnixProcess::new(Pid::from_raw(1), String::new());
        assert_eq!(process.get_name(), "");
    }

    #[test]
    fn test_unix_process_get_name_special_chars() {
        let process = UnixProcess::new(Pid::from_raw(1), "/usr/bin/my process --flag".to_string());
        assert_eq!(process.get_name(), "/usr/bin/my process --flag");
    }

    #[test]
    fn test_unix_process_kill_success() {
        // Spawn a child process that we can kill
        use std::process::Command;
        let mut child = Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("Failed to spawn sleep process");
        let pid = child.id() as i32;

        let process = UnixProcess::new(Pid::from_raw(pid), "sleep".to_string());
        let result = process.kill(KillportSignal(Signal::SIGTERM));
        assert!(result.is_ok());
        assert!(result.unwrap());

        // Wait for child to fully exit (avoids zombie process)
        let _ = child.wait();
    }

    #[test]
    fn test_unix_process_kill_already_gone() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        let process = UnixProcess::new(Pid::from_raw(child.id() as i32), "true".to_string());
        assert!(!process.kill(KillportSignal(Signal::SIGTERM)).unwrap());
        assert!(!Killable::is_running(&process).unwrap());
    }

    #[test]
    fn test_unix_process_kill_permission_denied() {
        if Uid::effective().is_root() {
            eprintln!("skipping: root is allowed to kill PID 1");
            return;
        }
        // PID 1 (init/launchd) should return EPERM for non-root users
        let process = UnixProcess::new(Pid::from_raw(1), "init".to_string());
        let error = process.kill(KillportSignal(Signal::SIGTERM)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert!(
            error.to_string().ends_with("Try again with sudo"),
            "Got: {}",
            error
        );
    }

    #[test]
    fn test_unix_process_get_pid() {
        let process = UnixProcess::new(Pid::from_raw(1234), "test".to_string());
        assert_eq!(process.get_pid(), Some(1234));
    }

    #[test]
    fn test_unix_process_is_running() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let process = UnixProcess::new(Pid::from_raw(child.id() as i32), "sleep".to_string());
        assert!(Killable::is_running(&process).unwrap());

        // Until its parent collects it, the process keeps its PID and can still
        // be sent signals.
        assert!(process.kill(KillportSignal(Signal::SIGKILL)).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(process.kill(KillportSignal(Signal::SIGKILL)).unwrap());
        assert!(!Killable::is_running(&process).unwrap());

        child.wait().unwrap();
        assert!(!Killable::is_running(&process).unwrap());
    }

    #[test]
    fn test_finish_search() {
        let search = |found: usize, unseen: &[u64], now: &[u64]| {
            let processes = (0..found)
                .map(|_| UnixProcess::new(Pid::from_raw(1234), "test".to_string()))
                .collect();
            let now: HashSet<u64> = now.iter().copied().collect();
            let unseen = unseen.iter().copied().collect();
            finish_search(processes, 80, &unseen, |_| now.clone())
        };

        // Nothing is hidden.
        assert_eq!(search(0, &[], &[]).unwrap().len(), 0);
        assert_eq!(search(1, &[], &[7]).unwrap().len(), 1);
        // The socket was closed during the search, or replaced by another one.
        assert_eq!(search(0, &[7], &[]).unwrap().len(), 0);
        assert_eq!(search(0, &[7], &[8]).unwrap().len(), 0);
        // What was found can still be killed.
        assert_eq!(search(1, &[7], &[7]).unwrap().len(), 1);
        // The port is in use, although no process was found.
        let error = search(0, &[7], &[7, 8]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        let expected = if Uid::effective().is_root() {
            "In use by the kernel or by a process that killport can't see"
        } else {
            "In use by a process that you don't have permission to access. Try again with sudo"
        };
        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn test_finish_search_service_manager() {
        if !is_service_manager(&UnixProcess::new(Pid::from_raw(1), "init".to_string())) {
            eprintln!("skipping: this system doesn't use systemd");
            return;
        }
        let search = |pids: &[i32]| {
            let processes = pids
                .iter()
                .map(|pid| UnixProcess::new(Pid::from_raw(*pid), "test".to_string()))
                .collect();
            finish_search(processes, 22, &HashSet::new(), |_| HashSet::new())
        };
        let error = search(&[1]).unwrap_err().to_string();
        assert!(error.contains("which starts a service"), "Got: {error}");

        let processes = search(&[1, 1234]).unwrap();
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].get_pid(), Some(1234));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_finish_search_service_manager_of_a_user() {
        let search = |name: &str| {
            let processes = vec![UnixProcess::new(Pid::from_raw(1234), name.to_string())];
            finish_search(processes, 22, &HashSet::new(), |_| HashSet::new())
        };
        let error = search("/usr/lib/systemd/systemd --user").unwrap_err();
        assert_eq!(
            error.to_string(),
            "In use by systemd, which starts a service when it's needed. \
             Stop its socket unit instead, which 'systemctl --user list-sockets' shows"
        );
        for name in [
            "/usr/lib/systemd/systemd-resolved",
            "node /srv/systemd",
            "/srv/systemd/server",
            "",
        ] {
            assert_eq!(search(name).unwrap().len(), 1, "{name}");
        }
    }

    #[test]
    fn test_unix_process_debug() {
        let process = UnixProcess::new(Pid::from_raw(42), "test".to_string());
        let debug_str = format!("{:?}", process);
        assert!(debug_str.contains("42"));
        assert!(debug_str.contains("test"));
    }
}
