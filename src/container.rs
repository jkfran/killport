use crate::killable::PERMISSION_HINT;
use crate::signal::KillportSignal;
use bollard::errors::Error as DockerError;
use bollard::models::{ContainerSummary, PortSummary, PortSummaryTypeEnum};
use bollard::query_parameters::{
    InspectContainerOptions, KillContainerOptions, ListContainersOptions,
};
use bollard::Docker;
use log::debug;
use std::future::Future;
use std::io::{Error, ErrorKind};
use std::iter::successors;
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::time::timeout;

/// How long Docker gets to answer. It normally takes milliseconds.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long Docker gets to kill a container. It answers a SIGKILL only when the
/// container has stopped.
const KILL_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Container {
    pub name: String,
}

/// What the container runtime knows about a port.
#[derive(Default)]
#[non_exhaustive]
pub struct FoundContainers {
    /// The containers that publish the port.
    pub containers: Vec<Container>,
    /// The names of containers that publish the port together, because they share a
    /// network, like those in a Podman pod. It isn't known which of them uses it.
    pub sharing: Vec<String>,
    /// Whether another program can use the port for TCP, because all of these
    /// containers publish it for something else.
    pub leaves_tcp: bool,
}

impl FoundContainers {
    /// Picks the containers that publish `port` from a list.
    fn new(list: &[ContainerSummary], port: u16) -> Self {
        let published: Vec<(&str, Vec<&PortSummary>)> = list
            .iter()
            .filter_map(|container| {
                let ports = container.ports.iter().flatten();
                let ports: Vec<_> = ports.filter(|p| p.public_port == Some(port)).collect();
                if ports.is_empty() {
                    return None;
                }
                // Links from other containers are listed as names too: "/web/db".
                let names = container.names.iter().flatten();
                let mut names = names.map(|name| name.trim_start_matches('/'));
                Some((names.find(|name| !name.contains('/'))?, ports))
            })
            .collect();

        let mut found = Self {
            leaves_tcp: published.iter().flat_map(|(_, ports)| ports).all(|p| {
                let udp_or_sctp = [PortSummaryTypeEnum::UDP, PortSummaryTypeEnum::SCTP];
                p.typ.is_some_and(|typ| udp_or_sctp.contains(&typ))
            }),
            ..Self::default()
        };
        for (i, (name, ports)) in published.iter().enumerate() {
            // Only containers that share a network can publish the same port of the
            // same address.
            let is_sharing = published.iter().enumerate().any(|(j, (_, other_ports))| {
                i != j && ports.iter().any(|port| other_ports.contains(port))
            });
            let name = name.to_string();
            if is_sharing {
                found.sharing.push(name);
            } else {
                found.containers.push(Container { name });
            }
        }
        found
    }
}

impl Container {
    /// Kill the container by name.
    ///
    /// # Arguments
    ///
    /// * `rt` - A reference to a Tokio runtime.
    /// * `name` - A container name.
    /// * `signal` - A enum value representing the signal type.
    pub fn kill(rt: &Runtime, name: &str, signal: KillportSignal) -> Result<(), Error> {
        let options = KillContainerOptions {
            signal: signal.to_string(),
        };
        ask(rt, KILL_TIMEOUT, |docker| async move {
            docker.kill_container(name, Some(options)).await
        })
    }

    /// Finds the containers associated with the specified `port`, except for those
    /// that share a network. See [`Container::find_on_port`] for all of them.
    pub fn find_target_containers(rt: &Runtime, port: u16) -> Result<Vec<Self>, Error> {
        Ok(Self::find_on_port(rt, port)?.containers)
    }

    /// Finds the containers associated with the specified `port`, and how they use it.
    pub fn find_on_port(rt: &Runtime, port: u16) -> Result<FoundContainers, Error> {
        // This gets all containers that are running. Docker could look for the port
        // by itself, but Podman can't.
        let containers = match ask(rt, RESPONSE_TIMEOUT, |docker| async move {
            docker.list_containers(None::<ListContainersOptions>).await
        }) {
            Ok(containers) => containers,
            Err(e) if is_not_running(&e) => {
                debug!("Container runtime not available: {}", e);
                return Ok(FoundContainers::default());
            }
            Err(e) => return Err(e),
        };

        Ok(FoundContainers::new(&containers, port))
    }

