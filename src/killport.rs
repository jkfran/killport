use crate::container::{is_container_runtime, is_docker_proxy, Container, FoundContainers};
use crate::killable::{report_other_owners, FoundProcesses, Killable, KillableType, Protocols};
#[cfg(target_os = "linux")]
use crate::linux::find_processes;
#[cfg(target_os = "macos")]
use crate::macos::find_processes;
#[cfg(target_os = "windows")]
use crate::windows::find_processes;
use crate::{cli::Mode, signal::KillportSignal};
use log::{debug, warn};
use std::io::{Error, ErrorKind};
use std::thread;
use std::time::{Duration, Instant};
use tokio::runtime::{Builder, Runtime};

/// How long a target gets to exit. Servers often finish open requests first.
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// The same for signals that aren't meant to end a program. It's shorter, because
/// most programs just keep running then.
const OTHER_SIGNAL_TIMEOUT: Duration = Duration::from_secs(1);

/// Trait for finding native processes on a port (enables mocking in tests).
pub trait ProcessFinder {
    /// Finds the processes on `port`. It's an error if the port is in use, but only
    /// by processes that can't be seen.
    fn find_target_processes(&self, port: u16) -> Result<Vec<Box<dyn Killable>>, Error>;

    /// Finds the processes on `port`, and who else uses it.
    fn find_processes_on_port(
        &self,
        port: u16,
        _protocols: Protocols,
    ) -> Result<FoundProcesses, Error> {
        Ok(FoundProcesses {
            processes: self.find_target_processes(port)?,
            other_owners: vec![],
        })
    }
}

/// Trait for container runtime operations (enables mocking in tests).
pub trait ContainerOps {
    /// Whether there is a container runtime. It's an error if there is one, but it
    /// can't be used.
    fn is_available(&self) -> Result<bool, Error>;
    fn find_target_containers(&self, port: u16) -> Result<Vec<Container>, Error>;
    /// Finds the containers on `port`, and how they use it.
    fn find_containers_on_port(&self, port: u16) -> Result<FoundContainers, Error> {
        Ok(FoundContainers {
            containers: self.find_target_containers(port)?,
            ..Default::default()
        })
    }
    /// Sends `signal` to the container. Returns `false` if it was already gone.
    fn kill_container(&self, name: &str, signal: KillportSignal) -> Result<bool, Error>;
    /// Whether the container is still running. It can take a while to stop after
    /// `kill_container`, or ignore the signal.
    fn is_container_running(&self, _name: &str) -> Result<bool, Error> {
        Ok(false)
    }
}

/// Real implementation of ProcessFinder that calls the platform-specific functions.
pub struct NativeProcessFinder;

impl ProcessFinder for NativeProcessFinder {
    fn find_target_processes(&self, port: u16) -> Result<Vec<Box<dyn Killable>>, Error> {
        self.find_processes_on_port(port, Protocols::TcpAndUdp)?
            .report(port)
    }

    fn find_processes_on_port(
        &self,
        port: u16,
        protocols: Protocols,
    ) -> Result<FoundProcesses, Error> {
        let found = find_processes(port, protocols)?;
        let processes = found.processes.into_iter();
        Ok(FoundProcesses {
            processes: processes
                .map(|p| Box::new(p) as Box<dyn Killable>)
                .collect(),
            other_owners: found.other_owners,
        })
    }
}

/// Real implementation of ContainerOps that calls the container runtime API.
pub struct RealContainerOps {
    rt: Runtime,
}

impl RealContainerOps {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            rt: Builder::new_current_thread().enable_all().build()?,
        })
    }
}

impl ContainerOps for RealContainerOps {
    fn is_available(&self) -> Result<bool, Error> {
        Container::is_available(&self.rt)
    }

    fn find_target_containers(&self, port: u16) -> Result<Vec<Container>, Error> {
        Container::find_target_containers(&self.rt, port)
    }

    fn find_containers_on_port(&self, port: u16) -> Result<FoundContainers, Error> {
        Container::find_on_port(&self.rt, port)
    }

    fn kill_container(&self, name: &str, signal: KillportSignal) -> Result<bool, Error> {
        match Container::kill(&self.rt, name, signal) {
            Ok(()) => Ok(true),
            // It's an error for Docker if the container has stopped by itself.
            Err(e) => match self.is_container_running(name) {
                Ok(false) => Ok(e.kind() == ErrorKind::TimedOut),
                _ => Err(e),
            },
        }
    }

    fn is_container_running(&self, name: &str) -> Result<bool, Error> {
        Container::is_running(&self.rt, name)
    }
}

/// What happened to a process or container that was found on a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It's gone.
    Killed,
    /// It has closed the port, but it's still running.
    StoppedListening,
    /// It's still running, but it got the signal, which isn't one that is meant to
    /// end a program.
    Signaled,
    /// Nothing, because this is a dry run.
    WouldKill,
}

/// A process or container that was found on a port.
#[derive(Debug)]
#[non_exhaustive]
pub struct Target {
    pub target_type: KillableType,
    pub name: String,
    pub outcome: Result<Outcome, Error>,
}

/// The result for one port.
#[derive(Debug)]
#[non_exhaustive]
pub struct PortResult {
    pub port: u16,
    /// Everything that was found on the port. It's empty if the port isn't in use.
    pub targets: Result<Vec<Target>, Error>,
}

/// A process or container, and all of the requested ports that it uses.
struct FoundTarget {
    killable: Box<dyn Killable>,
    ports: Vec<u16>,
}

/// What is known about containers while the ports are looked up.
enum Containers {
    /// There is no container runtime, or it doesn't matter.
    None,
    Available,
    /// There is a container runtime, but it can't be asked, so any port could be
    /// the port of a container.
    Unknown(Error),
}

/// Killport implementation with injectable dependencies for testability.
pub struct Killport<P: ProcessFinder, D: ContainerOps> {
    process_finder: P,
    container_ops: D,
    exit_timeout: Duration,
}

impl Killport<NativeProcessFinder, RealContainerOps> {
    /// Creates a Killport with real (production) dependencies.
    pub fn with_real_deps() -> Result<Self, Error> {
        Ok(Self::new(NativeProcessFinder, RealContainerOps::new()?))
    }
}

impl<P: ProcessFinder, D: ContainerOps> Killport<P, D> {
    pub fn new(process_finder: P, container_ops: D) -> Self {
        Self {
            process_finder,
            container_ops,
            exit_timeout: EXIT_TIMEOUT,
        }
    }

    pub fn find_target_killables(
        &self,
        port: u16,
        mode: Mode,
    ) -> Result<Vec<Box<dyn Killable>>, Error> {
        self.find_on_port(port, mode, &mut self.check_containers(mode))
    }

