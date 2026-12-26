//! Talks to Docker, and to everything else that has the same API.

use super::{Container, Protocol, PublishedContainer, PublishedPort};
use crate::Signal;
use bollard::Docker;
use bollard::errors::Error as DockerError;
use bollard::models::{ContainerInspectResponse, ContainerSummary, PortMap, PortSummary};
use bollard::query_parameters::{
    InspectContainerOptions, KillContainerOptions, ListContainersOptions,
};
use log::{debug, info};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::{Error, ErrorKind, Result};
use std::iter::successors;
use std::net::{IpAddr, UdpSocket};
use std::path::Path;
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::time::timeout;

/// How long Docker gets to answer. It normally takes milliseconds, but it can take seconds if a
/// slow computer is busy, or while Docker Desktop wakes up.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long Docker gets to kill a container. It answers a SIGKILL only when the container
/// has stopped.
const KILL_TIMEOUT: Duration = Duration::from_secs(30);

/// Lists the containers that are running. There are none if Docker isn't running.
pub(super) fn list() -> Result<Vec<PublishedContainer>> {
    // Docker could look for a port by itself, but Podman can't.
    let list = ask(RESPONSE_TIMEOUT, async |docker| {
        let options = None::<ListContainersOptions>;
        read_parts(docker.list_containers(options).await, parts_of_list)
    });
    match list {
        Ok(list) => {
            // Only Linux has this.
            let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
            let is_in_container = is_in_container(&mounts);
            let describe = |summary| published_container(summary, is_in_container);
            Ok(list.into_iter().filter_map(describe).collect())
        }
        Err(e) if is_not_running(&e) => {
            debug!("There is no container runtime: {e}");
            Ok(vec![])
        }
        Err(e) => Err(e),
    }
}

/// Adds the ports that the list of containers can be missing. Before version 5.5, Podman only
/// lists the first one of several neighbouring ports.
pub(super) fn complete_ports(containers: &mut [PublishedContainer]) -> Result<()> {
    let details = ask(RESPONSE_TIMEOUT, async |docker| {
        // Docker lists all ports. It's better not to ask it for the details, because it
        // doesn't answer if a container hangs.
        let version = docker.version().await.unwrap_or_default();
        let mut components = version.components.into_iter().flatten();
        if !components.any(|component| component.name.starts_with("Podman")) {
            return Ok(vec![]);
        }

        let mut details = vec![];
        for PublishedContainer { container, .. } in &*containers {
            details.push(match inspect(&docker, container).await {
                // It can be gone by now. The others matter anyway.
                Err(e @ DockerError::DockerResponseServerError { .. }) => {
                    let name = &container.name;
                    debug!("Some ports of container '{name}' can be missing: {e}");
                    None
                }
                details => Some(details?),
            });
        }
        Ok(details)
    })?;
    for (published, details) in containers.iter_mut().zip(details) {
        let settings = details.and_then(|details| details.network_settings);
        let mut ports = all_ports(settings.and_then(|s| s.ports).unwrap_or_default());
        ports.retain(|port| !published.ports.contains(port));
        published.ports.append(&mut ports);
    }
    Ok(())
}

/// Sends `signal` to a container, or else the one that the container is set up to stop with.
/// It's fine if the container is already gone.
pub(super) fn signal(container: &Container, signal: Option<Signal>) -> Result<()> {
    let result = ask(KILL_TIMEOUT, async |docker| {
        let signal = match signal {
            Some(signal) => signal.to_string(),
            None => {
                let details = inspect(&docker, container).await?;
                let signal = details.config.and_then(|config| config.stop_signal);
                signal
                    .filter(|signal| !signal.is_empty())
                    .unwrap_or_else(|| Signal::TERM.to_string())
            }
        };
        info!("Sending {signal} to container '{}'", container.name);
        let options = KillContainerOptions { signal };
        docker.kill_container(&container.id, Some(options)).await
    });
    match result {
        // It's an error for Docker if the container has already stopped.
        Err(_) if is_running(container).is_ok_and(|is_running| !is_running) => Ok(()),
        result => result,
    }
}

