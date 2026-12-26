//! What killport needs from the computer that it runs on.

#[cfg_attr(not(feature = "containers"), path = "system/no_docker.rs")]
mod docker;
#[cfg(test)]
pub(crate) mod fake;
#[cfg_attr(target_os = "linux", path = "system/linux.rs")]
#[cfg_attr(target_os = "macos", path = "system/macos.rs")]
#[cfg_attr(windows, path = "system/windows.rs")]
mod platform;
#[cfg(unix)]
mod unix;

use crate::Signal;
use std::fmt;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) use platform::command_line;

/// How data is sent to a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Protocol {
    /// Nearly all servers use it.
    Tcp,
    /// It's used for DNS and video calls, for example.
    Udp,
    /// killport only finds it for containers.
    Sctp,
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Protocol::Tcp => "tcp",
            Protocol::Udp => "udp",
            Protocol::Sctp => "sctp",
        })
    }
}

/// A native process.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Process {
    /// The process ID.
    pub pid: u32,
    /// The file name of the program, such as `node`.
    pub name: String,
    /// When it was started. The unit depends on the system. It's 0 if the system doesn't
    /// tell, which only happens on Windows.
    started: u64,
    role: Role,
}

impl Process {
    /// Whether both are the same process. Process IDs aren't enough to know that, because
    /// they are used again. Neither are names, because a process can run another program.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.pid == other.pid && self.started == other.started
    }

    pub(crate) fn role(&self) -> Role {
        self.role
    }
}

/// What is special about a process, which can be a reason to leave it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum Role {
    /// Nothing special.
    #[default]
    Program,
    /// It's launchd, systemd, or a part of Windows. It can listen on a port for a service
    /// that only starts when it's needed. A signal can make it restart the computer, or end
    /// everything that a user runs.
    System,
    /// Containers or virtual machines depend on it, because it runs them or forwards their
    /// ports.
    ContainerRuntime,
    /// It got the socket from a process of another user. Any user can do that to a program that
    /// accepts files from others. On Windows, the one who opened the socket has to have access to
    /// the program anyway.
    #[cfg_attr(windows, allow(dead_code))]
    Stranger,
    /// The user isn't allowed to end it. Only Windows tells that in advance. Other systems
    /// don't show who has the socket then.
    #[cfg_attr(not(windows), allow(dead_code))]
    OutOfReach,
}

/// A container.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Container {
    /// The ID that it got from Docker, or whatever runs it.
    pub id: String,
    /// The name.
    pub name: String,
}

/// Who has a socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Owner {
    Process(Process),
    /// The system says that the socket exists, but not which process has it.
    Hidden {
        user: Option<String>,
        /// Whether that would be different with more permissions.
        needs_permission: bool,
        /// The processes that it can be, if there is a hint.
        candidates: Vec<Process>,
        /// Whether it belongs to neither root nor the user. It's unlikely that it runs the
        /// containers of the user then.
        is_foreign: bool,
    },
}

/// A socket that listens on a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Socket {
    pub port: u16,
    pub protocol: Protocol,
    pub owner: Owner,
}

/// A container, and the ports that lead to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PublishedContainer {
    pub container: Container,
    pub ports: Vec<PublishedPort>,
    /// Whether these are the ports of another computer, as far as killport is concerned. That's
    /// the case if killport runs in a container, and uses the Docker of the host.
    pub is_elsewhere: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PublishedPort {
    pub address: String,
    pub port: u16,
    pub protocol: Protocol,
}

/// A computer that killport can use. The tests have their own.
pub(crate) trait System {
    /// Finds the sockets that listen on the wanted ports.
    ///
    /// Client sockets are left out. Their port is just a number that the system picked for
    /// an outgoing connection, so it would lead to an unrelated program. The sockets of this
    /// process are left out, too.
    fn find_sockets(&self, is_wanted: &dyn Fn(u16) -> bool) -> io::Result<Vec<Socket>>;

    /// Lists the containers that are running. There are none without a container runtime.
    /// It's an error if there is one that can't be used.
    fn list_containers(&self) -> io::Result<Vec<PublishedContainer>>;

    /// Adds the ports that are missing in the list of containers. Only Podman leaves some out.
    fn complete_ports(&self, containers: &mut [PublishedContainer]) -> io::Result<()>;

    /// Finds out whether `signal` could be sent to a process. It's an error if it's already
    /// clear that this would fail.
    fn check_signal(&self, process: &Process, signal: Signal) -> io::Result<()>;

