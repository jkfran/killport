//! Runs the `killport` command on real containers.
//!
//! These tests need Docker, or Podman and a `docker` command that uses it. CI runs them with
//! `cargo test --test containers -- --ignored`.

mod common;

use common::{Output, Server, ServerOptions, free_port, killport, open, output_of};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

const IMAGE: &str = "docker.io/library/nginx:alpine";

fn run(program: &str, arguments: &[&str]) -> Output {
    output_of(Command::new(program).args(arguments))
}

/// A container that runs nginx. It's removed at the end, even if the test fails.
struct Container {
    name: String,
}

impl Container {
    /// Starts a container. `options` are the ones of `docker run`.
    fn start(port: u16, options: &[&str]) -> Self {
        Self::with_command(port, options, &[])
    }

    fn with_command(port: u16, options: &[&str], command: &[&str]) -> Self {
        let container = Self {
            name: format!("killport-test-{port}"),
        };
        let start = ["run", "--detach", "--name", &container.name];
        let output = run("docker", &[&start, options, &[IMAGE], command].concat());
        assert_eq!(output.code, Some(0), "{output:?}");
        container
    }

    /// Waits until nginx answers on this port. Before that, signals would reach a script that
    /// ignores them.
    fn wait_for(self, port: u16) -> Self {
        let started = Instant::now();
        while !is_answering(port).unwrap_or_default() {
            assert!(started.elapsed().as_secs() < 20, "It doesn't answer");
            sleep(Duration::from_millis(50));
        }
        self
    }

    /// Returns what killport calls it.
    fn service(&self) -> String {
        format!("container '{}'", self.name)
    }

    fn inspect(&self, format: &str) -> String {
        let output = run("docker", &["inspect", "--format", format, &self.name]);
        output.stdout.trim().to_string()
    }

    fn is_running(&self) -> bool {
        self.inspect("{{.State.Running}}") == "true"
    }
}

/// Whether a web server answers on this port. It isn't enough that a connection is possible,
/// because Docker accepts those even if the container doesn't.
fn is_answering(port: u16) -> io::Result<bool> {
    let mut connection = TcpStream::connect(("127.0.0.1", port))?;
    connection.set_read_timeout(Some(Duration::from_secs(1)))?;
    connection.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
    let mut answer = String::new();
    connection.read_to_string(&mut answer)?;
    Ok(answer.starts_with("HTTP/"))
}

impl Drop for Container {
    fn drop(&mut self) {
        run("docker", &["rm", "--force", &self.name]);
    }
}

#[test]
#[ignore = "needs Docker"]
fn a_container_is_killed() {
    let port = free_port();
    let publish = format!("{port}:80");
    for option in ["", "--mode container", "--signal SIGTERM", "--graceful"] {
        let container = Container::start(port, &["--publish", &publish]).wait_for(port);
        let service = container.service();

        // The process that forwards the port isn't mentioned.
        let expected = format!("Would kill {service} listening on port {port}\n");
        killport(format!("{port} {option} --dry-run")).assert(0, &expected, "");
        assert!(container.is_running());

        let expected = format!("Successfully killed {service} listening on port {port}\n");
        killport(format!("{port} {option}")).assert(0, &expected, "");
        // killport waits until the port can be used again.
        let socket = open(|| TcpListener::bind(("0.0.0.0", port)));
        assert!(socket.is_ok(), "{option}: {socket:?}");
        assert!(!container.is_running());
    }
}

#[test]
#[ignore = "needs Docker"]
fn a_container_is_listed() {
    let (port, udp_port) = (free_port(), free_port());
    let container = Container::start(
        port,
        &[
            "--publish",
            &format!("{port}:80"),
            "--publish",
            &format!("{udp_port}:53/udp"),
        ],
    )
    .wait_for(port);
    let entry = |port, protocol, status| {
        json!({
            "port": port,
            "protocols": [protocol],
            "type": "container",
            "name": container.name,
            "pid": null,
            "status": status,
            "error": null,
        })
    };
    for (option, status) in [("--list", "listening"), ("", "killed")] {
        let output = killport(format!("--json {port} {udp_port} {option}"));
        let mut found: Value = serde_json::from_str(&output.stdout).unwrap();
        found
            .as_array_mut()
            .unwrap()
            .sort_by_key(|entry| entry["port"] != port);
        let expected = json!([entry(port, "tcp", status), entry(udp_port, "udp", status)]);
        assert_eq!(found, expected);
        assert_eq!((output.code, output.stderr), (Some(0), String::new()));
    }
}

#[test]
#[ignore = "needs Docker"]
fn a_program_next_to_a_container_is_killed_too() {
    // They can use the same port with other protocols, or with other addresses.
    for (publish, socket) in [
        ("127.0.0.1:PORT:53/udp", "tcp 127.0.0.1:PORT"),
        ("127.0.0.1:PORT:80", "udp 127.0.0.1:PORT"),
        ("127.0.0.2:PORT:80", "tcp 127.0.0.1:PORT"),
    ] {
        if cfg!(not(target_os = "linux")) && publish.starts_with("127.0.0.2") {
            continue; // Only Linux has this address by default.
        }
        let port = free_port();
        let publish = publish.replace("PORT", &port.to_string());
        let container = Container::start(port, &["--publish", &publish]);
        let mut server = Server::with_options(ServerOptions {
            sockets: &[socket.replace("PORT", &port.to_string())],
            ..Default::default()
        });
        let expected = format!(
            "Successfully killed {} listening on port {port}\n\
             Successfully killed {} listening on port {port}\n",
            container.service(),
            server.service()
        );
        killport(port).assert(0, &expected, "");
        assert!(!container.is_running(), "{publish}");
        assert!(!server.is_running(), "{publish}");
    }
}