/// Whether the container is still running.
pub(super) fn is_running(container: &Container) -> Result<bool> {
    ask(RESPONSE_TIMEOUT, async |docker| {
        match inspect(&docker, container).await {
            // Containers can be set up to be removed when they stop.
            Err(e) if is_gone(&e) => Ok(false),
            details => Ok(details?.state.and_then(|state| state.running) == Some(true)),
        }
    })
}

async fn inspect(
    docker: &Docker,
    container: &Container,
) -> std::result::Result<ContainerInspectResponse, DockerError> {
    let options = None::<InspectContainerOptions>;
    let details = docker.inspect_container(&container.id, options).await;
    read_parts(details, parts_of_details)
}

/// Gives an answer that bollard rejects another chance, with only the parts that killport needs.
///
/// A single value that bollard doesn't know is enough for that. Podman has some of its own, for
/// the health of a container for example.
fn read_parts<T: DeserializeOwned>(
    answer: std::result::Result<T, DockerError>,
    pick: impl Fn(&Value) -> Option<Value>,
) -> std::result::Result<T, DockerError> {
    let Err(DockerError::JsonDataError { contents, .. }) = &answer else {
        return answer;
    };
    let all: Option<Value> = serde_json::from_str(contents).ok();
    let parts = all.and_then(|all| pick(&all));
    let result = parts.and_then(|parts| serde_json::from_value(parts).ok());
    result.map_or(answer, Ok)
}

fn parts_of_list(list: &Value) -> Option<Value> {
    let parts = |container: &Value| {
        Some(json!({
            "Id": container.get("Id")?,
            "Names": container.get("Names"),
            "NetworkSettings": container.get("NetworkSettings"),
            "Ports": container.get("Ports"),
        }))
    };
    list.as_array()?.iter().map(parts).collect()
}

fn parts_of_details(details: &Value) -> Option<Value> {
    Some(json!({
        "Config": {"StopSignal": details.pointer("/Config/StopSignal")},
        "NetworkSettings": {"Ports": details.pointer("/NetworkSettings/Ports")},
        "State": {"Running": details.pointer("/State/Running")?},
    }))
}

/// Whether the error means that there is no such container.
fn is_gone(error: &DockerError) -> bool {
    let DockerError::DockerResponseServerError {
        status_code,
        message,
    } = error
    else {
        return false;
    };
    // Podman can say that it's an internal error while it removes the container.
    *status_code == 404 || message.contains("no such container")
}

/// Sends a request to Docker, but doesn't wait for the answer forever.
fn ask<T>(
    limit: Duration,
    request: impl AsyncFnOnce(Docker) -> std::result::Result<T, DockerError>,
) -> Result<T> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        match timeout(limit, async { request(connect().await?).await }).await {
            Ok(result) => result.map_err(to_io_error),
            Err(_) => Err(Error::new(
                ErrorKind::TimedOut,
                format!("Docker didn't respond within {} seconds", limit.as_secs()),
            )),
        }
    })
}

/// Connects to the Docker that the `docker` command uses: the one `DOCKER_HOST` points to,
/// or else the one of the current context (Docker Desktop, Colima, etc). If it isn't running, or
/// if the user may not use it, there can still be a Podman.
///
/// Either can also be on another computer. Those are ignored, because their containers have
/// nothing to do with the ports of this one.
async fn connect() -> std::result::Result<Docker, DockerError> {
    let docker = Docker::connect_with_local_defaults();
    if std::env::var_os("DOCKER_HOST").is_some_and(|host| !host.is_empty()) {
        return docker;
    }

    // The current context can be a leftover, while another Docker is running.
    let candidates = [
        docker,
        Docker::connect_with_socket_defaults(),
        connect_to_podman(),
    ];
    let mut forbidden = None;
    for docker in candidates.into_iter().flatten() {
        match docker.ping().await.map_err(to_io_error) {
            Err(e) if is_not_running(&e) => {}
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                forbidden.get_or_insert(docker);
            }
            _ => return Ok(docker),
        }
    }
    forbidden.map_or_else(connect_to_podman, Ok)
}

#[cfg(target_os = "linux")]
fn connect_to_podman() -> std::result::Result<Docker, DockerError> {
    Docker::connect_with_podman_defaults()
}

