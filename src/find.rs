//! Finds out what uses a port, and whether killport may kill it.

use crate::system::{
    Container, Owner, Process, Protocol, PublishedContainer, Role, Socket, System,
};
use crate::{Mode, PortRange};
use log::{debug, warn};
use std::fmt;
use std::io::{ErrorKind, Result};

/// A process or container that listens on a port.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Listener {
    /// The port.
    pub port: u16,
    /// The protocols that it uses on this port.
    pub protocols: Vec<Protocol>,
    /// The process or container.
    pub service: Service,
    /// Why killport refuses to kill it because of this port. It's `None` if killport doesn't.
    ///
    /// The same process can use another port that is reason enough. If killport gets both, it
    /// kills the process.
    pub refusal: Option<Refusal>,
}

impl Listener {
    /// Whether both are the same process or container on the same port.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.port == other.port && self.service.is_same(&other.service)
    }
}

/// Something that can listen on a port.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Service {
    /// A native process.
    Process(Process),
    /// A container that publishes the port.
    Container(Container),
    /// A process that the system doesn't show.
    #[non_exhaustive]
    Hidden {
        /// The user that it belongs to, if the system tells.
        user: Option<String>,
        /// The processes that it can be, if there is a hint. Windows only tells who has opened
        /// the port. If that process has ended, one of those that it had started still uses it.
        candidates: Vec<Process>,
    },
}

impl Service {
    /// Whether both are the same process or container.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Process(process), Self::Process(other)) => process.is_same(other),
            (Self::Container(container), Self::Container(other)) => container.id == other.id,
            (Self::Hidden { user, .. }, Self::Hidden { user: other, .. }) => user == other,
            _ => false,
        }
    }
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Service::Process(process) => {
                write!(f, "process '{}' (PID {})", process.name, process.pid)
            }
            Service::Container(container) => write!(f, "container '{}'", container.name),
            Service::Hidden {
                user: Some(user), ..
            } => write!(f, "a process of user '{user}'"),
            Service::Hidden { user: None, .. } => write!(f, "an unknown process"),
        }
    }
}

/// A reason not to kill something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Refusal {
    /// Only its own user and the administrator have access to the process.
    NoPermission,
    /// The system says that the port is in use, but not by which process.
    Unknown,
    /// It's launchd, systemd, or a part of Windows. It listens on the port for another
    /// program.
    System,
    /// Containers or virtual machines depend on it. [`Mode::Process`] allows to kill it
    /// anyway.
    ContainerRuntime,
    /// The container shares its network with others, so any of them could use the port.
    SharedNetwork,
    /// The process got the port from a program of another user. It could be the victim of a
    /// trick.
    ForeignPort,
    /// A container publishes the same port, so this could be a container runtime that killport
    /// doesn't know. But it can also be a program that had the port before the container.
    /// [`Mode::Process`] allows to kill it anyway.
    PossibleForwarder,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refusal::NoPermission => "you don't have permission to access it",
            Refusal::Unknown => "the system doesn't tell which process it is",
            Refusal::System => "it's a part of the system that listens for other programs",
            Refusal::ContainerRuntime => "containers or virtual machines depend on it",
            Refusal::SharedNetwork => {
                "it shares its network with other containers, so any of them could use the port"
            }
            Refusal::ForeignPort => "it got the port from a program of another user",
            Refusal::PossibleForwarder => "it could forward the port to a container",
        })
    }
}

/// Looks at ports, which can be necessary several times.
pub(crate) struct Search<'a, S> {
    pub system: &'a S,
    pub ports: Vec<PortRange>,
    pub mode: Mode,
    /// Whether there is a container runtime that can't be used. It can take a few seconds to
    /// find that out, so it only gets one chance.
    pub is_runtime_broken: bool,
    /// The names of the containers that use one of the ports, but not on this computer.
    pub ignored: Vec<String>,
}

