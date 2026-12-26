//! Talks to Docker, and to everything else that has the same API.

use super::{Container, Protocol, PublishedContainer, PublishedPort};
use crate::Signal;
use bollard::Docker;
use bollard::errors::Error as DockerError;
use bollard::models::{
    ContainerInspectResponse, ContainerSummary, PortSummary, PortSummaryTypeEnum,
};
use bollard::query_parameters::{
    InspectContainerOptions, KillContainerOptions, ListContainersOptions,
};
use log::{debug, info};
use std::io::{Error, ErrorKind, Result};
use std::iter::successors;
use std::net::{IpAddr, UdpSocket};
use std::path::Path;
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::time::timeout;

/// How long Docker gets to answer. It normally takes milliseconds.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long Docker gets to kill a container. It answers a SIGKILL only when the container
/// has stopped.
const KILL_TIMEOUT: Duration = Duration::from_secs(30);

/// Lists the containers that are running. There are none if Docker isn't running.
pub(super) fn list() -> Result<Vec<PublishedContainer>> {
    // Docker could look for a port by itself, but Podman can't.
    let list = ask(RESPONSE_TIMEOUT, async |docker| {
        docker.list_containers(None::<ListContainersOptions>).await
    });
    match list {
        Ok(list) => {
            let is_in_container = is_in_container();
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
            Err(DockerError::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(false),
            details => Ok(details?.state.and_then(|state| state.running) == Some(true)),
        }
    })
}

async fn inspect(
    docker: &Docker,
    container: &Container,
) -> std::result::Result<ContainerInspectResponse, DockerError> {
    let options = None::<InspectContainerOptions>;
    docker.inspect_container(&container.id, options).await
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
/// or else the one of the current context (Docker Desktop, Colima, etc).
///
/// Either can also be on another computer. Those are ignored, because their containers have
/// nothing to do with the ports of this one.
async fn connect() -> std::result::Result<Docker, DockerError> {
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

/// Whether killport itself runs in a container.
fn is_in_container() -> bool {
    // Docker creates the first one in every container, and Podman the second one.
    let files = ["/.dockerenv", "/run/.containerenv"];
    files.iter().any(|file| Path::new(file).exists())
}

/// Whether this computer has the address, or the container that killport runs in.
fn is_own_address(address: &str) -> bool {
    // Programs can't use any other address.
    let address: Option<IpAddr> = address.parse().ok();
    address.is_some_and(|address| UdpSocket::bind((address, 0)).is_ok())
}

fn published_port(port: PortSummary) -> Option<PublishedPort> {
    Some(PublishedPort {
        address: port.ip.unwrap_or_default(),
        port: port.public_port?,
        protocol: match port.typ {
            Some(PortSummaryTypeEnum::UDP) => Protocol::Udp,
            Some(PortSummaryTypeEnum::SCTP) => Protocol::Sctp,
            _ => Protocol::Tcp,
        },
    })
}

/// Converts an error, and finds out why if Docker couldn't be reached.
fn to_io_error(error: DockerError) -> Error {
    let kind = match &error {
        DockerError::SocketNotFoundError(_) => ErrorKind::NotFound,
        DockerError::IOError { err } => err.kind(),
        _ => successors(std::error::Error::source(&error), |e| e.source())
            .find_map(|e| e.downcast_ref::<Error>())
            .map_or(ErrorKind::Other, Error::kind),
    };
    if kind == ErrorKind::PermissionDenied {
        return Error::new(kind, "You don't have permission to use Docker");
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

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{ContainerSummaryNetworkSettings, EndpointSettings};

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
            // This one is only open for other containers.
            port(None, None, Some(PortSummaryTypeEnum::TCP)),
        ];
        let expected = vec![
            published("0.0.0.0", 8080, Protocol::Tcp),
            published("::", 8080, Protocol::Tcp),
            published("", 53, Protocol::Udp),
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