/// Podman runs in a virtual machine there. This is the socket of the one that it creates if
/// the user doesn't choose another name.
#[cfg(target_os = "macos")]
fn connect_to_podman() -> std::result::Result<Docker, DockerError> {
    let socket = std::env::temp_dir().join("podman/podman-machine-default-api.sock");
    let host = format!("unix://{}", socket.display());
    Docker::connect_with_host(&host)
}

/// Podman uses the pipe of Docker there.
#[cfg(windows)]
fn connect_to_podman() -> std::result::Result<Docker, DockerError> {
    Docker::connect_with_socket_defaults()
}

/// Picks what killport needs from the description of a container.
fn published_container(
    summary: ContainerSummary,
    is_in_container: bool,
) -> Option<PublishedContainer> {
    let id = summary.id?;
    // Links from other containers are listed as names too: "/web/db".
    let names = summary.names.into_iter().flatten();
    let name = names
        .map(|name| name.trim_start_matches('/').to_string())
        .find(|name| !name.contains('/'))
        .unwrap_or_else(|| id.chars().take(12).collect());
    let ports = summary.ports.into_iter().flatten();

    // If killport runs in a container, that's often not the network in which Docker opens the
    // ports. It is if it has the other end of the network of this container.
    let networks = summary.network_settings.and_then(|s| s.networks);
    let mut gateways = networks
        .iter()
        .flatten()
        .flat_map(|(_, network)| [&network.gateway, &network.ipv6_gateway])
        .flatten();
    Some(PublishedContainer {
        container: Container { id, name },
        ports: ports.filter_map(published_port).collect(),
        is_elsewhere: is_in_container && !gateways.any(|address| is_own_address(address)),
    })
}

/// Whether killport itself runs in a container. This gets the list of its mounts.
///
/// There are simpler signs, such as the file `/.dockerenv`, but Kubernetes doesn't have it. And
/// a system that was made from an image still has it, for example on WSL.
fn is_in_container(mounts: &str) -> bool {
    // Docker, Podman and Kubernetes put these files into every container.
    let files = ["/etc/hostname", "/run/.containerenv"];
    let mut paths = mounts.lines().filter_map(|line| line.split(' ').nth(4));
    paths.any(|path| files.contains(&path))
}

/// Whether this computer has the address, or the container that killport runs in.
fn is_own_address(address: &str) -> bool {
    // Programs can't use any other address.
    let address: Option<IpAddr> = address.parse().ok();
    address.is_some_and(|address| UdpSocket::bind((address, 0)).is_ok())
}

fn published_port(port: PortSummary) -> Option<PublishedPort> {
    let name = port.typ.map(|name| name.to_string());
    Some(PublishedPort {
        address: port.ip.unwrap_or_default(),
        port: port.public_port?,
        protocol: protocol(&name.unwrap_or_default()),
    })
}

/// Picks the published ports from the details of a container. The keys are the ones inside of
/// the container, such as "80/tcp".
fn all_ports(ports: PortMap) -> Vec<PublishedPort> {
    let ports = ports.iter().flat_map(|(inside, published)| {
        let (_, name) = inside.split_once('/').unwrap_or_default();
        let published = published.iter().flatten();
        published.filter_map(move |published| {
            Some(PublishedPort {
                address: published.host_ip.clone().unwrap_or_default(),
                port: published.host_port.as_ref()?.parse().ok()?,
                protocol: protocol(name),
            })
        })
    });
    ports.collect()
}

fn protocol(name: &str) -> Protocol {
    match name {
        "udp" => Protocol::Udp,
        "sctp" => Protocol::Sctp,
        _ => Protocol::Tcp,
    }
}

/// Converts an error, and finds out why if Docker couldn't be reached.
fn to_io_error(error: DockerError) -> Error {
    let causes = || successors(Some(&error as &dyn std::error::Error), |e| e.source());
    let kind = match &error {
        // It can also be in a folder that this user can't open.
        DockerError::SocketNotFoundError(path) => {
            let details = Path::new(path).metadata();
            details.map_or_else(|e| e.kind(), |_| ErrorKind::NotFound)
        }
        DockerError::IOError { err } => err.kind(),
        _ => causes()
            .find_map(|e| e.downcast_ref::<Error>())
            .map_or(ErrorKind::Other, Error::kind),
    };
    let message = match (&error, kind) {
        (_, ErrorKind::PermissionDenied) => "You don't have permission to use Docker".to_string(),
        // This one says it well.
        (DockerError::DockerResponseServerError { .. }, _) => error.to_string(),
        // The others only say which part of the client had a problem. The cause is better.
        _ => format!(
            "Docker didn't give a proper answer: {}",
            causes().last().unwrap_or(&error)
        ),
    };
    Error::new(kind, message)
}