impl<'a, S: System> Search<'a, S> {
    pub fn new(system: &'a S, ports: Vec<PortRange>, mode: Mode) -> Self {
        Self {
            system,
            ports,
            mode,
            is_runtime_broken: false,
            ignored: vec![],
        }
    }

    /// Finds out what uses the ports right now.
    pub fn look(&mut self) -> Result<Found> {
        // The sockets come first. If a container starts in between, only its forwarder is
        // missing then. The other way round, only the container would be.
        let sockets = match self.system.find_sockets(&|port| self.is_wanted(port)) {
            // They aren't essential for containers.
            Err(e) if self.mode == Mode::Container => {
                debug!("{e}");
                vec![]
            }
            sockets => sockets?,
        };
        let containers = self.find_containers(&sockets)?;
        Ok(self.sort_out(sockets, &containers))
    }

    /// Lists the containers. If that isn't possible, it's only an error if they are essential.
    fn find_containers(&mut self, sockets: &[Socket]) -> Result<Vec<PublishedContainer>> {
        if self.mode == Mode::Process || self.is_runtime_broken {
            return Ok(vec![]);
        }
        match self.list_containers(sockets) {
            Err(e) if self.mode == Mode::Auto => {
                self.is_runtime_broken = true;
                match e.kind() {
                    // That's normal for many users. What forwards the ports of containers
                    // belongs to someone else then, so it can't be killed by accident.
                    ErrorKind::PermissionDenied | ErrorKind::Unsupported => debug!("{e}"),
                    _ => warn!("Containers were not checked: {e}"),
                }
                Ok(vec![])
            }
            containers => containers,
        }
    }

    fn list_containers(&mut self, sockets: &[Socket]) -> Result<Vec<PublishedContainer>> {
        let mut containers = self.system.list_containers()?;
        if self.mode == Mode::Auto {
            // If killport runs in a container, for example in a CI job, these can belong to
            // anyone who uses the host.
            let elsewhere = containers.extract_if(.., |published| published.is_elsewhere);
            self.ignored = elsewhere
                .filter(|published| published.ports.iter().any(|p| self.is_wanted(p.port)))
                .map(|published| published.container.name)
                .collect();
        }
        if !containers.is_empty() && self.is_doubtful(&containers, sockets) {
            self.system.complete_ports(&mut containers)?;
        }
        Ok(containers)
    }

    /// Whether the list of containers could be missing a port. It takes longer to find that
    /// out, so killport only does it if there is a reason.
    fn is_doubtful(&self, containers: &[PublishedContainer], sockets: &[Socket]) -> bool {
        let is_listed = |socket: &Socket| {
            let mut ports = containers.iter().flat_map(|published| &published.ports);
            ports.any(|port| (port.port, port.protocol) == (socket.port, socket.protocol))
        };
        // These can forward their port to a container, but not to one that is listed there.
        let is_unclear = |socket: &Socket| match &socket.owner {
            Owner::Process(process) if process.role() != Role::ContainerRuntime => false,
            _ => !is_listed(socket),
        };
        self.mode == Mode::Container || sockets.iter().any(is_unclear)
    }

    fn is_wanted(&self, port: u16) -> bool {
        // Sockets that don't have a port yet say that it's 0.
        port != 0 && self.ports.iter().any(|ports| ports.contains(port))
    }

