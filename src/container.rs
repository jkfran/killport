use crate::killable::PERMISSION_HINT;
use crate::signal::KillportSignal;
use bollard::errors::Error as DockerError;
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

    /// Finds the containers associated with the specified `port`.
    pub fn find_target_containers(rt: &Runtime, port: u16) -> Result<Vec<Self>, Error> {
        // This gets all containers that are running. Docker could look for the port
        // by itself, but Podman can't.
        let containers = match ask(rt, RESPONSE_TIMEOUT, |docker| async move {
            docker.list_containers(None::<ListContainersOptions>).await
        }) {
            Ok(containers) => containers,
            Err(e) if is_not_running(&e) => {
                debug!("Container runtime not available: {}", e);
                return Ok(vec![]);
            }
            Err(e) => return Err(e),
        };

        Ok(containers
            .iter()
            .filter(|container| {
                let mut ports = container.ports.iter().flatten();
                ports.any(|published| published.public_port == Some(port))
            })
            .filter_map(|container| {
                // Links from other containers are listed as names too: "/web/db".
                let names = container.names.iter().flatten();
                let mut names = names.map(|name| name.trim_start_matches('/'));
                names
                    .find(|name| !name.contains('/'))
                    .map(|name| Container {
                        name: name.to_string(),
                    })
            })
            .collect())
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

/// Whether all containers depend on this process, because it runs them or forwards
/// their ports.
pub(crate) fn is_container_runtime(process_name: &str) -> bool {
    is_program(
        process_name,
        &[
            "com.docker.", // Docker Desktop
            "dockerd",
            "gvproxy",     // Podman on macOS and Windows
            "limactl",     // colima, Rancher Desktop
            "orbstack",    // OrbStack Helper
            "rootlesskit", // Docker without root
            "vpnkit",      // older versions of Docker Desktop
        ],
    )
}

/// Whether this process forwards ports, but not those of all containers.
pub(crate) fn is_port_forwarder(process_name: &str) -> bool {
    is_program(process_name, &["docker-proxy", "rootlessport", "wslrelay"])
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
        ] {
            assert!(is_container_runtime(name), "{name}");
            assert!(!is_port_forwarder(name), "{name}");
        }
        for name in [
            "/usr/bin/docker-proxy -proto tcp -host-ip 0.0.0.0 -host-port 8080",
            "rootlessport",
            "wslrelay.exe",
        ] {
            assert!(is_port_forwarder(name), "{name}");
            assert!(!is_container_runtime(name), "{name}");
        }
        for name in [
            "node /home/me/dockerd/server.js",
            "/opt/dockerd/bin/node server.js",
            "docker-registry serve /etc/docker/registry/config.yml",
            "ssh -L 8080:localhost:80 com.docker.example.com",
            "",
        ] {
            assert!(!is_container_runtime(name), "{name}");
            assert!(!is_port_forwarder(name), "{name}");
        }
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