    /// Whether the container is still running.
    pub fn is_running(rt: &Runtime, name: &str) -> Result<bool, Error> {
        match ask(rt, RESPONSE_TIMEOUT, |docker| async move {
            docker
                .inspect_container(name, None::<InspectContainerOptions>)
                .await
        }) {
            Ok(container) => Ok(container.state.and_then(|state| state.running) == Some(true)),
            // Containers can be set up to be removed when they stop.
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Whether there is a container runtime. It's an error if there is one, but it
    /// can't be used.
    pub fn is_available(rt: &Runtime) -> Result<bool, Error> {
        match ask(rt, RESPONSE_TIMEOUT, |docker| async move {
            docker.version().await
        }) {
            Ok(version) => {
                debug!("Connected to container runtime: {:?}", version);
                Ok(true)
            }
            Err(e) if is_not_running(&e) => {
                debug!("Container runtime not available: {}", e);
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}

/// Sends a request to Docker, but doesn't wait for the answer forever.
fn ask<T, F>(rt: &Runtime, limit: Duration, request: impl FnOnce(Docker) -> F) -> Result<T, Error>
where
    F: Future<Output = Result<T, DockerError>>,
{
    rt.block_on(async {
        let answer = timeout(limit, async { request(connect().await?).await });
        match answer.await {
            Ok(result) => result.map_err(to_io_error),
            Err(_) => Err(Error::new(
                ErrorKind::TimedOut,
                format!("Docker didn't respond within {} seconds", limit.as_secs()),
            )),
        }
    })
}

/// Connects to the Docker that the `docker` command uses: the one `DOCKER_HOST`
/// points to, or else the one of the current context (Docker Desktop, colima, etc).
///
/// Either can also be on another computer. Those are ignored, because their
/// containers have nothing to do with the ports of this one.
async fn connect() -> Result<Docker, DockerError> {
    let docker = Docker::connect_with_local_defaults();
    if std::env::var_os("DOCKER_HOST").is_some_and(|host| !host.is_empty()) {
        return docker;
    }

    // The current context can be a leftover, while another Docker is running.
    if let Ok(docker) = docker {
        let ping = docker.ping().await.map_err(to_io_error);
        if !ping.is_err_and(|e| is_not_running(&e)) {
            return Ok(docker);
        }
    }
    Docker::connect_with_socket_defaults()
}

/// Converts an error, and finds out why if Docker couldn't be reached.
fn to_io_error(error: DockerError) -> Error {
    let kind = match &error {
        DockerError::SocketNotFoundError(_)
        | DockerError::DockerResponseServerError {
            status_code: 404, ..
        } => ErrorKind::NotFound,
        DockerError::IOError { err } => err.kind(),
        _ => successors(std::error::Error::source(&error), |e| e.source())
            .find_map(|e| e.downcast_ref::<Error>())
            .map_or(ErrorKind::Other, Error::kind),
    };
    if kind == ErrorKind::PermissionDenied {
        return Error::new(
            kind,
            format!("You don't have permission to use Docker. {PERMISSION_HINT}"),
        );
    }
    Error::new(kind, error.to_string())
}

/// Whether the error means that there is no container runtime.
fn is_not_running(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    )
}

/// Whether containers or virtual machines depend on this process, because it runs them
/// or forwards their ports.
pub(crate) fn is_container_runtime(process_name: &str) -> bool {
    // Lima can forward all ports of a virtual machine with a single SSH connection.
    let is_ssh_of_lima = process_name.starts_with("ssh: ") && process_name.contains("/ssh.sock");
    let programs = [
        "com.docker.", // Docker Desktop
        "conmon",      // Podman as root
        "dockerd",
        "gvproxy",      // Podman on macOS and Windows
        "host-switch",  // Rancher Desktop on Windows
        "limactl",      // Lima, which Colima and Rancher Desktop use
        "orbstack",     // OrbStack Helper
        "pasta",        // Podman without root
        "rootlesskit",  // Docker without root
        "rootlessport", // Podman without root
        "slirp4netns",  // Podman without root
        "vpnkit",       // older versions of Docker Desktop
        "wslrelay",     // WSL
    ];
    is_ssh_of_lima || is_program(process_name, &programs)
}

/// Whether this process forwards a port of a single Docker container.
pub(crate) fn is_docker_proxy(process_name: &str) -> bool {
    is_program(process_name, &["docker-proxy"])
}

/// Whether the file name of the program starts with one of the names.
fn is_program(process_name: &str, names: &[&str]) -> bool {
    // On Linux, the name of a process is its whole command line.
    let path = process_name.split_whitespace().next().unwrap_or_default();
    let file_name = path.rsplit('/').next().unwrap_or_default().to_lowercase();
    names.iter().any(|name| file_name.starts_with(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_container_processes() {
        for name in [
            "/usr/bin/dockerd -H fd://",
            "/opt/docker-desktop/bin/com.docker.backend",
            "com.docker.backend",
            "com.docker.backend.exe",
            "OrbStack Helper",
            "rootlessport",
            "/usr/bin/pasta --config-net -t 8080-8080:80-80",
            "/usr/bin/conmon --api-version 1 -c 8b1a",
            "wslrelay.exe",
            // The last word is only there on Linux.
            "ssh: /home/me/.colima/_lima/colima/ssh.sock [mux]",
            "ssh: /Users/me/.lima/default/ssh.sock",
        ] {
            assert!(is_container_runtime(name), "{name}");
            assert!(!is_docker_proxy(name), "{name}");
        }
        let proxy = "/usr/bin/docker-proxy -proto tcp -host-ip 0.0.0.0 -host-port 8080";
        assert!(is_docker_proxy(proxy));
        assert!(!is_container_runtime(proxy));
        for name in [
            "node /home/me/dockerd/server.js",
            "/opt/dockerd/bin/node server.js",
            "docker-registry serve /etc/docker/registry/config.yml",
            "ssh",
            "ssh -L 8080:localhost:80 com.docker.example.com",
            "ssh: /home/me/.ssh/me@example.com:22 [mux]",
            "",
        ] {
            assert!(!is_container_runtime(name), "{name}");
            assert!(!is_docker_proxy(name), "{name}");
        }
    }

    #[test]
    fn test_found_containers() {
        // Writes down what is found on port 80 when these containers are running.
        // Each one has a name and its ports, as in "web 0.0.0.0:80/tcp :::80/tcp".
        let find = |containers: &[&str]| {
            let containers: Vec<ContainerSummary> = containers
                .iter()
                .map(|text| {
                    let mut words = text.split(' ');
                    let names = words.next().unwrap().split(',');
                    let ports = words.map(|published| {
                        let (address, typ) = published.rsplit_once('/').unwrap();
                        let (ip, port) = address.rsplit_once(':').unwrap();
                        PortSummary {
                            ip: Some(ip.to_string()),
                            private_port: 8080,
                            public_port: Some(port.parse().unwrap()),
                            typ: Some(typ.parse().unwrap()),
                        }
                    });
                    ContainerSummary {
                        ports: Some(ports.collect()),
                        names: Some(names.map(|name| format!("/{name}")).collect()),
                        ..Default::default()
                    }
                })
                .collect();
            let found = FoundContainers::new(&containers, 80);
            let names: Vec<String> = found.containers.into_iter().map(|c| c.name).collect();
            let protocols = if found.leaves_tcp { "no TCP" } else { "TCP" };
            (names.join(","), found.sharing.join(","), protocols)
        };

        let web = "web 0.0.0.0:80/tcp :::80/tcp";
        assert_eq!(find(&[web]), ("web".into(), "".into(), "TCP"));
        let others = "other 0.0.0.0:81/tcp";
        assert_eq!(find(&[others, web]), ("web".into(), "".into(), "TCP"));
        let (found, sharing, _) = find(&[others]);
        assert_eq!((found.as_str(), sharing.as_str()), ("", ""));
        let linked = "shop/web,web 0.0.0.0:80/tcp";
        assert_eq!(find(&[linked]), ("web".into(), "".into(), "TCP"));

        // It isn't in use for TCP if everything on it is UDP.
        let dns = "dns 0.0.0.0:80/udp :::80/udp 0.0.0.0:53/tcp";
        assert_eq!(find(&[dns]), ("dns".into(), "".into(), "no TCP"));
        assert_eq!(find(&[dns, web]), ("dns,web".into(), "".into(), "TCP"));
        let both = "dns 0.0.0.0:80/udp 0.0.0.0:80/tcp";
        assert_eq!(find(&[both]), ("dns".into(), "".into(), "TCP"));

        // The same port of different addresses isn't shared.
        let first = "first 127.0.0.1:80/tcp";
        let second = "second 192.168.1.2:80/tcp";
        let expected = ("first,second".into(), "".into(), "TCP");
        assert_eq!(find(&[first, second]), expected);

        // All containers of a pod publish the ports of the pod.
        let pod = [
            "4c0e-infra 0.0.0.0:80/tcp 0.0.0.0:81/tcp",
            "app 0.0.0.0:80/tcp 0.0.0.0:81/tcp",
            "db 0.0.0.0:80/tcp 0.0.0.0:81/tcp",
        ];
        assert_eq!(find(&pod), ("".into(), "4c0e-infra,app,db".into(), "TCP"));
        let expected = ("second".into(), "4c0e-infra,app,db".into(), "TCP");
        assert_eq!(find(&[&pod[..], &[second]].concat()), expected);
    }

    #[test]
    fn test_to_io_error() {
        // Nothing is running there.
        let error = to_io_error(DockerError::SocketNotFoundError("/x.sock".to_string()));
        assert!(is_not_running(&error));
        let refused = DockerError::IOError {
            err: ErrorKind::ConnectionRefused.into(),
        };
        assert!(is_not_running(&to_io_error(refused)));

        // It's running, but doesn't work.
        let error = to_io_error(DockerError::DockerResponseServerError {
            status_code: 500,
            message: "Docker Desktop is paused".to_string(),
        });
        assert!(!is_not_running(&error));
        assert!(error.to_string().contains("Docker Desktop is paused"));

        let denied = DockerError::IOError {
            err: ErrorKind::PermissionDenied.into(),
        };
        let error = to_io_error(denied);
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert!(error
            .to_string()
            .starts_with("You don't have permission to use Docker"));
    }
}