    /// Decides what is a listener of its own, and what may be killed.
    fn sort_out(&self, sockets: Vec<Socket>, containers: &[PublishedContainer]) -> Found {
        let mut listeners = vec![];
        for PublishedContainer {
            container, ports, ..
        } in containers
        {
            for port in ports.iter().filter(|port| self.is_wanted(port.port)) {
                // Only containers that share a network, like those in a Podman pod, can
                // publish the same port of the same address.
                let mut others = containers.iter().filter(|c| c.container.id != container.id);
                let is_shared = others.any(|other| other.ports.contains(port));
                let service = Service::Container(container.clone());
                let refusal = is_shared.then_some(Refusal::SharedNetwork);
                add(&mut listeners, port.port, port.protocol, service, refusal);
            }
        }

        let mut forwarders = vec![];
        for socket in &sockets {
            let is_forwarder = is_forwarder(socket, &sockets, containers);
            if is_forwarder {
                forwarders.push(socket.clone());
            }
            // Some container runtimes start a container although a program already has its port.
            // So the user has to know about everything that doesn't look like a runtime.
            let is_unlikely = match &socket.owner {
                Owner::Process(process) => process.role() != Role::ContainerRuntime,
                Owner::Hidden { is_foreign, .. } => *is_foreign,
            };
            if self.mode != Mode::Container && (!is_forwarder || is_unlikely) {
                let service = match &socket.owner {
                    Owner::Process(process) => Service::Process(process.clone()),
                    Owner::Hidden {
                        user, candidates, ..
                    } => Service::Hidden {
                        user: user.clone(),
                        candidates: candidates.clone(),
                    },
                };
                let refusal = self
                    .refusal_for(&socket.owner)
                    .or(is_forwarder.then_some(Refusal::PossibleForwarder));
                add(
                    &mut listeners,
                    socket.port,
                    socket.protocol,
                    service,
                    refusal,
                );
            }
        }

        listeners.sort_by_cached_key(|listener| {
            let (order, user) = match &listener.service {
                Service::Container(_) => (0, None),
                Service::Process(process) => (process.pid, None),
                Service::Hidden { user, .. } => (u32::MAX, user.clone()),
            };
            (listener.port, order, user)
        });
        Found {
            listeners,
            forwarders,
            sockets,
        }
    }

    /// Returns the reason not to kill something, if there is one.
    fn refusal_for(&self, owner: &Owner) -> Option<Refusal> {
        match owner {
            Owner::Hidden {
                needs_permission: true,
                ..
            } => Some(Refusal::NoPermission),
            Owner::Hidden { .. } => Some(Refusal::Unknown),
            Owner::Process(process) => match process.role() {
                Role::Program => None,
                Role::System => Some(Refusal::System),
                // Even if there is no container for this port, it doesn't have to be a
                // leftover. The container can belong to another container runtime, and
                // Docker opens the port a moment before it lists a new container.
                Role::ContainerRuntime => {
                    (self.mode != Mode::Process).then_some(Refusal::ContainerRuntime)
                }
                Role::Stranger => Some(Refusal::ForeignPort),
                Role::OutOfReach => Some(Refusal::NoPermission),
            },
        }
    }
}

/// Whether the socket could be what forwards a port to a container.
///
/// Another program can use the same port, but with another address, so this has to tell them
/// apart. The most likely one is a known container runtime. Without root, it can also be
/// hidden, and normally belongs to root or to the user. If there is neither, it's better to
/// suspect all of them than to kill the wrong one.
fn is_forwarder(socket: &Socket, sockets: &[Socket], containers: &[PublishedContainer]) -> bool {
    let doubt = |socket: &Socket| match &socket.owner {
        Owner::Process(process) => match process.role() {
            Role::ContainerRuntime => 0,
            Role::Program | Role::System | Role::Stranger | Role::OutOfReach => 2,
        },
        Owner::Hidden { is_foreign, .. } => 1 + u8::from(*is_foreign),
    };
    let endpoint = (socket.port, socket.protocol);
    let here = containers
        .iter()
        .filter(|published| !published.is_elsewhere);
    let mut published = here.flat_map(|published| &published.ports);
    published.any(|port| (port.port, port.protocol) == endpoint)
        && sockets
            .iter()
            .filter(|other| (other.port, other.protocol) == endpoint)
            .all(|other| doubt(socket) <= doubt(other))
}

