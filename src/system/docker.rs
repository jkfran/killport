//! Talks to Docker, and to everything else that has the same API.

use super::{Container, Protocol, PublishedContainer, PublishedPort};
use crate::Signal;
use bollard::Docker as Client;
use bollard::errors::Error as DockerError;
use bollard::models::{ContainerSummary, PortSummary, PortSummaryTypeEnum};
use bollard::query_parameters::{
    InspectContainerOptions, KillContainerOptions, ListContainersOptions,
};
use log::{debug, info};
use std::io::{Error, ErrorKind, Result};
use std::iter::successors;
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;

/// How long Docker gets to answer. It normally takes milliseconds.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long Docker gets to kill a container. It answers a SIGKILL only when the container
/// has stopped.
const KILL_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Docker {
    runtime: Runtime,
}

impl Docker {
    pub fn new() -> Result<Self> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        Ok(Self { runtime })
    }

    /// Lists the containers that are running. There are none if Docker isn't running.
    pub fn list(&self) -> Result<Vec<PublishedContainer>> {
        // Docker could look for a port by itself, but Podman can't.
        let list = self.ask(RESPONSE_TIMEOUT, async |docker| {
            docker.list_containers(None::<ListContainersOptions>).await
        });
        match list {
            Ok(list) => Ok(list.into_iter().filter_map(published_container).collect()),
            Err(e) if is_not_running(&e) => {
                debug!("There is no container runtime: {e}");
                Ok(vec![])
            }
            Err(e) => Err(e),
        }
    }

    /// Sends `signal` to a container, or else the one that the container is set up to stop
    /// with. It's fine if the container is already gone.
    pub fn signal(&self, container: &Container, signal: Option<Signal>) -> Result<()> {
        let result = self.ask(KILL_TIMEOUT, async |docker| {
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
            Err(_)
                if self
                    .is_running(container)
                    .is_ok_and(|is_running| !is_running) =>
            {
                Ok(())
            }
            result => result,
        }
    }

    /// Whether the container is still running.
    pub fn is_running(&self, container: &Container) -> Result<bool> {
        let details = self.ask(RESPONSE_TIMEOUT, async |docker| {
            inspect(&docker, container).await
        });
        match details {
            Ok(details) => Ok(details.state.and_then(|state| state.running) == Some(true)),
            // Containers can be set up to be removed when they stop.
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Sends a request to Docker, but doesn't wait for the answer forever.
    fn ask<T>(
        &self,
        limit: Duration,
        request: impl AsyncFnOnce(Client) -> std::result::Result<T, DockerError>,
    ) -> Result<T> {
        self.runtime.block_on(async {
            match timeout(limit, async { request(connect().await?).await }).await {
                Ok(result) => result.map_err(to_io_error),
                Err(_) => Err(Error::new(
                    ErrorKind::TimedOut,
                    format!("Docker didn't respond within {} seconds", limit.as_secs()),
                )),
            }
        })
    }
}

async fn inspect(
    docker: &Client,
    container: &Container,
) -> std::result::Result<bollard::models::ContainerInspectResponse, DockerError> {
    let options = None::<InspectContainerOptions>;
    docker.inspect_container(&container.id, options).await
}

/// Connects to the Docker that the `docker` command uses: the one `DOCKER_HOST` points to,
/// or else the one of the current context (Docker Desktop, Colima, etc).
///
/// Either can also be on another computer. Those are ignored, because their containers have
/// nothing to do with the ports of this one.
async fn connect() -> std::result::Result<Client, DockerError> {
    let docker = Client::connect_with_local_defaults();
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
    Client::connect_with_socket_defaults()
}

/// Picks what killport needs from the description of a container.
fn published_container(summary: ContainerSummary) -> Option<PublishedContainer> {
    let id = summary.id?;
    // Links from other containers are listed as names too: "/web/db".
    let names = summary.names.into_iter().flatten();
    let name = names
        .map(|name| name.trim_start_matches('/').to_string())
        .find(|name| !name.contains('/'))
        .unwrap_or_else(|| id.chars().take(12).collect());
    let ports = summary.ports.into_iter().flatten();
    Some(PublishedContainer {
        container: Container { id, name },
        ports: ports.filter_map(published_port).collect(),
    })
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

    #[test]
    fn containers_are_described() {
        let describe = |id: &str, names: &[&str], ports: Vec<PortSummary>| {
            let summary = ContainerSummary {
                id: Some(id.to_string()),
                names: Some(names.iter().map(|name| name.to_string()).collect()),
                ports: Some(ports),
                ..Default::default()
            };
            let found = published_container(summary).unwrap();
            assert_eq!(found.container.id, id);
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
