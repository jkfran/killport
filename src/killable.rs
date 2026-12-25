use crate::container::Container;
use crate::signal::KillportSignal;
use log::warn;
use std::fmt::Display;
use std::io::{Error, ErrorKind};
use tokio::runtime::Builder;

/// What to do when killport isn't allowed to see or kill something.
pub(crate) const PERMISSION_HINT: &str = if cfg!(windows) {
    "Try again as Administrator"
} else {
    "Try again with sudo"
};

/// Which sockets to look for on a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocols {
    TcpAndUdp,
    Tcp,
}

/// Reports that `port` is in use by something that killport can't or shouldn't kill.
///
/// It's an error if there is nothing else on the port, and a warning otherwise.
///
/// # Arguments
///
/// * `port` - The port that was searched for.
/// * `targets` - What was found on the port, and can be killed.
/// * `owner` - Who else uses the port, if anyone, and what to do about it.
pub(crate) fn check_other_owner<T>(
    port: u16,
    targets: Vec<T>,
    owner: Option<String>,
) -> Result<Vec<T>, Error> {
    match owner {
        Some(owner) if targets.is_empty() => Err(Error::new(
            ErrorKind::PermissionDenied,
            format!("In use by {owner}"),
        )),
        Some(owner) => {
            warn!("Port {port}: Also in use by {owner}");
            Ok(targets)
        }
        None => Ok(targets),
    }
}

/// Interface for killable targets such as native processes and containers.
pub trait Killable {
    /// Sends `signal` to the target. Returns `false` if it was already gone.
    fn kill(&self, signal: KillportSignal) -> Result<bool, Error>;

    fn get_type(&self) -> KillableType;

    fn get_name(&self) -> String;

    /// Returns the process ID, which tells processes with the same name apart.
    fn get_pid(&self) -> Option<u32> {
        None
    }

    /// Whether the target is still running. It can take a while to exit after
    /// `kill`, or ignore the signal.
    fn is_running(&self) -> Result<bool, Error> {
        Ok(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KillableType {
    Process,
    Container,
}

impl Display for KillableType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            KillableType::Process => "process",
            KillableType::Container => "container",
        })
    }
}

impl Killable for Container {
    /// Kills the container on a freshly-built runtime. The orchestrator
    /// (`Killport::kill_service_by_port`) routes container kills through
    /// `ContainerOps` instead, reusing the shared runtime; this impl remains
    /// for standalone `Killable` use.
    fn kill(&self, signal: KillportSignal) -> Result<bool, Error> {
        let rt = Builder::new_current_thread().enable_all().build()?;
        Self::kill(&rt, &self.name, signal)?;
        Ok(true)
    }

    fn get_type(&self) -> KillableType {
        KillableType::Container
    }

    fn get_name(&self) -> String {
        self.name.to_string()
    }

    fn is_running(&self) -> Result<bool, Error> {
        let rt = Builder::new_current_thread().enable_all().build()?;
        Self::is_running(&rt, &self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_killable_type_display_process() {
        assert_eq!(KillableType::Process.to_string(), "process");
    }

    #[test]
    fn test_killable_type_display_container() {
        assert_eq!(KillableType::Container.to_string(), "container");
    }

    #[test]
    fn test_killable_type_eq() {
        assert_eq!(KillableType::Process, KillableType::Process);
        assert_eq!(KillableType::Container, KillableType::Container);
    }

    #[test]
    fn test_killable_type_ne() {
        assert_ne!(KillableType::Process, KillableType::Container);
    }

    #[test]
    fn test_killable_type_clone() {
        let original = KillableType::Process;
        let cloned = original.clone();
        assert_eq!(original, cloned);
    }

    #[test]
    fn test_killable_type_debug() {
        let debug_str = format!("{:?}", KillableType::Process);
        assert_eq!(debug_str, "Process");
        let debug_str = format!("{:?}", KillableType::Container);
        assert_eq!(debug_str, "Container");
    }

    #[test]
    fn test_container_get_type() {
        let container = Container {
            name: "test".to_string(),
        };
        assert_eq!(container.get_type(), KillableType::Container);
    }

    #[test]
    fn test_container_get_name() {
        let container = Container {
            name: "my-container".to_string(),
        };
        assert_eq!(container.get_name(), "my-container");
    }

    #[test]
    fn test_container_get_name_empty() {
        let container = Container {
            name: String::new(),
        };
        assert_eq!(container.get_name(), "");
    }

    #[test]
    fn test_container_get_name_special_chars() {
        let container = Container {
            name: "my/container-name_123".to_string(),
        };
        assert_eq!(container.get_name(), "my/container-name_123");
    }
}