    /// Sends `signal` to a process. It's fine if the process is already gone.
    fn signal_process(&self, process: &Process, signal: Signal) -> io::Result<()>;

    /// Sends `signal` to a container, or else the one that the container is set up to stop
    /// with. It's fine if the container is already gone.
    fn signal_container(&self, container: &Container, signal: Option<Signal>) -> io::Result<()>;

    /// Whether the process is still running.
    fn is_process_running(&self, process: &Process) -> bool;

    /// Whether the container is still running.
    fn is_container_running(&self, container: &Container) -> io::Result<bool>;

    fn now(&self) -> Instant;

    fn sleep(&self, duration: Duration);
}

/// The computer that killport really runs on.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RealSystem;

impl System for RealSystem {
    fn find_sockets(&self, is_wanted: &dyn Fn(u16) -> bool) -> io::Result<Vec<Socket>> {
        let mut sockets = platform::find_sockets(is_wanted)?;
        // A server that starts killport can pass its sockets on to it by accident.
        sockets.retain(|socket| match &socket.owner {
            Owner::Process(process) => process.pid != std::process::id(),
            Owner::Hidden { .. } => true,
        });
        Ok(sockets)
    }

    fn list_containers(&self) -> io::Result<Vec<PublishedContainer>> {
        docker::list()
    }

    fn complete_ports(&self, containers: &mut [PublishedContainer]) -> io::Result<()> {
        docker::complete_ports(containers)
    }

    fn check_signal(&self, process: &Process, signal: Signal) -> io::Result<()> {
        platform::check_signal(process, signal)
    }

    fn signal_process(&self, process: &Process, signal: Signal) -> io::Result<()> {
        platform::signal(process, signal)
    }

    fn signal_container(&self, container: &Container, signal: Option<Signal>) -> io::Result<()> {
        docker::signal(container, signal)
    }

    fn is_process_running(&self, process: &Process) -> bool {
        platform::is_running(process)
    }