#[cfg(unix)]
#[test]
#[ignore = "needs Docker"]
fn graceful_uses_the_signal_of_the_container() {
    // The image of nginx says that a SIGQUIT is the right one. It ends without an error then.
    let port = free_port();
    let container = Container::start(port, &["--publish", &format!("{port}:80")]).wait_for(port);
    let output = killport(format!("{port} --graceful"));
    assert_eq!(output.code, Some(0), "{output:?}");
    assert_eq!(container.inspect("{{.State.ExitCode}}"), "0");
}

#[test]
#[ignore = "needs Docker"]
fn a_container_can_ignore_a_signal() {
    // That's normal for a shell if it's the main process of a container.
    let port = free_port();
    let command = ["sh", "-c", "nginx; while true; do sleep 1; done"];
    let publish = format!("{port}:80");
    let options = ["--publish", &publish, "--stop-signal", "SIGTERM"];
    let container = Container::with_command(port, &options, &command).wait_for(port);
    let service = container.service();

    let expected = format!(
        "Port {port}: Failed to kill {service}: it's still running 1 second after it got a \
         SIGTERM. Use --timeout to wait longer, or --graceful to kill it then\n"
    );
    killport(format!("{port} --signal SIGTERM --timeout 1")).assert(1, "", &expected);
    let expected = format!("Sent SIGHUP to {service} listening on port {port}\n");
    killport(format!("{port} --signal SIGHUP")).assert(0, &expected, "");
    assert!(container.is_running());

    let expected = format!("Successfully killed {service} listening on port {port}\n");
    killport(format!("{port} --graceful --timeout 1")).assert(0, &expected, "");
    assert!(!container.is_running());
}

#[test]
#[ignore = "needs Docker"]
fn a_container_does_not_come_back() {
    let port = free_port();
    let options = ["--restart", "always", "--publish", &format!("{port}:80")];
    let container = Container::start(port, &options).wait_for(port);
    let output = killport(port);
    assert_eq!(output.code, Some(0), "{output:?}");
    sleep(Duration::from_secs(2));
    assert!(!container.is_running());
}

#[test]
#[ignore = "needs Docker"]
fn containers_can_share_a_network() {
    if !run("docker", &["version"]).stdout.contains("Podman") {
        eprintln!("skipping: only Podman has pods");
        return;
    }
    let podman = |arguments: &[&str]| {
        let output = run("podman", arguments);
        assert_eq!(output.code, Some(0), "{output:?}");
    };

    // The port belongs to the pod, so it isn't known which container uses it. It could be the
    // database, too.
    let port = free_port();
    let pod = format!("killport-test-{port}");
    let [app, db] = ["app", "db"].map(|name| format!("{pod}-{name}"));
    let publish = format!("{port}:80");
    podman(&["pod", "create", "--name", &pod, "--publish", &publish]);
    podman(&["run", "--detach", "--pod", &pod, "--name", &app, IMAGE]);
    podman(&[
        "run", "--detach", "--pod", &pod, "--name", &db, IMAGE, "sleep", "60",
    ]);

    let output = killport(port);
    let states = [&app, &db].map(|name| {
        let format = ["inspect", "--format", "{{.State.Running}}", name];
        run("podman", &format).stdout
    });
    podman(&["pod", "rm", "--force", &pod]);
    for name in [app, db] {
        let line = format!(
            "Port {port}: In use by container '{name}', or by another container that shares its \
             network. killport can't tell which one it is, so stop them yourself\n"
        );
        assert!(output.stderr.contains(&line), "{output:?}");
    }
    assert_eq!((output.code, output.stdout), (Some(1), String::new()));
    assert_eq!(states, ["true\n", "true\n"]);
}

#[cfg(unix)]
#[test]
#[ignore = "needs Docker"]
fn a_docker_context_can_be_a_leftover() {
    use common::{docker_config, killport_with, use_docker_config};

    if std::env::var_os("DOCKER_HOST").is_some() {
        eprintln!("skipping: this needs a container in the default Docker");
        return;
    }
    let port = free_port();
    let container = Container::start(port, &["--publish", &format!("{port}:80")]);

    // Nothing listens on this socket anymore.
    let folder = tempfile::tempdir().unwrap();
    let socket = folder.path().join("docker.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    let stopped = format!("unix://{}", socket.display());

    for (name, host) in [
        ("removed", None),
        ("stopped", Some(stopped.as_str())),
        ("remote", Some("tcp://127.0.0.1:1")),
    ] {
        let config = docker_config(folder.path(), name, host);
        let output = killport_with(format!("{port} --mode container --dry-run"), |command| {
            use_docker_config(command, config);
        });
        let expected = format!(
            "Would kill {} listening on port {port}\n",
            container.service()
        );
        output.assert(0, &expected, "");
    }
}