/// Whether the error means that there is no container runtime.
fn is_not_running(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{
        ContainerSummaryNetworkSettings, EndpointSettings, PortBinding, PortSummaryTypeEnum,
    };

    #[test]
    fn containers_are_described() {
        let describe = |id: &str, names: &[&str], ports: Vec<PortSummary>| {
            let summary = ContainerSummary {
                id: Some(id.to_string()),
                names: Some(names.iter().map(|name| name.to_string()).collect()),
                ports: Some(ports),
                ..Default::default()
            };
            let found = published_container(summary, false).unwrap();
            assert_eq!(found.container.id, id);
            assert!(!found.is_elsewhere);
            (found.container.name, found.ports)
        };
        let port = |ip: Option<&str>, public_port, typ| PortSummary {
            ip: ip.map(str::to_string),
            private_port: 80,
            public_port,
            typ,
        };
        let published = |address: &str, port, protocol| PublishedPort {
            address: address.to_string(),
            port,
            protocol,
        };

        let ports = vec![
            port(Some("0.0.0.0"), Some(8080), Some(PortSummaryTypeEnum::TCP)),
            port(Some("::"), Some(8080), Some(PortSummaryTypeEnum::TCP)),
            port(None, Some(53), Some(PortSummaryTypeEnum::UDP)),
            port(None, Some(36412), Some(PortSummaryTypeEnum::SCTP)),
            port(None, Some(54), None),
            // This one is only open for other containers.
            port(None, None, Some(PortSummaryTypeEnum::TCP)),
        ];
        let expected = vec![
            published("0.0.0.0", 8080, Protocol::Tcp),
            published("::", 8080, Protocol::Tcp),
            published("", 53, Protocol::Udp),
            published("", 36412, Protocol::Sctp),
            published("", 54, Protocol::Tcp),
        ];
        let id = "4c01db0b339c2f8a";
        assert_eq!(
            describe(id, &["/web"], ports),
            ("web".to_string(), expected)
        );

        assert_eq!(describe(id, &["/shop/db", "/db"], vec![]).0, "db");
        assert_eq!(describe(id, &[], vec![]).0, "4c01db0b339c");
    }

    #[test]
    fn details_have_all_ports() {
        let published = |address: Option<&str>, port: &str| PortBinding {
            host_ip: address.map(str::to_string),
            host_port: Some(port.to_string()),
        };
        let ports = PortMap::from([
            (
                "80/tcp".to_string(),
                Some(vec![
                    published(Some("0.0.0.0"), "8080"),
                    published(Some("::"), "8080"),
                ]),
            ),
            ("53/udp".to_string(), Some(vec![published(None, "5353")])),
            // These are only open for other containers.
            ("81/tcp".to_string(), None),
            ("82/tcp".to_string(), Some(vec![published(None, "")])),
        ]);
        let mut found: Vec<_> = all_ports(ports)
            .into_iter()
            .map(|port| (port.port, port.protocol, port.address))
            .collect();
        found.sort();
        let expected = [
            (5353, Protocol::Udp, ""),
            (8080, Protocol::Tcp, "0.0.0.0"),
            (8080, Protocol::Tcp, "::"),
        ];
        assert_eq!(found, expected.map(|(port, p, a)| (port, p, a.to_string())));
    }

    #[test]
    fn unknown_values_do_no_harm() {
        fn read<T: DeserializeOwned>(answer: &Value, pick: fn(&Value) -> Option<Value>) -> T {
            let contents = answer.to_string();
            let error = serde_json::from_str::<T>(&contents).err().unwrap();
            let error = DockerError::JsonDataError {
                message: error.to_string(),
                column: error.column(),
                contents,
            };
            read_parts(Err(error), pick).unwrap()
        }

        let health = json!({"Status": "strange"});
        let mut container = json!({
            "Id": "4c01db0b339c2f8a",
            "Names": ["/web"],
            "NetworkSettings": {"Networks": {"podman": {"Gateway": "10.88.0.1"}}},
            "Ports": [{"PrivatePort": 80, "PublicPort": 8080, "Type": "tcp"}],
        });
        let expected: ContainerSummary = serde_json::from_value(container.clone()).unwrap();
        container["Health"] = health.clone();
        let list: Vec<ContainerSummary> = read(&json!([container]), parts_of_list);
        assert_eq!(list, [expected]);

        let mut details = json!({
            "Config": {"StopSignal": "SIGQUIT"},
            "NetworkSettings": {"Ports": {"80/tcp": [{"HostIp": "", "HostPort": "8080"}]}},
            "State": {"Running": true},
        });
        let expected: ContainerInspectResponse = serde_json::from_value(details.clone()).unwrap();
        details["State"]["Health"] = health;
        let found: ContainerInspectResponse = read(&details, parts_of_details);
        assert_eq!(found, expected);
    }

    #[test]
    fn containers_can_be_gone() {
        let error = |status_code, message: &str| DockerError::DockerResponseServerError {
            status_code,
            message: message.to_string(),
        };
        let podman = "container 4c01db0b339c does not exist in database: no such container";
        assert!(is_gone(&error(404, "No such container: 4c01db0b339c")));
        assert!(is_gone(&error(500, podman)));
        assert!(!is_gone(&error(500, "the network is broken")));
        assert!(!is_gone(&DockerError::RequestTimeoutError));
    }

    #[test]
    fn containers_have_special_mounts() {
        let root = "418 353 0:52 / / rw,relatime - overlay overlay rw,lowerdir=/a:/b\n";
        for file in [
            "427 418 254:1 /var/lib/docker/containers/39cd/hostname /etc/hostname rw,relatime - \
             ext4 /dev/vda1 rw",
            "463 455 0:24 /containers/storage/overlay-containers/5d84/userdata/.containerenv \
             /run/.containerenv rw,relatime - tmpfs tmpfs rw",
            "1235 1210 8:1 /var/lib/containerd/io.containerd.grpc.v1.cri/sandboxes/0c5a/hostname \
             /etc/hostname rw,relatime - ext4 /dev/sda1 rw",
        ] {
            assert!(is_in_container(&format!("{root}{file}\n")), "{file}");
        }
        // This is a normal system, even if its files come from an image.
        let volume = "64 27 8:1 /etc/hostname /mnt/etc/hostname rw - ext4 /dev/sda1 rw\n";
        for mounts in ["", root, &format!("{root}{volume}")] {
            assert!(!is_in_container(mounts), "{mounts}");
        }
    }

    #[test]
    fn the_docker_of_the_host_is_recognized() {
        let is_elsewhere = |gateways: &[&str], is_in_container| {
            let network = |gateway: &&str| EndpointSettings {
                gateway: Some(gateway.to_string()),
                ..Default::default()
            };
            let networks = gateways.iter().map(|g| (g.to_string(), network(g)));
            let summary = ContainerSummary {
                id: Some("4c01db0b339c2f8a".to_string()),
                network_settings: Some(ContainerSummaryNetworkSettings {
                    networks: Some(networks.collect()),
                }),
                ..Default::default()
            };
            published_container(summary, is_in_container)
                .unwrap()
                .is_elsewhere
        };
        // The second address is one that no computer has.
        let (own, other) = ("127.0.0.1", "192.0.2.1");
        assert!(is_elsewhere(&[other], true));
        assert!(is_elsewhere(&["", "no address"], true));
        assert!(is_elsewhere(&[], true));
        assert!(!is_elsewhere(&[own], true));
        assert!(!is_elsewhere(&[other, own], true));
        // It's normal for Docker Desktop that its network isn't there.
        assert!(!is_elsewhere(&[other], false));
        assert!(!is_elsewhere(&[], false));
    }

    #[test]
    fn errors_tell_whether_docker_is_running() {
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
        assert_eq!(error.to_string(), "You don't have permission to use Docker");
    }
}