    fn is_container_running(&self, container: &Container) -> io::Result<bool> {
        docker::is_running(container)
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

/// The error for a signal that this system doesn't have. Containers can still get it.
fn not_supported(signal: Signal) -> io::Error {
    let message = format!("this system can't send {signal} to a process");
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// Finds out what a program does for others, going by its file name.
///
/// All systems use the same list, because the names of other systems do no harm.
fn role_of_program(name: &str) -> Role {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    // Nix wraps some programs in a script, and calls the real one ".limactl-wrapped".
    let unwrapped = name
        .strip_prefix('.')
        .and_then(|name| name.strip_suffix("-wrapped"));
    match unwrapped.unwrap_or(name) {
        // Windows restarts if there is no lsass. An svchost can run a lot of its services.
        "launchd" | "lsass" | "svchost" | "systemd" => Role::System,
        // Docker
        "containerd" | "docker-proxy" | "dockerd" | "rootlesskit" | "vpnkit" | "vpnkit-bridge" => {
            Role::ContainerRuntime
        }
        // Podman and CRI-O
        "aardvark-dns" | "conmon" | "conmonrs" | "crio" | "gvproxy" | "pasta" | "pasta.avx2"
        | "passt" | "passt.avx2" | "rootlessport" | "slirp4netns" => Role::ContainerRuntime,
        // Lima, which Colima uses, and Rancher Desktop
        "host-switch" | "limactl" => Role::ContainerRuntime,
        // OpenShift Local. The whole network of its virtual machine is in this process.
        "crc" => Role::ContainerRuntime,
        // The Windows Subsystem for Linux. Some versions of it run in a dllhost.
        "dllhost" | "wslhost" | "wslrelay" => Role::ContainerRuntime,
        // Parallels, VirtualBox and VMware. QEMU isn't here, because developers often want to
        // kill it. The emulator of Android is one, for example.
        "prl_naptd" | "vboxheadless" | "vboxnetnat" | "virtualboxvm" | "vmnat" | "vmnet-natd"
        | "vmware-vmx" => Role::ContainerRuntime,
        // Docker Desktop and OrbStack consist of several programs.
        name if name.starts_with("com.docker.") || name.starts_with("orbstack") => {
            Role::ContainerRuntime
        }
        _ => Role::Program,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};

    /// Opens a UDP socket on a port that nothing else uses with this protocol. Windows only
    /// tells the difference between servers and clients if the server has asked for the port.
    fn open_udp(address: &str) -> UdpSocket {
        loop {
            let free = UdpSocket::bind(address).unwrap().local_addr().unwrap();
            // Something else can have taken it in the meantime.
            if let Ok(socket) = UdpSocket::bind(free) {
                return socket;
            }
        }
    }

    /// Returns how often this process is found on a port. Other programs can use the same port
    /// with other addresses.
    fn count_sockets(address: SocketAddr, protocol: Protocol) -> usize {
        let sockets = platform::find_sockets(&|port| port == address.port()).unwrap();
        let is_mine = |socket: &&Socket| match &socket.owner {
            Owner::Process(process) => process.pid == std::process::id(),
            Owner::Hidden { .. } => false,
        };
        let mine = sockets.iter().filter(is_mine);
        mine.filter(|socket| socket.protocol == protocol).count()
    }

    #[test]
    fn servers_are_found_but_not_clients() {
        for address in ["127.0.0.1:0", "[::1]:0", "0.0.0.0:0", "[::]:0"] {
            let server = match TcpListener::bind(address) {
                // IPv6 is often turned off in containers.
                Err(e) if address.starts_with('[') => {
                    eprintln!("skipping {address}: {e}");
                    continue;
                }
                server => server.unwrap(),
            };
            let server_address = server.local_addr().unwrap();
            assert_eq!(count_sockets(server_address, Protocol::Tcp), 1);

            let udp_server = open_udp(address);
            let udp_server_address = udp_server.local_addr().unwrap();
            assert_eq!(count_sockets(udp_server_address, Protocol::Udp), 1);

            if server_address.ip().is_unspecified() {
                continue;
            }
            let client = TcpStream::connect(server_address).unwrap();
            let client_address = client.local_addr().unwrap();
            assert_eq!(count_sockets(client_address, Protocol::Tcp), 0);
            // The connection doesn't count for the server, either.
            assert_eq!(count_sockets(server_address, Protocol::Tcp), 1);

            let client = UdpSocket::bind(address).unwrap();
            client.connect(udp_server_address).unwrap();
            let client_address = client.local_addr().unwrap();
            assert_eq!(count_sockets(client_address, Protocol::Udp), 0);
        }
    }

    #[test]
    fn a_process_counts_once() {
        let ipv4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = ipv4.local_addr().unwrap();
        // This can only fail if another program has just taken the port.
        let _ipv6 = TcpListener::bind(("::1", address.port()));
        assert_eq!(count_sockets(address, Protocol::Tcp), 1);
    }

    #[test]
    fn this_process_is_described() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let sockets = platform::find_sockets(&|other| other == port).unwrap();
        let process = sockets.iter().find_map(|socket| match &socket.owner {
            Owner::Process(process) if process.pid == std::process::id() => Some(process),
            _ => None,
        });
        let process = process.unwrap();
        let program = std::env::current_exe().unwrap();
        let program = program.file_name().unwrap().to_string_lossy();
        assert_eq!(process.name, program);
        assert_eq!(process.role, Role::Program);
        assert!(platform::is_running(process));

        let command = command_line(process.pid).unwrap();
        assert!(command.contains(&*program), "{command}");
    }

    #[test]
    fn the_role_depends_on_the_name() {
        for name in [
            "containerd",
            "docker-proxy",
            "dockerd",
            "rootlesskit",
            "vpnkit",
            "vpnkit-bridge.exe",
            "com.docker.backend",
            "com.docker.backend.exe",
            "OrbStack Helper",
            "aardvark-dns",
            "conmon",
            "conmonrs",
            "crio",
            "gvproxy",
            "gvproxy.exe",
            "pasta",
            "pasta.avx2",
            "passt",
            "passt.avx2",
            "rootlessport",
            "slirp4netns",
            "host-switch.exe",
            "limactl",
            ".limactl-wrapped",
            "crc",
            "crc.exe",
            "DllHost.exe",
            "wslhost.exe",
            "wslrelay.exe",
            "prl_naptd",
            "VBoxHeadless.exe",
            "VBoxNetNAT",
            "VirtualBoxVM",
            "vmnat.exe",
            "vmnet-natd",
            "vmware-vmx",
        ] {
            assert_eq!(role_of_program(name), Role::ContainerRuntime, "{name}");
        }
        for name in ["launchd", "systemd", "lsass.exe", "svchost.exe"] {
            assert_eq!(role_of_program(name), Role::System, "{name}");
        }
        for name in [
            "docker-registry",
            "dockerd-exporter",
            "pasta-shop",
            "systemd-resolved",
            "ssh",
            "node",
            ".node-wrapped",
            "limactl-wrapped",
            "-wrapped",
            "",
        ] {
            assert_eq!(role_of_program(name), Role::Program, "{name}");
        }
    }
}