/// Adds a listener, or just the protocol if the listener is already there.
fn add(
    listeners: &mut Vec<Listener>,
    port: u16,
    protocol: Protocol,
    service: Service,
    refusal: Option<Refusal>,
) {
    let is_same = |other: &Service| match service {
        // Two of them can belong to the same user.
        Service::Hidden { .. } => *other == service,
        _ => other.is_same(&service),
    };
    let known = listeners
        .iter_mut()
        .find(|listener| listener.port == port && is_same(&listener.service));
    match known {
        Some(listener) => {
            listener.protocols.push(protocol);
            listener.protocols.sort_unstable();
            listener.protocols.dedup();
            // One protocol is enough to kill it.
            listener.refusal = listener.refusal.and(refusal);
        }
        None => listeners.push(Listener {
            port,
            protocols: vec![protocol],
            service,
            refusal,
        }),
    }
}

/// What uses some ports.
#[derive(Debug)]
pub(crate) struct Found {
    pub listeners: Vec<Listener>,
    /// The sockets that forward their port to one of the containers, or could do that.
    pub forwarders: Vec<Socket>,
    /// All sockets that were seen.
    pub sockets: Vec<Socket>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::{Computer, State, tcp, udp};

    /// Describes what is found on all ports, with one line for each listener.
    fn find(computer: &Computer, mode: Mode) -> Vec<String> {
        let mut search = Search::new(computer, vec![PortRange::ALL], mode);
        let found = search.look().unwrap();
        found.listeners.iter().map(describe).collect()
    }

    fn describe(listener: &Listener) -> String {
        let protocols: Vec<String> = listener.protocols.iter().map(|p| p.to_string()).collect();
        let refusal = listener.refusal.map(|refusal| format!(" ({refusal:?})"));
        format!(
            "{}/{}: {}{}",
            listener.port,
            protocols.join("+"),
            listener.service,
            refusal.unwrap_or_default()
        )
    }