    /// Kills whatever uses `port`, and waits until it's gone.
    ///
    /// Returns everything that got the signal. It's an error if anything on the
    /// port couldn't be killed. See [`Self::kill_services_by_ports`] for details.
    pub fn kill_service_by_port(
        &self,
        port: u16,
        signal: KillportSignal,
        mode: Mode,
        dry_run: bool,
    ) -> Result<Vec<(KillableType, String)>, Error> {
        let mut killed = Vec::new();
        for result in self.kill_services_by_ports(&[port], signal, mode, dry_run) {
            for target in result.targets? {
                target.outcome?;
                killed.push((target.target_type, target.name));
            }
        }
        Ok(killed)
    }

    /// Kills whatever uses `ports`, and waits until it's gone.
    ///
    /// All ports are looked up before anything is killed, because a program that
    /// uses several of them can't be found on the others once it's gone.
    ///
    /// Returns one result for each port.
    pub fn kill_services_by_ports(
        &self,
        ports: &[u16],
        signal: KillportSignal,
        mode: Mode,
        dry_run: bool,
    ) -> Vec<PortResult> {
        let mut containers = self.check_containers(mode);
        let mut targets: Vec<FoundTarget> = Vec::new();
        let mut lookups: Vec<(u16, Result<(), Error>)> = Vec::new();

        for &port in ports {
            if lookups.iter().any(|(known_port, _)| *known_port == port) {
                continue;
            }
            let found = self.find_on_port(port, mode, &mut containers);
            let lookup = found.map(|killables| {
                for killable in killables {
                    match targets
                        .iter_mut()
                        .find(|target| is_same_target(&*target.killable, &*killable))
                    {
                        Some(target) => target.ports.push(port),
                        None => targets.push(FoundTarget {
                            killable,
                            ports: vec![port],
                        }),
                    }
                }
            });
            lookups.push((port, lookup));
        }

        let outcomes = if dry_run {
            targets
                .iter()
                .map(|_| Ok(Some(Outcome::WouldKill)))
                .collect()
        } else {
            self.kill_and_wait(&targets, &signal)
        };

        let targets_on = |port: u16| {
            targets
                .iter()
                .zip(&outcomes)
                .filter(|(target, _)| target.ports.contains(&port))
                .filter_map(|(target, outcome)| {
                    Some(Target {
                        target_type: target.killable.get_type(),
                        name: target.killable.get_name(),
                        outcome: match outcome {
                            Ok(outcome) => Ok((*outcome)?),
                            Err(e) => Err(copy_error(e)),
                        },
                    })
                })
                .collect()
        };
        lookups
            .into_iter()
            .map(|(port, lookup)| PortResult {
                port,
                targets: lookup.map(|()| targets_on(port)),
            })
            .collect()
    }

    /// Finds out whether there is a container runtime. This can take a few seconds
    /// if it doesn't respond, so it's only done once.
    fn check_containers(&self, mode: Mode) -> Containers {
        if mode == Mode::Process {
            return Containers::None;
        }
        match self.container_ops.is_available() {
            Ok(true) => Containers::Available,
            Ok(false) => Containers::None,
            Err(e) => containers_unknown(e, mode),
        }
    }

    fn find_on_port(
        &self,
        port: u16,
        mode: Mode,
        containers: &mut Containers,
    ) -> Result<Vec<Box<dyn Killable>>, Error> {
        // Sockets that were never bound report local port 0, so looking it up
        // would return unrelated processes. The CLI rejects it too; this guards
        // library users.
        if port == 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "port 0 is not a valid target",
            ));
        }

        // Find containers first — if any are found, native processes on the same port
        // are port forwarders (docker-proxy, OrbStack Helper, etc.) and must be skipped.
        if let Containers::Available = containers {
            match self.container_ops.find_containers_on_port(port) {
                Ok(found) if found.containers.is_empty() && found.sharing.is_empty() => {}
                Ok(found) => return self.find_besides_containers(port, mode, found),
                Err(e) => *containers = containers_unknown(e, mode),
            }
        }
        if mode == Mode::Container {
            return match containers {
                Containers::Unknown(e) => Err(copy_error(e)),
                _ => Ok(vec![]),
            };
        }

        let processes = self
            .process_finder
            .find_processes_on_port(port, Protocols::TcpAndUdp)?
            .report(port)?;
        if mode == Mode::Process {
            return Ok(processes);
        }
        // Without a container, a docker-proxy is a leftover.
        let is_unknown = matches!(containers, Containers::Unknown(_));
        protect_containers(port, processes, |name| is_unknown && is_docker_proxy(name))
    }

    /// Completes the search on a port that containers use.
    fn find_besides_containers(
        &self,
        port: u16,
        mode: Mode,
        found: FoundContainers,
    ) -> Result<Vec<Box<dyn Killable>>, Error> {
        let mut targets: Vec<Box<dyn Killable>> = Vec::new();
        for container in found.containers {
            targets.push(Box::new(container));
        }

        // This can't be the process that forwards the port, because it uses TCP.
        if found.leaves_tcp && mode == Mode::Auto {
            let processes = self
                .process_finder
                .find_processes_on_port(port, Protocols::Tcp)
                .and_then(|found| found.report(port))
                .and_then(|found| protect_containers(port, found, is_docker_proxy));
            match processes {
                Ok(processes) => targets.extend(processes),
                Err(e) => warn!("Port {port}: {e}"),
            }
        }

        let sharing: Vec<String> = found.sharing.iter().map(|n| format!("'{n}'")).collect();
        let owner = (!sharing.is_empty()).then(|| {
            format!(
                "containers that share a network: {}. \
                 killport can't tell which one uses the port, so stop them yourself",
                sharing.join(", ")
            )
        });
        report_other_owners(port, targets, owner)
    }

    /// Sends `signal` to all targets, and waits for them to exit.
    ///
    /// The outcome is `None` for a target that was already gone.
    fn kill_and_wait(
        &self,
        targets: &[FoundTarget],
        signal: &KillportSignal,
    ) -> Vec<Result<Option<Outcome>, Error>> {
        // Send all signals before waiting for anything, because targets can belong
        // together, like a server and its workers.
        let signaled: Vec<Result<bool, Error>> = targets
            .iter()
            .map(|FoundTarget { killable, .. }| match killable.get_type() {
                // Containers are killed through ContainerOps so the shared
                // tokio runtime is reused instead of building one per kill.
                KillableType::Container => self
                    .container_ops
                    .kill_container(&killable.get_name(), signal.clone()),
                KillableType::Process => killable.kill(signal.clone()),
            })
            .collect();

        let started = Instant::now();
        targets
            .iter()
            .zip(signaled)
            .map(|(target, signaled)| match signaled? {
                true => self.wait_for_exit(target, signal, started).map(Some),
                false => Ok(None),
            })
            .collect()
    }

    /// Waits until the target is gone, or until its time is up.
    fn wait_for_exit(
        &self,
        target: &FoundTarget,
        signal: &KillportSignal,
        started: Instant,
    ) -> Result<Outcome, Error> {
        let limit = if signal.ends_program() {
            self.exit_timeout
        } else {
            self.exit_timeout.min(OTHER_SIGNAL_TIMEOUT)
        };

        let mut pause = Duration::from_millis(5);
        loop {
            let is_running = self.is_running(&*target.killable)?;
            if !is_running && !self.is_forwarded(target) {
                return Ok(Outcome::Killed);
            }
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                return if is_running {
                    self.still_running(target, signal, limit)
                } else {
                    Ok(Outcome::Killed)
                };
            }
            thread::sleep(pause.min(left));
            pause = (pause * 2).min(Duration::from_millis(100));
        }
    }

    /// Decides what it means that the target is still running.
    fn still_running(
        &self,
        target: &FoundTarget,
        signal: &KillportSignal,
        waited: Duration,
    ) -> Result<Outcome, Error> {
        if !signal.ends_program() {
            return Ok(Outcome::Signaled);
        }
        // Servers can take long to finish open requests, but close their port first.
        if !self.uses_its_ports(target) {
            return Ok(Outcome::StoppedListening);
        }

        let mut message = format!(
            "Sent {} to {} '{}', but it's still running {} seconds later",
            signal,
            target.killable.get_type(),
            target.killable.get_name(),
            waited.as_secs()
        );
        if signal.to_string() != "SIGKILL" {
            message.push_str(". Run killport without --signal to force it to stop");
        }
        Err(Error::new(ErrorKind::TimedOut, message))
    }

    fn is_running(&self, killable: &dyn Killable) -> Result<bool, Error> {
        match killable.get_type() {
            KillableType::Container => self
                .container_ops
                .is_container_running(&killable.get_name()),
            KillableType::Process => killable.is_running(),
        }
    }

    /// Whether the port of a container is still open, although the container is gone.
    /// The process that forwards it can take a few seconds to notice.
    fn is_forwarded(&self, target: &FoundTarget) -> bool {
        let is_forwarder = |name: &str| is_container_runtime(name) || is_docker_proxy(name);
        target.killable.get_type() == KillableType::Container
            && target.ports.iter().any(|port| {
                self.process_finder
                    .find_processes_on_port(*port, Protocols::TcpAndUdp)
                    .is_ok_and(|found| found.processes.iter().any(|p| is_forwarder(&p.get_name())))
            })
    }

    /// Whether the target still uses any of the ports it was found on, as far as
    /// killport can tell.
    fn uses_its_ports(&self, target: &FoundTarget) -> bool {
        // The ports of a container stay in use for as long as it runs, and other
        // targets can only be recognized by their process ID.
        if target.killable.get_pid().is_none() {
            return true;
        }
        target.ports.iter().any(|port| {
            let found = self
                .process_finder
                .find_processes_on_port(*port, Protocols::TcpAndUdp);
            // The target can't always be seen anymore while it exits.
            found.map_or(true, |found| {
                !found.other_owners.is_empty()
                    || found
                        .processes
                        .iter()
                        .any(|process| is_same_target(&**process, &*target.killable))
            })
        })
    }
}

/// Leaves out the processes that containers depend on, so that they don't go down by
/// accident. The container that uses the port can be unknown, because it belongs to
/// another container runtime, for example.
fn protect_containers(
    port: u16,
    processes: Vec<Box<dyn Killable>>,
    is_also_protected: impl Fn(&str) -> bool,
) -> Result<Vec<Box<dyn Killable>>, Error> {
    let (protected, others): (Vec<_>, Vec<_>) = processes.into_iter().partition(|process| {
        let name = process.get_name();
        is_container_runtime(&name) || is_also_protected(&name)
    });
    let owner = protected.first().map(|process| {
        format!(
            "'{}', which containers or virtual machines depend on. \
             Use --mode process to kill it anyway",
            process.get_name()
        )
    });
    report_other_owners(port, others, owner)
}

/// Whether both are the same process or container.
fn is_same_target(a: &dyn Killable, b: &dyn Killable) -> bool {
    a.get_type() == b.get_type()
        && match a.get_type() {
            KillableType::Container => a.get_name() == b.get_name(),
            KillableType::Process => a.get_pid().is_some() && a.get_pid() == b.get_pid(),
        }
}

/// Decides how to go on when the container runtime can't be used.
fn containers_unknown(error: Error, mode: Mode) -> Containers {
    if mode == Mode::Auto {
        if error.kind() == ErrorKind::PermissionDenied {
            // That's normal for many users. The processes that forward the ports of
            // containers belong to someone else then, so they can't be killed either.
            debug!("Containers were not checked: {error}");
            return Containers::None;
        }
        warn!("Containers were not checked: {error}");
    }
    Containers::Unknown(error)
}