    #[test]
    fn processes_and_containers_are_found() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000), udp(3000), tcp(3001)]);
            now.start(41, "node", [tcp(3000)]);
            now.publish("db", [tcp(5432), udp(5432)]);
            now.start(7, "docker-proxy", [tcp(5432)]);
            now.start(8, "docker-proxy", [udp(5432)]);
        });
        let processes = [
            "3000/tcp: process 'node' (PID 41)",
            "3000/tcp+udp: process 'node' (PID 42)",
            "3001/tcp: process 'node' (PID 42)",
        ];
        let container = "5432/tcp+udp: container 'db'";
        assert_eq!(
            find(&computer, Mode::Auto),
            [&processes[..], &[container]].concat()
        );
        assert_eq!(find(&computer, Mode::Container), [container]);
        let forwarders = [
            "5432/tcp: process 'docker-proxy' (PID 7)",
            "5432/udp: process 'docker-proxy' (PID 8)",
        ];
        assert_eq!(
            find(&computer, Mode::Process),
            [&processes[..], &forwarders].concat()
        );
    }

    #[test]
    fn only_wanted_ports_matter() {
        let computer = Computer::new(|now| {
            now.start(
                42,
                "node",
                [tcp(0), tcp(2999), tcp(3000), tcp(3010), tcp(3011)],
            );
            now.publish("db", [tcp(3005), tcp(5432)]);
        });
        let ports = vec![(3000..=3010).into(), 0.into()];
        let found = Search::new(&computer, ports, Mode::Auto).look().unwrap();
        let ports: Vec<u16> = found.listeners.iter().map(|l| l.port).collect();
        assert_eq!(ports, [3000, 3005, 3010]);
    }

    #[test]
    fn programs_next_to_a_container_are_told_apart() {
        // The runtime is known, so the other one is just a program that uses another address.
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(8080)]);
            now.start(7, "docker-proxy", [tcp(8080)]);
            now.start(42, "node", [tcp(8080)]);
        });
        let node = "8080/tcp: process 'node' (PID 42)";
        let web = "8080/tcp: container 'web'";
        assert_eq!(find(&computer, Mode::Auto), [web, node]);

        // A hidden process probably belongs to the runtime.
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(8080)]);
            now.hide("root", tcp(8080));
            now.start(42, "node", [tcp(8080)]);
        });
        assert_eq!(find(&computer, Mode::Auto), [web, node]);

        // But most runtimes run as root or as the user, so this one could be a program that had
        // the port before the container was started.
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(8080)]);
            now.hide("mail", tcp(8080));
        });
        let mail = "8080/tcp: a process of user 'mail' (NoPermission)";
        assert_eq!(find(&computer, Mode::Auto), [web, mail]);

        // It's the same here, or it's a runtime that killport doesn't know yet.
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(8080)]);
            now.start(42, "node", [tcp(8080)]);
        });
        let possible_forwarder = format!("{node} (PossibleForwarder)");
        assert_eq!(find(&computer, Mode::Auto), [web, &possible_forwarder]);
        assert_eq!(find(&computer, Mode::Container), [web]);
        assert_eq!(find(&computer, Mode::Process), [node]);

        // The container only uses UDP.
        let computer = Computer::new(|now| {
            now.publish("web", [udp(8080)]);
            now.start(42, "node", [tcp(8080)]);
        });
        let web = "8080/udp: container 'web'";
        assert_eq!(find(&computer, Mode::Auto), [web, node]);
    }

    #[test]
    fn containers_are_protected() {
        let computer = Computer::new(|now| {
            now.start(1, "systemd", [tcp(22)]);
            now.start(5, "com.docker.backend", [tcp(80)]);
            now.start(6, "docker-proxy", [tcp(81)]);
        });
        let systemd = "22/tcp: process 'systemd' (PID 1) (System)";
        let backend = "80/tcp: process 'com.docker.backend' (PID 5)";
        let proxy = "81/tcp: process 'docker-proxy' (PID 6)";
        assert_eq!(
            find(&computer, Mode::Auto),
            [
                systemd,
                &format!("{backend} (ContainerRuntime)"),
                &format!("{proxy} (ContainerRuntime)"),
            ]
        );
        assert_eq!(find(&computer, Mode::Process), [systemd, backend, proxy]);
    }

    #[test]
    fn containers_of_the_host_are_left_alone() {
        // killport runs in a container, which has its own server on one of the ports.
        let computer = Computer::new(|now| {
            now.publish_elsewhere("shop", [tcp(80)]);
            now.publish_elsewhere("blog", [tcp(8080)]);
            now.publish("sidecar", [tcp(9090)]);
            now.start(42, "nginx", [tcp(80)]);
        });
        let nginx = "80/tcp: process 'nginx' (PID 42)";
        let sidecar = "9090/tcp: container 'sidecar'";
        assert_eq!(find(&computer, Mode::Auto), [nginx, sidecar]);
        assert_eq!(find(&computer, Mode::Process), [nginx]);
        assert_eq!(
            find(&computer, Mode::Container),
            [
                "80/tcp: container 'shop'",
                "8080/tcp: container 'blog'",
                sidecar
            ]
        );

        // The user gets to know about those that use one of the ports.
        let ignored = |ports: PortRange, mode| {
            let mut search = Search::new(&computer, vec![ports], mode);
            search.look().unwrap();
            search.ignored
        };
        assert_eq!(ignored(PortRange::ALL, Mode::Auto), ["shop", "blog"]);
        assert_eq!(ignored(80.into(), Mode::Auto), ["shop"]);
        assert_eq!(ignored(9090.into(), Mode::Auto), [""; 0]);
        assert_eq!(ignored(PortRange::ALL, Mode::Container), [""; 0]);
    }

    #[test]
    fn containers_can_share_a_network() {
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(8080)]);
            now.publish("db", [tcp(8080)]);
            now.publish("other", [tcp(9090)]);
            now.start(7, "rootlessport", [tcp(8080), tcp(9090)]);
        });
        let expected = [
            "8080/tcp: container 'web' (SharedNetwork)",
            "8080/tcp: container 'db' (SharedNetwork)",
            "9090/tcp: container 'other'",
        ];
        assert_eq!(find(&computer, Mode::Auto), expected);
        assert_eq!(find(&computer, Mode::Container), expected);

        // These just use the same port of different addresses.
        let computer = Computer::new(|now| {
            now.publish_on("127.0.0.1", "web", [tcp(8080)]);
            now.publish_on("192.168.1.2", "db", [tcp(8080)]);
        });
        let expected = ["8080/tcp: container 'web'", "8080/tcp: container 'db'"];
        assert_eq!(find(&computer, Mode::Auto), expected);
    }

    #[test]
    fn lists_can_be_incomplete() {
        let publish = |start: fn(&mut State)| {
            Computer::new(|now| {
                now.use_podman();
                now.publish("minio", [tcp(9000), tcp(9001), tcp(9002)]);
                start(now);
            })
        };
        let minio = |port: u16| format!("{port}/tcp: container 'minio'");
        let all = [minio(9000), minio(9001), minio(9002)];

        // It's visible or hidden what forwards the ports.
        for start in [
            |now: &mut State| now.start(7, "rootlessport", [tcp(9001), tcp(9002)]),
            |now: &mut State| now.hide("me", tcp(9001)),
        ] {
            assert_eq!(find(&publish(start), Mode::Auto), all);
        }
        // Without sockets, only the user knows that it's a container.
        assert_eq!(find(&publish(|_| {}), Mode::Container), all);

        // There is nothing to ask for if a program uses the port.
        let computer = publish(|now| {
            now.start(7, "rootlessport", [tcp(9000)]);
            now.start(42, "node", [tcp(3000)]);
        });
        let node = "3000/tcp: process 'node' (PID 42)".to_string();
        assert_eq!(find(&computer, Mode::Auto), [node, minio(9000)]);
        assert_eq!(computer.questions_to_docker(), 1);

        // Another container uses the same port with another protocol.
        let computer = Computer::new(|now| {
            now.use_podman();
            now.publish("dns", [udp(5000), udp(5001)]);
            now.publish("web", [tcp(5001)]);
            now.start(7, "rootlessport", [udp(5000), udp(5001), tcp(5001)]);
        });
        let expected = [
            "5000/udp: container 'dns'",
            "5001/udp: container 'dns'",
            "5001/tcp: container 'web'",
        ];
        assert_eq!(find(&computer, Mode::Auto), expected);
    }

    #[test]
    fn it_can_be_impossible_to_complete_a_list() {
        let computer = Computer::new(|now| {
            now.use_podman();
            now.publish("minio", [tcp(9000), tcp(9001)]);
            now.start(7, "rootlessport", [tcp(9000), tcp(9001)]);
            now.break_details(ErrorKind::TimedOut);
        });
        let forwarder =
            |port| format!("{port}/tcp: process 'rootlessport' (PID 7) (ContainerRuntime)");
        let mut search = Search::new(&computer, vec![PortRange::ALL], Mode::Auto);
        for _ in 0..3 {
            let listeners = search.look().unwrap().listeners;
            let found: Vec<String> = listeners.iter().map(describe).collect();
            assert_eq!(found, [forwarder(9000), forwarder(9001)]);
        }
        // It only gets one chance: first for the list, and then for the details.
        assert_eq!(computer.questions_to_docker(), 2);

        // Without the details, it's unknown whether a container uses a port.
        let mut search = Search::new(&computer, vec![PortRange::ALL], Mode::Container);
        let error = search.look().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn processes_of_other_users_are_mentioned() {
        let computer = Computer::new(|now| {
            now.hide("root", tcp(80));
            now.hide("root", udp(80));
        });
        let expected = "80/tcp+udp: a process of user 'root' (NoPermission)";
        assert_eq!(find(&computer, Mode::Auto), [expected]);
        assert_eq!(find(&computer, Mode::Process), [expected]);
        assert_eq!(find(&computer, Mode::Container), [""; 0]);

        // The system can list them in any order.
        for users in [["mail", "web"], ["web", "mail"]] {
            let computer = Computer::new(|now| {
                for user in users {
                    now.hide(user, tcp(80));
                }
            });
            let expected = ["mail", "web"]
                .map(|user| format!("80/tcp: a process of user '{user}' (NoPermission)"));
            assert_eq!(find(&computer, Mode::Auto), expected);
        }

        // It can be impossible to tell more about them.
        let computer = Computer::new(|now| now.lose(tcp(80), []));
        let expected = "80/tcp: an unknown process (Unknown)";
        assert_eq!(find(&computer, Mode::Auto), [expected]);
        assert_eq!(find(&computer, Mode::Process), [expected]);

        // These have to be different ones.
        let computer = Computer::new(|now| {
            now.start(52, "python", []);
            now.start(60, "node", []);
            now.lose(tcp(80), [52]);
            now.lose(udp(80), [60]);
        });
        let expected = ["tcp", "udp"].map(|p| format!("80/{p}: an unknown process (Unknown)"));
        assert_eq!(find(&computer, Mode::Auto), expected);

        // Anyone can pass on a socket.
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            now.start(8, "dbus-daemon", [tcp(3000)]);
            now.make_stranger(8);
        });
        let expected = [
            "3000/tcp: process 'dbus-daemon' (PID 8) (ForeignPort)",
            "3000/tcp: process 'node' (PID 42)",
        ];
        assert_eq!(find(&computer, Mode::Auto), expected);
        assert_eq!(find(&computer, Mode::Process), expected);

        // Windows shows them, but that doesn't mean that the user can end them.
        let computer = Computer::new(|now| {
            now.start(42, "sshd.exe", [tcp(22)]);
            now.put_out_of_reach(42);
        });
        let expected = "22/tcp: process 'sshd.exe' (PID 42) (NoPermission)";
        assert_eq!(find(&computer, Mode::Auto), [expected]);
        assert_eq!(find(&computer, Mode::Process), [expected]);
    }

    #[test]
    fn one_protocol_can_be_enough() {
        let web = "443/tcp: container 'web'";
        let caddy = "443/tcp+udp: process 'caddy' (PID 42)";
        // The system can list them in any order.
        for [first, second] in [[tcp(443), udp(443)], [udp(443), tcp(443)]] {
            // The container only publishes one of them, so it's clear who uses the other one.
            let computer = Computer::new(|now| {
                now.publish("web", [tcp(443)]);
                now.start(42, "caddy", [first, second]);
            });
            assert_eq!(find(&computer, Mode::Auto), [web, caddy]);

            // Another user has only passed on one of them.
            let computer = Computer::new(|now| {
                now.start(42, "caddy", [first]);
                now.make_stranger(42);
                now.listen(42, second);
            });
            assert_eq!(find(&computer, Mode::Auto), [caddy]);
        }
    }

    #[test]
    fn docker_is_not_needed_for_processes() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            now.break_docker(ErrorKind::TimedOut);
        });
        let node = ["3000/tcp: process 'node' (PID 42)"];
        let mut search = Search::new(&computer, vec![PortRange::ALL], Mode::Auto);
        for _ in 0..3 {
            let found = search.look().unwrap();
            assert_eq!(
                found.listeners.iter().map(describe).collect::<Vec<_>>(),
                node
            );
        }
        assert_eq!(computer.questions_to_docker(), 1);
        assert_eq!(find(&computer, Mode::Process), node);
        assert_eq!(computer.questions_to_docker(), 1);

        let mut search = Search::new(&computer, vec![PortRange::ALL], Mode::Container);
        let error = search.look().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn sockets_are_not_needed_for_containers() {
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(8080)]);
            now.break_sockets(ErrorKind::NotFound);
        });
        assert_eq!(
            find(&computer, Mode::Container),
            ["8080/tcp: container 'web'"]
        );
        for mode in [Mode::Auto, Mode::Process] {
            let mut search = Search::new(&computer, vec![PortRange::ALL], mode);
            assert_eq!(search.look().unwrap_err().kind(), ErrorKind::NotFound);
        }
    }
}