/// Copies an error that applies to several ports, because it can't be cloned.
fn copy_error(error: &Error) -> Error {
    Error::new(error.kind(), error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use nix::sys::signal::Signal;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    // ─── Mock implementations for testing orchestration logic ────────────

    struct MockKillable {
        kill_result: Result<bool, Error>,
        killable_type: KillableType,
        name: String,
        kill_called: RefCell<bool>,
    }

    impl MockKillable {
        fn process(name: &str) -> Self {
            Self {
                kill_result: Ok(true),
                killable_type: KillableType::Process,
                name: name.to_string(),
                kill_called: RefCell::new(false),
            }
        }

        fn with_kill_result(mut self, result: Result<bool, Error>) -> Self {
            self.kill_result = result;
            self
        }
    }

    impl Killable for MockKillable {
        fn kill(&self, _signal: KillportSignal) -> Result<bool, Error> {
            *self.kill_called.borrow_mut() = true;
            match &self.kill_result {
                Ok(v) => Ok(*v),
                Err(e) => Err(Error::new(e.kind(), e.to_string())),
            }
        }

        fn get_type(&self) -> KillableType {
            self.killable_type.clone()
        }

        fn get_name(&self) -> String {
            self.name.clone()
        }
    }

    struct FnProcessFinder<F: Fn(u16) -> Result<Vec<Box<dyn Killable>>, Error>> {
        finder: F,
    }

    impl<F: Fn(u16) -> Result<Vec<Box<dyn Killable>>, Error>> ProcessFinder for FnProcessFinder<F> {
        fn find_target_processes(&self, port: u16) -> Result<Vec<Box<dyn Killable>>, Error> {
            (self.finder)(port)
        }
    }

    struct FnContainerOps<
        P: Fn() -> Result<bool, Error>,
        C: Fn(u16) -> Result<Vec<Container>, Error>,
        K: Fn(&str, KillportSignal) -> Result<bool, Error>,
    > {
        is_present: P,
        find_containers: C,
        kill_container: K,
    }

    impl<
            P: Fn() -> Result<bool, Error>,
            C: Fn(u16) -> Result<Vec<Container>, Error>,
            K: Fn(&str, KillportSignal) -> Result<bool, Error>,
        > ContainerOps for FnContainerOps<P, C, K>
    {
        fn is_available(&self) -> Result<bool, Error> {
            (self.is_present)()
        }

        fn find_target_containers(&self, port: u16) -> Result<Vec<Container>, Error> {
            (self.find_containers)(port)
        }

        fn kill_container(&self, name: &str, signal: KillportSignal) -> Result<bool, Error> {
            (self.kill_container)(name, signal)
        }
    }

    #[allow(clippy::type_complexity)]
    fn no_containers() -> FnContainerOps<
        impl Fn() -> Result<bool, Error>,
        impl Fn(u16) -> Result<Vec<Container>, Error>,
        impl Fn(&str, KillportSignal) -> Result<bool, Error>,
    > {
        FnContainerOps {
            is_present: || Ok(false),
            find_containers: |_| Ok(vec![]),
            kill_container: |_, _| Ok(true),
        }
    }

    #[allow(clippy::type_complexity)]
    fn with_containers(
        containers: Vec<String>,
    ) -> FnContainerOps<
        impl Fn() -> Result<bool, Error>,
        impl Fn(u16) -> Result<Vec<Container>, Error>,
        impl Fn(&str, KillportSignal) -> Result<bool, Error>,
    > {
        FnContainerOps {
            is_present: || Ok(true),
            find_containers: move |_| {
                Ok(containers
                    .iter()
                    .map(|n| Container { name: n.clone() })
                    .collect())
            },
            kill_container: |_, _| Ok(true),
        }
    }

    fn signal() -> KillportSignal {
        #[cfg(unix)]
        {
            KillportSignal(Signal::SIGKILL)
        }
        #[cfg(not(unix))]
        {
            KillportSignal("SIGKILL".to_string())
        }
    }

    // ─── Orchestration Tests: find_target_killables ──────────────────────

    #[test]
    fn test_find_killables_mode_auto_no_containers() {
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p])
            },
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_type(), KillableType::Process);
        assert_eq!(results[0].get_name(), "my_app");
    }

    #[test]
    fn test_find_killables_containers_found_skips_all_processes() {
        // When containers are found on a port, ALL native processes are skipped
        // because they are port forwarders (docker-proxy, OrbStack Helper, etc.)
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("OrbStack Helper"));
                Ok(vec![p])
            },
        };
        let ct = with_containers(vec!["nginx".to_string()]);
        let kp = Killport::new(finder, ct);
        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        // Only the container — native process is a port forwarder and must be skipped
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_type(), KillableType::Container);
        assert_eq!(results[0].get_name(), "nginx");
    }

    #[test]
    fn test_find_killables_no_containers_keeps_all_processes() {
        // When no containers are found, all native processes are returned
        // regardless of their name (docker-proxy, orbstack, etc.)
        let finder = FnProcessFinder {
            finder: |_| {
                let p1: Box<dyn Killable> = Box::new(MockKillable::process("docker-proxy"));
                let p2: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p1, p2])
            },
        };
        let ct = with_containers(vec![]); // runtime present, no containers
        let kp = Killport::new(finder, ct);
        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        // Both returned — no containers means these are real targets
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].get_name(), "docker-proxy");
        assert_eq!(results[1].get_name(), "my_app");
    }

    #[test]
    fn test_find_killables_runtime_absent_returns_all_processes() {
        // When container runtime is NOT present, all processes are returned
        let finder = FnProcessFinder {
            finder: |_| {
                let p1: Box<dyn Killable> = Box::new(MockKillable::process("docker-proxy"));
                let p2: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p1, p2])
            },
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].get_name(), "docker-proxy");
        assert_eq!(results[1].get_name(), "my_app");
    }

    #[test]
    fn test_find_killables_process_mode_skips_containers() {
        // In Process mode, container runtime is never checked — all processes returned
        let finder = FnProcessFinder {
            finder: |_| {
                let p1: Box<dyn Killable> = Box::new(MockKillable::process("docker-proxy"));
                let p2: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p1, p2])
            },
        };
        let ct = FnContainerOps {
            is_present: || panic!("Container runtime should not be checked in Process mode"),
            find_containers: |_| panic!("Container runtime should not be checked in Process mode"),
            kill_container: |_, _| {
                panic!("Container runtime should not be checked in Process mode")
            },
        };
        let kp = Killport::new(finder, ct);
        let results = kp.find_target_killables(8080, Mode::Process).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].get_name(), "docker-proxy");
        assert_eq!(results[1].get_name(), "my_app");
    }

    #[test]
    fn test_find_killables_multiple_containers_skips_processes() {
        // Multiple port forwarder processes should all be skipped
        let finder = FnProcessFinder {
            finder: |_| {
                let p1: Box<dyn Killable> = Box::new(MockKillable::process("docker-proxy"));
                let p2: Box<dyn Killable> = Box::new(MockKillable::process("dockerd"));
                Ok(vec![p1, p2])
            },
        };
        let ct = with_containers(vec!["nginx".to_string()]);
        let kp = Killport::new(finder, ct);
        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_type(), KillableType::Container);
        assert_eq!(results[0].get_name(), "nginx");
    }

    #[test]
    fn test_find_killables_rejects_port_zero() {
        let finder = FnProcessFinder {
            finder: |_| panic!("Port 0 should be rejected before any lookup"),
        };
        let kp = Killport::new(finder, no_containers());
        let result = kp.find_target_killables(0, Mode::Auto);
        assert_eq!(result.err().unwrap().kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn test_find_killables_mode_process_only() {
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p])
            },
        };
        // Container runtime should never be checked in Process mode
        let ct = FnContainerOps {
            is_present: || panic!("Container runtime should not be checked in Process mode"),
            find_containers: |_| panic!("Container runtime should not be checked in Process mode"),
            kill_container: |_, _| {
                panic!("Container runtime should not be checked in Process mode")
            },
        };
        let kp = Killport::new(finder, ct);
        let results = kp.find_target_killables(8080, Mode::Process).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_type(), KillableType::Process);
    }

    #[test]
    fn test_find_killables_mode_container_only() {
        let finder = FnProcessFinder {
            finder: |_| panic!("Process finder should not be called in Container mode"),
        };
        let ct = with_containers(vec!["redis".to_string()]);
        let kp = Killport::new(finder, ct);
        let results = kp.find_target_killables(8080, Mode::Container).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_type(), KillableType::Container);
        assert_eq!(results[0].get_name(), "redis");
    }

    #[test]
    fn test_find_killables_empty_results() {
        let finder = FnProcessFinder {
            finder: |_| Ok(vec![]),
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_find_killables_process_finder_error() {
        let finder = FnProcessFinder {
            finder: |_| {
                Err(Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "access denied",
                ))
            },
        };
        let kp = Killport::new(finder, no_containers());
        let result = kp.find_target_killables(8080, Mode::Auto);
        assert!(result.is_err());
        let err = result.err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn test_find_killables_container_check_error() {
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p])
            },
        };
        let ct = FnContainerOps {
            is_present: || Err(Error::other("container runtime error")),
            find_containers: |_| panic!("The container runtime doesn't work"),
            kill_container: |_, _| Ok(true),
        };
        let kp = Killport::new(finder, ct);

        // It's unknown whether a container uses the port.
        let error = kp.find_target_killables(8080, Mode::Container).err();
        assert_eq!(error.unwrap().to_string(), "container runtime error");

        // Processes can still be found.
        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_name(), "my_app");
    }

    #[test]
    fn test_find_killables_container_find_error() {
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p])
            },
        };
        let ct = FnContainerOps {
            is_present: || Ok(true),
            find_containers: |_| Err(Error::other("container error")),
            kill_container: |_, _| Ok(true),
        };
        let kp = Killport::new(finder, ct);

        let error = kp.find_target_killables(8080, Mode::Container).err();
        assert_eq!(error.unwrap().to_string(), "container error");

        let results = kp.find_target_killables(8080, Mode::Auto).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_name(), "my_app");
    }

    #[test]
    fn test_find_killables_protects_containers() {
        // What is found on a port that no container seems to use
        let find = |processes: &'static [&'static str], runtime: Result<bool, ErrorKind>, mode| {
            let finder = FnProcessFinder {
                finder: move |_| {
                    let processes = processes.iter().map(|name| MockKillable::process(name));
                    Ok(processes.map(|p| Box::new(p) as _).collect())
                },
            };
            let ct = FnContainerOps {
                is_present: move || runtime.map_err(Error::from),
                find_containers: |_| Ok(vec![]),
                kill_container: |_, _| Ok(true),
            };
            match Killport::new(finder, ct).find_target_killables(8080, mode) {
                Ok(found) => {
                    let names: Vec<String> = found.iter().map(|p| p.get_name()).collect();
                    names.join(", ")
                }
                Err(e) => e.to_string(),
            }
        };
        let no_answer = Err(ErrorKind::TimedOut);

        // All containers depend on it.
        let backend = &["com.docker.backend"];
        for runtime in [Ok(true), Ok(false), no_answer] {
            assert_eq!(
                find(backend, runtime, Mode::Auto),
                "In use by 'com.docker.backend', which containers or virtual machines \
                 depend on. Use --mode process to kill it anyway"
            );
            assert_eq!(find(backend, runtime, Mode::Process), "com.docker.backend");
        }
        let both = &["com.docker.backend", "node"];
        assert_eq!(find(both, Ok(true), Mode::Auto), "node");

        // It's a leftover, unless Docker can't be asked about its container.
        let proxy = &["docker-proxy"];
        assert_eq!(find(proxy, Ok(true), Mode::Auto), "docker-proxy");
        assert_eq!(find(proxy, Ok(false), Mode::Auto), "docker-proxy");
        assert_eq!(find(proxy, no_answer, Mode::Process), "docker-proxy");
        assert_eq!(
            find(proxy, no_answer, Mode::Auto),
            "In use by 'docker-proxy', which containers or virtual machines depend on. \
             Use --mode process to kill it anyway"
        );
    }

    #[test]
    fn test_find_killables_besides_containers() {
        struct Containers(&'static [&'static str], &'static [&'static str], bool);
        impl ContainerOps for Containers {
            fn is_available(&self) -> Result<bool, Error> {
                Ok(true)
            }
            fn find_target_containers(&self, _: u16) -> Result<Vec<Container>, Error> {
                panic!("This doesn't tell how they use the port")
            }
            fn find_containers_on_port(&self, _: u16) -> Result<FoundContainers, Error> {
                let name = |name: &&str| name.to_string();
                Ok(FoundContainers {
                    containers: self
                        .0
                        .iter()
                        .map(name)
                        .map(|name| Container { name })
                        .collect(),
                    sharing: self.1.iter().map(name).collect(),
                    leaves_tcp: self.2,
                })
            }
            fn kill_container(&self, _: &str, _: KillportSignal) -> Result<bool, Error> {
                Ok(true)
            }
        }
        struct TcpProcess(&'static str);
        impl ProcessFinder for TcpProcess {
            fn find_target_processes(&self, _: u16) -> Result<Vec<Box<dyn Killable>>, Error> {
                panic!("This can find the process that forwards the UDP port")
            }
            fn find_processes_on_port(
                &self,
                _: u16,
                protocols: Protocols,
            ) -> Result<FoundProcesses, Error> {
                assert_eq!(protocols, Protocols::Tcp);
                let (name, other_owner) = match self.0 {
                    "" => (None, None),
                    "hidden" => (None, Some("someone else".to_string())),
                    name => (Some(name), None),
                };
                let processes = name.into_iter().map(MockKillable::process);
                Ok(FoundProcesses {
                    processes: processes.map(|p| Box::new(p) as _).collect(),
                    other_owners: other_owner.into_iter().collect(),
                })
            }
        }
        let find = |process, containers, mode| {
            let kp = Killport::new(TcpProcess(process), containers);
            match kp.find_target_killables(8080, mode) {
                Ok(found) => {
                    let names: Vec<String> = found.iter().map(|p| p.get_name()).collect();
                    names.join(", ")
                }
                Err(e) => e.to_string(),
            }
        };

        // Only UDP is published, so a process can use the port for TCP.
        let dns = || Containers(&["dns"], &[], true);
        assert_eq!(find("node", dns(), Mode::Auto), "dns, node");
        assert_eq!(find("node", dns(), Mode::Container), "dns");
        for process in ["", "hidden", "com.docker.backend", "docker-proxy"] {
            assert_eq!(find(process, dns(), Mode::Auto), "dns", "{process}");
        }
        let web = Containers(&["web"], &[], false);
        assert_eq!(find("node", web, Mode::Auto), "web");

        // Nothing is killed if it isn't clear which container uses the port.
        let shared = "In use by containers that share a network: 'app', 'db'. \
                      killport can't tell which one uses the port, so stop them yourself";
        for mode in [Mode::Auto, Mode::Container] {
            let pod = Containers(&[], &["app", "db"], false);
            assert_eq!(find("node", pod, mode), shared);
        }
        let web_and_pod = Containers(&["web"], &["app", "db"], false);
        assert_eq!(find("node", web_and_pod, Mode::Auto), "web");
    }

    #[test]
    fn test_native_process_finder_protocols() {
        // Whether this process is found, and whether it's found for TCP
        let find = |port: u16| {
            [Protocols::TcpAndUdp, Protocols::Tcp].map(|protocols| {
                let found = NativeProcessFinder.find_processes_on_port(port, protocols);
                !found.unwrap().processes.is_empty()
            })
        };
        // Other tests can use the same port for the other protocol.
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = udp.local_addr().unwrap().port();
        if let Ok(tcp) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            assert_eq!(find(port), [true, true]);
            drop(tcp);
            assert_eq!(find(port), [true, false]);
        }
    }

    // ─── Orchestration Tests: kill_service_by_port ───────────────────────

    #[test]
    fn test_kill_service_actual_kill_succeeds() {
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p])
            },
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp
            .kill_service_by_port(8080, signal(), Mode::Auto, false)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, KillableType::Process);
        assert_eq!(results[0].1, "my_app");
    }

    #[test]
    fn test_kill_service_kill_returns_false() {
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> =
                    Box::new(MockKillable::process("my_app").with_kill_result(Ok(false)));
                Ok(vec![p])
            },
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp
            .kill_service_by_port(8080, signal(), Mode::Auto, false)
            .unwrap();
        assert!(
            results.is_empty(),
            "Process that returned false should not be in results"
        );
    }

    #[test]
    fn test_kill_service_kill_error_propagates() {
        let finder =
            FnProcessFinder {
                finder: |_| {
                    let p: Box<dyn Killable> =
                        Box::new(MockKillable::process("my_app").with_kill_result(Err(
                            Error::new(std::io::ErrorKind::PermissionDenied, "EPERM"),
                        )));
                    Ok(vec![p])
                },
            };
        let kp = Killport::new(finder, no_containers());
        let result = kp.kill_service_by_port(8080, signal(), Mode::Auto, false);
        assert!(result.is_err());
    }

    #[test]
    fn test_kill_service_dry_run_collects_without_killing() {
        // We can't directly check kill_called on the mock since it's moved,
        // but we can verify the results are collected and the names match
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("my_app"));
                Ok(vec![p])
            },
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp
            .kill_service_by_port(8080, signal(), Mode::Auto, true)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, KillableType::Process);
        assert_eq!(results[0].1, "my_app");
    }

    #[test]
    fn test_kill_service_dry_run_empty() {
        let finder = FnProcessFinder {
            finder: |_| Ok(vec![]),
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp
            .kill_service_by_port(8080, signal(), Mode::Auto, true)
            .unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_kill_service_multiple_targets_no_containers() {
        // Multiple processes, no containers — all get killed
        let finder = FnProcessFinder {
            finder: |_| {
                let p1: Box<dyn Killable> = Box::new(MockKillable::process("app1"));
                let p2: Box<dyn Killable> = Box::new(MockKillable::process("app2"));
                Ok(vec![p1, p2])
            },
        };
        let kp = Killport::new(finder, no_containers());
        let results = kp
            .kill_service_by_port(8080, signal(), Mode::Auto, true)
            .unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].1, "app1");
        assert_eq!(results[1].1, "app2");
    }

    #[test]
    fn test_kill_service_container_found_skips_processes() {
        // When a container is found, only the container is killed (processes are port forwarders)
        let finder = FnProcessFinder {
            finder: |_| {
                let p: Box<dyn Killable> = Box::new(MockKillable::process("OrbStack Helper"));
                Ok(vec![p])
            },
        };
        let ct = with_containers(vec!["nginx".to_string()]);
        let kp = Killport::new(finder, ct);
        let results = kp
            .kill_service_by_port(8080, signal(), Mode::Auto, true)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, KillableType::Container);
        assert_eq!(results[0].1, "nginx");
    }

    #[test]
    fn test_kill_service_container_killed_via_ops() {
        // Container kills must route through ContainerOps (shared runtime),
        // not through the standalone Killable impl.
        let finder = FnProcessFinder {
            finder: |_| Ok(vec![]),
        };
        let ct = FnContainerOps {
            is_present: || Ok(true),
            find_containers: |_| {
                Ok(vec![Container {
                    name: "nginx".to_string(),
                }])
            },
            kill_container: |name, _| {
                assert_eq!(name, "nginx");
                Ok(true)
            },
        };
        let kp = Killport::new(finder, ct);
        let results = kp
            .kill_service_by_port(8080, signal(), Mode::Container, false)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, KillableType::Container);
        assert_eq!(results[0].1, "nginx");
    }

    #[test]
    fn test_kill_service_container_kill_error_propagates() {
        let finder = FnProcessFinder {
            finder: |_| Ok(vec![]),
        };
        let ct = FnContainerOps {
            is_present: || Ok(true),
            find_containers: |_| {
                Ok(vec![Container {
                    name: "nginx".to_string(),
                }])
            },
            kill_container: |_, _| Err(Error::other("docker kill failed")),
        };
        let kp = Killport::new(finder, ct);
        let result = kp.kill_service_by_port(8080, signal(), Mode::Container, false);
        assert!(result.is_err());
    }

    // ─── Orchestration Tests: kill_services_by_ports ─────────────────────

    /// A process that writes down what happens to it.
    #[derive(Clone)]
    struct LoggedProcess {
        name: &'static str,
        pid: Option<u32>,
        /// How often it still runs when asked.
        running: Rc<Cell<usize>>,
        log: Rc<RefCell<Vec<String>>>,
    }

    impl LoggedProcess {
        fn new(name: &'static str, pid: u32) -> Self {
            Self {
                name,
                pid: Some(pid),
                running: Rc::default(),
                log: Rc::default(),
            }
        }

        fn running(self, times: usize) -> Self {
            self.running.set(times);
            self
        }

        fn log_to(mut self, other: &Self) -> Self {
            self.log = other.log.clone();
            self
        }

        fn log(&self) -> String {
            self.log.borrow().join(", ")
        }
    }

    impl Killable for LoggedProcess {
        fn kill(&self, signal: KillportSignal) -> Result<bool, Error> {
            self.log
                .borrow_mut()
                .push(format!("{signal} {}", self.name));
            match self.name {
                "protected" => Err(Error::new(ErrorKind::PermissionDenied, "EPERM")),
                "vanished" => Ok(false),
                _ => Ok(true),
            }
        }

        fn get_type(&self) -> KillableType {
            KillableType::Process
        }

        fn get_name(&self) -> String {
            self.name.to_string()
        }

        fn get_pid(&self) -> Option<u32> {
            self.pid
        }

        fn is_running(&self) -> Result<bool, Error> {
            self.log.borrow_mut().push(format!("check {}", self.name));
            let running = self.running.get();
            self.running.set(running.saturating_sub(1));
            Ok(running > 0)
        }
    }

    /// Finds each process on the ports next to it.
    #[allow(clippy::type_complexity)]
    fn processes(
        processes: Vec<(LoggedProcess, Vec<u16>)>,
    ) -> FnProcessFinder<impl Fn(u16) -> Result<Vec<Box<dyn Killable>>, Error>> {
        FnProcessFinder {
            finder: move |port| {
                Ok(processes
                    .iter()
                    .filter(|(_, ports)| ports.contains(&port))
                    .map(|(process, _)| Box::new(process.clone()) as Box<dyn Killable>)
                    .collect())
            },
        }
    }

    /// Writes results as "port: name outcome, name outcome; port: ...".
    fn describe(results: Vec<PortResult>) -> String {
        let describe_target = |target: Target| match target.outcome {
            Ok(outcome) => format!("{} {outcome:?}", target.name),
            Err(e) => format!("{} {:?}", target.name, e.kind()),
        };
        let describe_port = |result: PortResult| match result.targets {
            Ok(targets) => {
                let targets: Vec<String> = targets.into_iter().map(describe_target).collect();
                format!("{}: {}", result.port, targets.join(", "))
            }
            Err(e) => format!("{}: {e}", result.port),
        };
        let ports: Vec<String> = results.into_iter().map(describe_port).collect();
        ports.join("; ")
    }

    #[test]
    fn test_kill_services_process_on_several_ports() {
        let app = LoggedProcess::new("app", 42);
        let kp = Killport::new(processes(vec![(app.clone(), vec![1, 3])]), no_containers());
        let results = kp.kill_services_by_ports(&[1, 2, 3], signal(), Mode::Auto, false);
        assert_eq!(describe(results), "1: app Killed; 2: ; 3: app Killed");
        assert_eq!(app.log(), "SIGKILL app, check app");
    }

    #[test]
    fn test_kill_services_repeated_port() {
        let app = LoggedProcess::new("app", 42);
        let kp = Killport::new(processes(vec![(app.clone(), vec![1])]), no_containers());
        let results = kp.kill_services_by_ports(&[1, 2, 1, 2], signal(), Mode::Auto, false);
        assert_eq!(describe(results), "1: app Killed; 2: ");
        assert_eq!(app.log(), "SIGKILL app, check app");
    }

    #[test]
    fn test_kill_services_different_processes_with_the_same_name() {
        let first = LoggedProcess::new("node", 42);
        let second = LoggedProcess::new("node", 43).log_to(&first);
        let mut unknown = LoggedProcess::new("node", 0).log_to(&first);
        unknown.pid = None;
        let found = vec![
            (first.clone(), vec![1]),
            (second, vec![1, 2]),
            (unknown, vec![1, 2]),
        ];
        let kp = Killport::new(processes(found), no_containers());
        let results = kp.kill_services_by_ports(&[1, 2], signal(), Mode::Auto, false);
        assert_eq!(
            describe(results),
            "1: node Killed, node Killed, node Killed; 2: node Killed, node Killed"
        );
        // Without a process ID there is no telling whether it's the same one.
        assert_eq!(first.log().matches("SIGKILL").count(), 4);
    }

    #[test]
    fn test_kill_services_container_on_several_ports() {
        let kills = Cell::new(0);
        let ct = FnContainerOps {
            is_present: || Ok(true),
            find_containers: |_| {
                Ok(vec![Container {
                    name: "nginx".to_string(),
                }])
            },
            kill_container: |_, _| {
                kills.set(kills.get() + 1);
                Ok(true)
            },
        };
        let kp = Killport::new(processes(vec![]), ct);
        let results = kp.kill_services_by_ports(&[80, 443], signal(), Mode::Auto, false);
        assert_eq!(describe(results), "80: nginx Killed; 443: nginx Killed");
        assert_eq!(kills.get(), 1);
    }

    #[test]
    fn test_kill_services_signals_all_before_waiting() {
        let server = LoggedProcess::new("server", 42).running(2);
        let worker = LoggedProcess::new("worker", 43).log_to(&server);
        let found = vec![(server.clone(), vec![1]), (worker, vec![1])];
        let kp = Killport::new(processes(found), no_containers());
        let results = kp.kill_services_by_ports(&[1], signal(), Mode::Auto, false);
        assert_eq!(describe(results), "1: server Killed, worker Killed");
        assert_eq!(
            server.log(),
            "SIGKILL server, SIGKILL worker, check server, check server, check server, check worker"
        );
    }

    #[test]
    fn test_kill_services_one_failure_does_not_stop_the_rest() {
        let found = vec![
            (LoggedProcess::new("vanished", 1), vec![1, 2]),
            (LoggedProcess::new("protected", 2), vec![1]),
            (LoggedProcess::new("app", 3), vec![1]),
        ];
        let kp = Killport::new(processes(found), no_containers());
        let results = kp.kill_services_by_ports(&[1, 2], signal(), Mode::Auto, false);
        assert_eq!(
            describe(results),
            "1: protected PermissionDenied, app Killed; 2: "
        );
    }

    #[test]
    fn test_kill_services_still_running() {
        for (signal, expected) in [
            (
                "SIGTERM",
                "Sent SIGTERM to process 'app', but it's still running 0 seconds later. \
                 Run killport without --signal to force it to stop",
            ),
            (
                "SIGKILL",
                "Sent SIGKILL to process 'app', but it's still running 0 seconds later",
            ),
        ] {
            let app = LoggedProcess::new("app", 42).running(usize::MAX);
            let mut kp = Killport::new(processes(vec![(app, vec![1, 2])]), no_containers());
            kp.exit_timeout = Duration::from_millis(50);
            let signal: KillportSignal = signal.parse().unwrap();

            let results = kp.kill_services_by_ports(&[1, 2], signal.clone(), Mode::Auto, false);
            assert_eq!(describe(results), "1: app TimedOut; 2: app TimedOut");

            let result = kp.kill_service_by_port(1, signal, Mode::Auto, false);
            assert_eq!(result.unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn test_kill_services_stopped_listening() {
        // What is on the port after the process got the signal
        #[derive(Clone, Copy)]
        enum Later {
            Nothing,
            AnotherProcess,
            Unknown,
        }
        for (later, expected) in [
            (Later::Nothing, "1: app StoppedListening"),
            (Later::AnotherProcess, "1: app StoppedListening"),
            (Later::Unknown, "1: app TimedOut"),
        ] {
            let app = LoggedProcess::new("app", 42).running(usize::MAX);
            let lookups = Cell::new(0);
            let finder = FnProcessFinder {
                finder: |_| {
                    lookups.set(lookups.get() + 1);
                    match later {
                        _ if lookups.get() == 1 => Ok(vec![Box::new(app.clone()) as _]),
                        Later::Nothing => Ok(vec![]),
                        Later::AnotherProcess => {
                            Ok(vec![Box::new(LoggedProcess::new("app", 43)) as _])
                        }
                        Later::Unknown => Err(ErrorKind::PermissionDenied.into()),
                    }
                },
            };
            let mut kp = Killport::new(finder, no_containers());
            kp.exit_timeout = Duration::from_millis(50);
            let signal = "SIGTERM".parse().unwrap();
            let results = kp.kill_services_by_ports(&[1], signal, Mode::Auto, false);
            assert_eq!(describe(results), expected);
        }
    }

    #[test]
    fn test_kill_services_signal_that_does_not_end_a_program() {
        let reloaded = LoggedProcess::new("nginx", 42).running(usize::MAX);
        let killed = LoggedProcess::new("node", 43);
        let found = vec![(reloaded, vec![1]), (killed, vec![2])];
        let mut kp = Killport::new(processes(found), no_containers());
        kp.exit_timeout = Duration::from_millis(50);
        let signal = "SIGHUP".parse().unwrap();
        let results = kp.kill_services_by_ports(&[1, 2], signal, Mode::Auto, false);
        assert_eq!(describe(results), "1: nginx Signaled; 2: node Killed");
    }

    #[test]
    fn test_kill_services_container_that_keeps_running() {
        struct Stubborn;
        impl ContainerOps for Stubborn {
            fn is_available(&self) -> Result<bool, Error> {
                Ok(true)
            }
            fn find_target_containers(&self, _: u16) -> Result<Vec<Container>, Error> {
                Ok(vec![Container {
                    name: "db".to_string(),
                }])
            }
            fn kill_container(&self, _: &str, _: KillportSignal) -> Result<bool, Error> {
                Ok(true)
            }
            fn is_container_running(&self, name: &str) -> Result<bool, Error> {
                Ok(name == "db")
            }
        }
        let mut kp = Killport::new(processes(vec![]), Stubborn);
        kp.exit_timeout = Duration::from_millis(50);
        let signal = "SIGTERM".parse().unwrap();
        let result = kp.kill_service_by_port(1, signal, Mode::Auto, false);
        assert_eq!(
            result.unwrap_err().to_string(),
            "Sent SIGTERM to container 'db', but it's still running 0 seconds later. \
             Run killport without --signal to force it to stop"
        );
    }

    #[test]
    fn test_kill_services_waits_until_the_port_is_closed() {
        // How often the port is looked up, if this is what uses it the first times
        let lookups = |process: &'static str, times: usize, timeout: Duration| {
            let lookups = Cell::new(0);
            let finder = FnProcessFinder {
                finder: |_| {
                    lookups.set(lookups.get() + 1);
                    let found = (lookups.get() <= times).then(|| MockKillable::process(process));
                    Ok(found.into_iter().map(|p| Box::new(p) as _).collect())
                },
            };
            let mut kp = Killport::new(finder, with_containers(vec!["nginx".to_string()]));
            kp.exit_timeout = timeout;
            for mode in [Mode::Auto, Mode::Container] {
                lookups.set(0);
                let results = kp.kill_services_by_ports(&[1], signal(), mode, false);
                assert_eq!(describe(results), "1: nginx Killed");
            }
            lookups.get()
        };
        for forwarder in [
            "OrbStack Helper",
            "docker-proxy",
            "ssh: /x/_lima/y/ssh.sock",
        ] {
            assert_eq!(lookups(forwarder, 3, EXIT_TIMEOUT), 4, "{forwarder}");
        }
        // The container is gone, even if its port stays open.
        let short = Duration::from_millis(100);
        assert!(lookups("OrbStack Helper", usize::MAX, short) > 1);
        // Another program on the port has nothing to do with the container.
        assert_eq!(lookups("postgres", usize::MAX, EXIT_TIMEOUT), 1);
    }

    thread_local! {
        /// The warnings of the test that runs in this thread.
        static WARNINGS: RefCell<Vec<String>> = const { RefCell::new(vec![]) };
    }

    struct RecordWarnings;

    impl log::Log for RecordWarnings {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() == log::Level::Warn
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                WARNINGS.with_borrow_mut(|warnings| warnings.push(record.args().to_string()));
            }
        }

        fn flush(&self) {}
    }

    #[test]
    fn test_kill_services_reports_other_owners_once() {
        /// Finds a process the first times, and always finds someone else, too.
        struct SharedPort(LoggedProcess, Cell<usize>);
        impl ProcessFinder for SharedPort {
            fn find_target_processes(&self, _: u16) -> Result<Vec<Box<dyn Killable>>, Error> {
                panic!("This reports the others each time")
            }
            fn find_processes_on_port(
                &self,
                _: u16,
                _: Protocols,
            ) -> Result<FoundProcesses, Error> {
                let times = self.1.get();
                self.1.set(times.saturating_sub(1));
                let process = (times > 0).then(|| Box::new(self.0.clone()) as _);
                Ok(FoundProcesses {
                    processes: process.into_iter().collect(),
                    other_owners: vec!["someone else".to_string()],
                })
            }
        }
        let _ = log::set_logger(&RecordWarnings);
        log::set_max_level(log::LevelFilter::Warn);

        let kill = |process, times, containers: &[&str]| {
            WARNINGS.take();
            let process = LoggedProcess::new(process, 42).running(usize::MAX);
            let containers = containers.iter().map(|name| name.to_string()).collect();
            let finder = SharedPort(process, Cell::new(times));
            let mut kp = Killport::new(finder, with_containers(containers));
            kp.exit_timeout = Duration::from_millis(100);
            let results = kp.kill_services_by_ports(&[1], signal(), Mode::Auto, false);
            format!("{} {:?}", describe(results), WARNINGS.take())
        };
        let once = r#"["Port 1: Also in use by someone else"]"#;
        assert_eq!(kill("app", 0, &[]), "1: In use by someone else []");
        assert_eq!(
            kill("app", usize::MAX, &[]),
            format!("1: app TimedOut {once}")
        );
        // It can't be seen anymore, so maybe it's the one that still uses the port.
        assert_eq!(kill("app", 1, &[]), format!("1: app TimedOut {once}"));
        // While killport waits for the port of a container, it looks many times.
        assert_eq!(
            kill("OrbStack Helper", usize::MAX, &["web"]),
            "1: web Killed []"
        );
    }

    #[test]
    fn test_kill_services_dry_run() {
        let app = LoggedProcess::new("app", 42);
        let kp = Killport::new(processes(vec![(app.clone(), vec![1, 2])]), no_containers());
        let results = kp.kill_services_by_ports(&[1, 2], signal(), Mode::Auto, true);
        assert_eq!(describe(results), "1: app WouldKill; 2: app WouldKill");
        assert_eq!(app.log(), "");
    }

    #[test]
    fn test_kill_services_asks_broken_container_runtime_once() {
        // Each attempt can take seconds, so there must not be one for each port.
        let checks = Cell::new(0);
        let lookups = Cell::new(0);
        let runtime = |works: bool| FnContainerOps {
            is_present: {
                let checks = &checks;
                move || {
                    checks.set(checks.get() + 1);
                    works
                        .then_some(true)
                        .ok_or_else(|| Error::new(ErrorKind::TimedOut, "no answer"))
                }
            },
            find_containers: |_| {
                lookups.set(lookups.get() + 1);
                Err(Error::new(ErrorKind::TimedOut, "no answer"))
            },
            kill_container: |_, _| Ok(true),
        };

        // It doesn't respond at all.
        let kp = Killport::new(processes(vec![]), runtime(false));
        let results = kp.kill_services_by_ports(&[1, 2], signal(), Mode::Container, false);
        assert_eq!(describe(results), "1: no answer; 2: no answer");
        let results = kp.kill_services_by_ports(&[1, 2], signal(), Mode::Auto, false);
        assert_eq!(describe(results), "1: ; 2: ");
        assert_eq!((checks.get(), lookups.get()), (2, 0));

        // It stops responding later.
        let kp = Killport::new(processes(vec![]), runtime(true));
        let results = kp.kill_services_by_ports(&[1, 2], signal(), Mode::Container, false);
        assert_eq!(describe(results), "1: no answer; 2: no answer");
        assert_eq!((checks.get(), lookups.get()), (3, 1));
    }
}
