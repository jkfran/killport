//! Runs the `killport` command on containers.
//!
//! Most of these tests need Docker, or Podman and a `docker` command that uses it. CI runs them
//! with `cargo test --test containers -- --ignored`. The tests at the end don't.

mod common;

use common::{
    Output, Server, ServerOptions, free_port, free_ports, killport, killport_with, open, output_of,
};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::io::ErrorKind;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::thread::sleep;
use std::time::{Duration, Instant};

const IMAGE: &str = "docker.io/library/nginx:alpine";
/// This one has to match the version of Windows.
#[cfg(windows)]
const WINDOWS_IMAGE: &str = "mcr.microsoft.com/windows/nanoserver:ltsc2025";

fn run(program: &str, arguments: &[&str]) -> Output {
    output_of(Command::new(program).args(arguments))
}

/// A container that is removed at the end, even if the test fails. Most of them run nginx.
struct Container {
    name: String,
}

impl Container {
    /// Starts a container. `options` are the ones of `docker run`.
    fn start(port: u16, options: &[&str]) -> Self {
        Self::with_command(port, options, &[])
    }

    fn with_command(port: u16, options: &[&str], command: &[&str]) -> Self {
        Self::with_image(IMAGE, port, options, command)
    }

    fn with_image(image: &str, port: u16, options: &[&str], command: &[&str]) -> Self {
        // Docker can still be removing the previous one for this port.
        static COUNT: AtomicUsize = AtomicUsize::new(1);
        let container = Self {
            name: format!("killport-test-{port}-{}", COUNT.fetch_add(1, SeqCst)),
        };
        let start = ["run", "--detach", "--name", &container.name];
        let output = run("docker", &[&start, options, &[image], command].concat());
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

/// Whether the tests use Podman.
fn is_podman() -> bool {
    run("docker", &["version"]).stdout.contains("Podman")
}

/// Whether there is a Docker that killport finds without any settings.
#[cfg(unix)]
fn is_docker_running() -> bool {
    let connection = open(|| UnixStream::connect("/var/run/docker.sock"));
    !connection
        .is_err_and(|e| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused))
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
    for (option, remove) in [
        ("", "--rm"),
        ("--mode container", "--rm=false"),
        ("--signal SIGTERM", "--rm=false"),
        // Docker removes it as soon as it stops.
        ("--graceful", "--rm"),
    ] {
        let container = Container::start(port, &["--publish", &publish, remove]).wait_for(port);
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

/// Windows has containers of its own, and killport reaches Docker in another way there.
#[cfg(windows)]
#[test]
#[ignore = "needs Docker with Windows containers"]
fn windows_containers_are_killed() {
    let system = run("docker", &["version", "--format", "{{.Server.Os}}"]).stdout;
    if system.trim() == "linux" {
        eprintln!("skipping: this Docker has Linux containers");
        return;
    }
    let port = free_port();
    let publish = format!("{port}:80");
    for option in ["", "--mode container", "--signal SIGTERM", "--graceful"] {
        let command = ["ping", "-t", "localhost"];
        let container =
            Container::with_image(WINDOWS_IMAGE, port, &["--publish", &publish], &command);
        let service = container.service();
        let expected = format!("Successfully killed {service} listening on port {port}\n");
        killport(format!("{port} {option}")).assert(0, &expected, "");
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

#[test]
#[ignore = "needs Docker"]
fn every_port_leads_to_the_container() {
    // Podman describes neighbouring ports in another way than Docker.
    let port = free_ports(3);
    let publish = format!("{port}-{}:80-82", port + 2);
    let container = Container::start(port, &["--publish", &publish]).wait_for(port);
    let service = container.service();
    let lines = |ports: &[u16], result: &str| -> String {
        let line = |port| format!("{result} {service} listening on port {port}\n");
        ports.iter().map(line).collect()
    };
    let all = [port, port + 1, port + 2];
    for mode in ["auto", "container"] {
        let output = killport(format!("--dry-run --mode {mode} {port}-{}", port + 2));
        output.assert(0, &lines(&all, "Would kill"), "");
    }
    killport(port + 1).assert(0, &lines(&[port + 1], "Successfully killed"), "");
    assert!(!container.is_running());
}

#[cfg(unix)]
#[test]
#[ignore = "needs Docker"]
fn graceful_uses_the_signal_of_the_container() {
    // The exit code shows which one it was.
    let port = free_port();
    let script = "trap 'exit 7' USR1; trap 'exit 8' TERM; nginx; while true; do sleep 0.1; done";
    let publish = format!("{port}:80");
    let options = ["--publish", &publish, "--stop-signal", "SIGUSR1"];
    let container = Container::with_command(port, &options, &["sh", "-c", script]).wait_for(port);
    let output = killport(format!("{port} --graceful"));
    assert_eq!(output.code, Some(0), "{output:?}");
    assert_eq!(container.inspect("{{.State.ExitCode}}"), "7");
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
         SIGTERM. Use --graceful to kill it then, or --timeout to wait longer\n"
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
    // It would if it had failed. With "always", Docker would also start it later if this test
    // gets interrupted.
    let port = free_port();
    let publish = format!("{port}:80");
    let options = ["--restart", "on-failure:3", "--publish", &publish];
    let container = Container::start(port, &options).wait_for(port);
    let output = killport(port);
    assert_eq!(output.code, Some(0), "{output:?}");
    sleep(Duration::from_secs(2));
    assert!(!container.is_running());
}

#[test]
#[ignore = "needs Docker"]
fn a_check_of_the_health_can_be_running() {
    // That's normal if a server hangs. Podman has words of its own for the health then:
    // "stopped" if the container ends during the check, and "reset" after a pause.
    let port = free_port();
    let publish = format!("{port}:80");
    let mut options = vec!["--publish", &publish];
    options.extend(["--health-cmd", "touch /tmp/checked; sleep 60"]);
    options.extend(["--health-interval", "1s", "--health-timeout", "60s"]);
    for option in ["", "--graceful"] {
        let container = Container::start(port, &options).wait_for(port);
        let started = Instant::now();
        while run("docker", &["exec", &container.name, "ls", "/tmp/checked"]).code != Some(0) {
            // Podman needs systemd for that.
            assert!(started.elapsed().as_secs() < 20, "There is no check");
            sleep(Duration::from_millis(50));
        }
        if option == "--graceful" {
            for command in ["pause", "unpause"] {
                let output = run("docker", &[command, &container.name]);
                assert_eq!(output.code, Some(0), "{output:?}");
            }
        }
        let service = container.service();
        let expected = format!("Successfully killed {service} listening on port {port}\n");
        killport(format!("{port} {option}")).assert(0, &expected, "");
        assert!(!container.is_running());
    }
}

#[test]
#[ignore = "needs Docker"]
fn containers_can_share_a_network() {
    if !is_podman() {
        eprintln!("skipping: Docker only lists the port for one of them");
        return;
    }
    let podman = |arguments: &[&str]| {
        let output = run("podman", arguments);
        assert_eq!(output.code, Some(0), "{output:?}");
    };

    // It isn't known which container uses the port. It could be the database, too.
    for is_pod in [true, false] {
        let port = free_port();
        let pod = format!("killport-test-{port}");
        let [app, db] = ["app", "db"].map(|name| format!("{pod}-{name}"));
        let publish = format!("--publish={port}:80");
        let network = if is_pod {
            podman(&["pod", "create", "--name", &pod, &publish]);
            podman(&["run", "--detach", "--pod", &pod, "--name", &app, IMAGE]);
            format!("--pod={pod}")
        } else {
            podman(&["run", "--detach", &publish, "--name", &app, IMAGE]);
            format!("--network=container:{app}")
        };
        podman(&[
            "run", "--detach", &network, "--name", &db, IMAGE, "sleep", "60",
        ]);

        let output = killport(port);
        let states = [&app, &db].map(|name| {
            let format = ["inspect", "--format", "{{.State.Running}}", name];
            run("podman", &format).stdout
        });
        // The first container can only be removed after the second one.
        let remove = ["rm", "--force", "--time=0"];
        if is_pod {
            podman(&[&["pod"], &remove[..], &[&pod]].concat());
        } else {
            podman(&[&remove[..], &[&db]].concat());
            podman(&[&remove[..], &[&app]].concat());
        }
        for name in [app, db] {
            let line = format!(
                "Port {port}: In use by container '{name}', or by another one that shares its \
                 network. killport can't tell which one it is, so stop it yourself, for example \
                 with 'podman stop', or with 'podman pod stop' if it's a pod\n"
            );
            assert!(output.stderr.contains(&line), "{output:?}");
        }
        assert_eq!((output.code, output.stdout), (Some(1), String::new()));
        assert_eq!(states, ["true\n", "true\n"]);
    }
}

/// These run killport itself in a container. Other builds of it need a C library that the image
/// doesn't have.
#[cfg(target_env = "musl")]
mod inside {
    use super::*;

    const KILLPORT: &str = concat!(env!("CARGO_BIN_EXE_killport"), ":/killport:ro");

    /// Runs a shell script in a new container that can use the Docker of its host. That's
    /// usual for the jobs of CI services, and for dev containers.
    fn run_in_container(options: &[&str], script: &str) -> Output {
        let host = std::env::var("DOCKER_HOST").unwrap_or_default();
        let socket = host
            .strip_prefix("unix://")
            .unwrap_or("/var/run/docker.sock");
        let socket = format!("{socket}:/var/run/docker.sock");
        let start = ["run", "--rm", "--volume", KILLPORT, "--volume", &socket];
        // Podman doesn't pass on the exit code.
        let script = format!("{script}; echo $?");
        let end = [IMAGE, "sh", "-c", &script];
        let mut output = run("docker", &[&start, options, &end].concat());
        let last_line = output.stdout.trim_end().rfind('\n').map_or(0, |i| i + 1);
        output.code = output.stdout.split_off(last_line).trim().parse().ok();
        output
    }

    /// Returns a script that starts a server with this command, and waits for it.
    fn serve(command: &str, port: u16) -> String {
        let is_listening = format!("/killport --mode process --list {port}");
        format!("{command} & {}", wait_for(&is_listening))
    }

    /// Returns a script that repeats a command until it succeeds, but not forever.
    fn wait_for(command: &str) -> String {
        format!("for i in $(seq 100); do {command} > /dev/null 2>&1 && break; sleep 0.1; done")
    }

    #[test]
    #[ignore = "needs Docker"]
    fn containers_of_the_host_are_left_alone() {
        let port = free_port();
        let publish = format!("{port}:80");
        let container = Container::start(port, &["--publish", &publish]).wait_for(port);
        let service = container.service();

        // On the network of killport, nothing uses this port.
        let nothing = format!("No service found using port {port}\n");
        let ignored = format!(
            "Ignoring containers that don't seem to use the ports of the one that killport runs in: \
             '{}'. The mode 'container' includes them\n",
            container.name
        );
        run_in_container(&[], &format!("/killport {port}")).assert(2, &nothing, &ignored);

        // Now there is a server, and it has nothing to do with the container.
        let script = serve(&format!("nc -l -p {port}"), port);
        let output = run_in_container(&[], &format!("{script}; /killport {port}"));
        let start = "Successfully killed process 'busybox' (PID ";
        assert!(output.stdout.starts_with(start), "{output:?}");
        assert_eq!(output.stdout.lines().count(), 1, "{output:?}");
        assert_eq!((output.code, output.stderr), (Some(0), ignored));

        // It's the right port if killport uses the network of the host. Rootless Podman doesn't
        // tell that.
        if !is_podman() {
            let script = format!("/killport {port} --dry-run");
            let expected = format!("Would kill {service} listening on port {port}\n");
            run_in_container(&["--network", "host"], &script).assert(0, &expected, "");
        }

        assert!(container.is_running());
        let expected = format!("Successfully killed {service} listening on port {port}\n");
        let script = format!("/killport {port} --mode container");
        run_in_container(&[], &script).assert(0, &expected, "");
        assert!(!container.is_running());
    }

    #[test]
    #[ignore = "needs Docker"]
    fn the_main_process_can_not_be_killed() {
        let port = free_port();
        let publish = format!("{port}:80");
        let options = ["--publish", &publish, "--volume", KILLPORT];
        let container = Container::start(port, &options).wait_for(port);
        let output = run("docker", &["exec", &container.name, "/killport", "80"]);
        let expected = "Port 80: Failed to kill process 'nginx' (PID 1): it's the main process of \
                        a container, so it can only be killed from outside\n";
        output.assert(1, "", expected);
        assert!(container.is_running());
    }

    #[test]
    #[ignore = "needs Docker"]
    fn workers_of_other_users_are_killed_too() {
        // This nginx has one process of root, which can't see that the other one, of the user
        // nginx, uses the same socket. It exists as soon as there is an answer.
        let config = "worker_processes 1; events {} http { server { listen 80; return 200; } }";
        let is_answering = wait_for("wget -O - http://127.0.0.1");
        let start = format!(
            "echo '{config}' > /tmp/config; nginx -c /tmp/config > /dev/null 2>&1; {is_answering}"
        );
        let output = run_in_container(&[], &format!("{start}; /killport 80"));
        let lines = output.stdout.lines();
        let start_of_line = "Successfully killed process 'nginx' (PID ";
        let killed = lines.filter(|line| line.starts_with(start_of_line)).count();
        assert_eq!((output.code, killed), (Some(0), 2), "{output:?}");
        assert_eq!(output.stderr, "");

        // Without the first one, there is no sign of who uses the port.
        let script = format!("{start}; pkill -KILL -o nginx; /killport 80");
        let expected = "Port 80: In use by an unknown process. In a container, root can only see \
                        it with the capability SYS_PTRACE\n";
        run_in_container(&[], &script).assert(1, "", expected);
    }

    #[test]
    #[ignore = "needs Docker"]
    fn root_does_not_see_everything() {
        let script = serve("su nobody -s /bin/sh -c 'nc -l -p 5000'", 5000);
        let script = format!("{script}; /killport 5000");
        let expected = "Port 5000: In use by a process of user 'nobody'. In a container, root can \
                        only see it with the capability SYS_PTRACE\n";
        run_in_container(&[], &script).assert(1, "", expected);

        // The advice has to be right.
        let output = run_in_container(&["--cap-add", "SYS_PTRACE"], &script);
        let start = "Successfully killed process 'busybox' (PID ";
        assert!(output.stdout.starts_with(start), "{output:?}");
        assert_eq!((output.code, output.stderr.as_str()), (Some(0), ""));
    }
}

#[cfg(unix)]
#[test]
#[ignore = "needs Docker"]
fn a_docker_context_can_be_a_leftover() {
    // Without any settings, killport uses the default Docker, or Podman if there is none.
    let has_setting = std::env::var_os("DOCKER_HOST").is_some();
    if has_setting != is_podman() || is_podman() == is_docker_running() {
        eprintln!("skipping: killport would use another Docker than the tests");
        return;
    }
    let port = free_port();
    let container = Container::start(port, &["--publish", &format!("{port}:80")]);

    // Nothing listens on this socket anymore.
    let folder = tempfile::tempdir().unwrap();
    let socket = folder.path().join("docker.sock");
    drop(UnixListener::bind(&socket).unwrap());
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

// ─── Without a real Docker ───────────────────────────────────────────────────

/// The address with which a container reaches its host. It's one that the host has, and that
/// matters if the tests run in a container themselves.
#[cfg(unix)]
const OWN_GATEWAY: &str = "127.0.0.1";

/// Creates settings for Docker whose current context points to `host`, or doesn't exist.
/// Returns the folder for the `DOCKER_CONFIG` variable.
fn docker_config(folder: &Path, name: &str, host: Option<&str>) -> PathBuf {
    // Docker finds a context by the SHA-256 of its name, but bollard looks at all of them.
    let config = folder.join(name);
    let context = config.join("contexts").join("meta").join(name);
    fs::create_dir_all(&context).unwrap();
    let settings = format!(r#"{{"currentContext": "{name}"}}"#);
    fs::write(config.join("config.json"), settings).unwrap();
    if let Some(host) = host {
        let endpoints = format!(r#"{{"docker": {{"Host": "{host}"}}}}"#);
        let description = format!(r#"{{"Name": "{name}", "Endpoints": {endpoints}}}"#);
        fs::write(context.join("meta.json"), description).unwrap();
    }
    config
}

/// Answers requests like Docker does. `answer` gets the path of each request. If it returns
/// nothing, there is no answer. `null` means that there is no such container, and a string is
/// an error message. Returns the value for the `DOCKER_HOST` variable.
#[cfg(unix)]
fn fake_docker(socket: &Path, answer: impl Fn(&str) -> Option<Value> + Send + 'static) -> String {
    use std::io::{BufRead, BufReader};

    let listener = open(|| UnixListener::bind(socket).unwrap());
    std::thread::spawn(move || {
        let mut unanswered = vec![];
        for connection in listener.incoming() {
            let mut connection = BufReader::new(connection.unwrap());
            let head: Vec<String> = connection
                .by_ref()
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            match answer(head[0].split(' ').nth(1).unwrap()) {
                Some(answer) => {
                    let (status, answer) = match answer {
                        Value::Null => ("404 Not Found", json!({"message": "no such container"})),
                        Value::String(message) => {
                            ("500 Internal Server Error", json!({"message": message}))
                        }
                        answer => ("200 OK", answer),
                    };
                    let answer = answer.to_string();
                    let head = "Content-Type: application/json\r\nConnection: close";
                    let length = answer.len();
                    let answer = format!(
                        "HTTP/1.1 {status}\r\n{head}\r\nContent-Length: {length}\r\n\r\n{answer}"
                    );
                    connection.get_mut().write_all(answer.as_bytes()).unwrap();
                }
                None => unanswered.push(connection),
            }
        }
    });
    format!("unix://{}", socket.display())
}

/// Describes a container for the list that Docker returns.
#[cfg(unix)]
fn describe(name: &str, gateway: &str, ports: &Value) -> Value {
    json!({
        "Id": name,
        "Names": [format!("/{name}")],
        "Ports": ports,
        "NetworkSettings": {"Networks": {"default": {"Gateway": gateway}}},
    })
}

/// Makes killport use the Docker of a context, no matter what the tests use.
fn use_docker_config(command: &mut Command, config: impl Into<OsString>) {
    command
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT");
    command.env("DOCKER_CONFIG", config.into());
}

#[test]
fn containers_can_be_the_only_target() {
    let port = free_port();
    let mut server = Server::start([port]);
    let expected = format!("No container found using port {port}\n");
    // There is no Docker, or it has no containers.
    #[cfg(windows)]
    let hosts = ["npipe:////./pipe/killport-test"];
    #[cfg(unix)]
    let folder = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let hosts = [
        format!("unix://{}/no.sock", folder.path().display()),
        fake_docker(&folder.path().join("docker.sock"), |_| Some(json!([]))),
    ];
    for host in hosts {
        let output = killport_with(format!("{port} --mode container"), |command| {
            command.env("DOCKER_HOST", host);
        });
        output.assert(2, &expected, "");
    }
    assert!(server.is_running());
}

#[test]
fn docker_on_another_computer_is_ignored() {
    let port = free_port();
    let folder = tempfile::tempdir().unwrap();
    let remote = TcpListener::bind("127.0.0.1:0").unwrap();
    remote.set_nonblocking(true).unwrap();
    let host = format!("tcp://{}", remote.local_addr().unwrap());
    let config = docker_config(folder.path(), "remote", Some(&host));

    // The result depends on whether this computer has Docker, too.
    let arguments = format!("{port} --mode container");
    killport_with(&arguments, |command| {
        command.env("DOCKER_HOST", &host);
    });
    killport_with(&arguments, |command| use_docker_config(command, config));
    let connection = remote.accept();
    assert!(connection.is_err(), "{connection:?}");
}

#[cfg(unix)]
#[test]
fn docker_can_fail_to_respond() {
    let folder = tempfile::tempdir().unwrap();
    let host = fake_docker(&folder.path().join("docker.sock"), |_| None);
    let config = docker_config(folder.path(), "slow", Some(&host));

    let port = free_ports(2);
    let server = Server::start([port, port + 1]);
    let started = Instant::now();

    // It's unknown whether a container uses the ports.
    let containers = std::thread::spawn({
        let host = host.clone();
        move || {
            killport_with(format!("{port} {} --mode container", port + 1), |command| {
                command.env("DOCKER_HOST", host);
            })
        }
    });
    // That's no reason to leave the processes alone.
    let processes = killport_with(format!("{port}-{}", port + 1), |command| {
        use_docker_config(command, config);
    });

    let problem = "Docker didn't respond within 10 seconds";
    let service = server.service();
    processes.assert(
        0,
        &format!(
            "Successfully killed {service} listening on port {port}\n\
             Successfully killed {service} listening on port {}\n",
            port + 1
        ),
        &format!("Containers were not checked: {problem}\n"),
    );
    let containers = containers.join().unwrap();
    containers.assert(1, "", &format!("{problem}\n"));
    // Docker gets one chance, and not one for each port.
    assert!(started.elapsed().as_secs() < 18, "{:?}", started.elapsed());
}

#[cfg(unix)]
#[test]
fn docker_can_refuse_to_kill() {
    let port = free_port();
    let ports = json!([{"PrivatePort": 80, "PublicPort": port, "Type": "tcp"}]);
    for is_running in [true, false] {
        let list = json!([describe("web", OWN_GATEWAY, &ports)]);
        let was_asked = AtomicBool::new(false);
        let folder = tempfile::tempdir().unwrap();
        let host = fake_docker(&folder.path().join("docker.sock"), move |path| {
            Some(match path {
                "/containers/json" if is_running || !was_asked.load(SeqCst) => list.clone(),
                "/containers/json" => json!([]),
                "/containers/web/kill?signal=SIGKILL" => {
                    was_asked.store(true, SeqCst);
                    json!("cannot kill container: web: permission denied")
                }
                "/containers/web/json" => json!({"State": {"Running": is_running}}),
                _ => panic!("{path}"),
            })
        });
        let output = killport_with(port, |command| {
            command.env("DOCKER_HOST", host);
        });
        if is_running {
            let error = format!(
                "Port {port}: Failed to kill container 'web': Docker responded with status code \
                 500: cannot kill container: web: permission denied\n"
            );
            output.assert(1, "", &error);
        } else {
            // It has stopped on its own in the meantime.
            let success = format!("Successfully killed container 'web' listening on port {port}\n");
            output.assert(0, &success, "");
        }
    }
}

#[cfg(unix)]
#[test]
fn answers_can_have_unknown_parts() {
    // Podman has states of health that Docker doesn't have. killport doesn't need them.
    let port = free_port();
    let ports = json!([{"PrivatePort": 80, "PublicPort": port, "Type": "tcp"}]);
    let mut container = describe("web", OWN_GATEWAY, &ports);
    container["Id"] = json!("4c01db0b339c");
    container["Health"] = json!({"Status": "reset"});
    let unknown = json!({"Config": {"StopSignal": "SIGQUIT"}, "State": "unknown"});
    for (option, signal, details) in [
        ("", "SIGKILL", None),
        ("--graceful", "SIGQUIT", None),
        ("", "SIGKILL", Some(unknown)),
        ("", "SIGKILL", Some(json!([]))),
    ] {
        let list = json!([container]);
        let is_clear = details.is_none();
        let was_killed = AtomicBool::new(false);
        let kill = format!("/containers/4c01db0b339c/kill?signal={signal}");
        let folder = tempfile::tempdir().unwrap();
        let host = fake_docker(&folder.path().join("docker.sock"), move |path| {
            let is_running = !was_killed.load(SeqCst);
            Some(match path {
                "/containers/json" if is_running => list.clone(),
                "/containers/json" => json!([]),
                "/containers/4c01db0b339c/json" => details.clone().unwrap_or_else(|| {
                    let health = if is_running { "reset" } else { "stopped" };
                    json!({
                        "Config": {"StopSignal": "SIGQUIT"},
                        "State": {"Running": is_running, "Health": {"Status": health}},
                    })
                }),
                path if path == kill => {
                    was_killed.store(true, SeqCst);
                    json!({})
                }
                _ => panic!("{path}"),
            })
        });
        let output = killport_with(format!("{port} {option}"), |command| {
            command.env("DOCKER_HOST", host);
        });
        if is_clear {
            let success = format!("Successfully killed container 'web' listening on port {port}\n");
            output.assert(0, &success, "");
        } else {
            // It has to know whether the container has stopped.
            let start = format!(
                "Port {port}: Failed to kill container 'web': Docker didn't give a proper answer: "
            );
            assert!(output.stderr.starts_with(&start), "{output:?}");
            assert_eq!((output.code, output.stdout), (Some(1), String::new()));
        }
    }
}

#[cfg(unix)]
#[test]
fn docker_can_give_strange_answers() {
    for (answer, cause) in [
        // The error depends on the moment when the connection ends.
        ("", ""),
        ("SSH-2.0-OpenSSH_9.9\r\n", "HTTP version"),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n<html>No</html>",
            "line 1",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n[{",
            "end of file",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            "expected a sequence",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n[\"container 1\"]",
            "expected struct",
        ),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("docker.sock");
        let listener = open(|| UnixListener::bind(&socket).unwrap());
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut connection = connection.unwrap();
                // Without an answer, it doesn't even wait for the request.
                if !answer.is_empty() {
                    let _ = connection.read(&mut [0; 1000]);
                    let _ = connection.write_all(answer.as_bytes());
                }
            }
        });

        let port = free_port();
        let server = Server::start([port]);
        let output = killport_with(port, |command| {
            command.env("DOCKER_HOST", format!("unix://{}", socket.display()));
        });
        let expected = format!(
            "Successfully killed {} listening on port {port}\n",
            server.service()
        );
        assert_eq!((output.code, output.stdout), (Some(0), expected));
        let warning = output.stderr;
        let start = "Containers were not checked: Docker didn't give a proper answer: ";
        assert!(warning.starts_with(start), "{warning}");
        assert!(warning.contains(cause), "{warning}");
        assert_eq!(warning.lines().count(), 1, "{warning}");
    }
}

#[cfg(unix)]
#[test]
fn the_answers_of_docker_stay_private() {
    let port = free_port();
    let published =
        json!([{"IP": "0.0.0.0", "PrivatePort": 80, "PublicPort": port, "Type": "tcp"}]);
    let mut container = describe("shop", "", &published);
    container["Labels"] = json!({"password": "secret"});
    let folder = tempfile::tempdir().unwrap();
    let list = json!([container]);
    let host = fake_docker(&folder.path().join("docker.sock"), move |_| {
        Some(list.clone())
    });
    for option in ["-vvv", "--no-fail"] {
        // If the tests run in a container, the other modes ignore those of Docker.
        let arguments = format!("{port} --dry-run --mode container {option}");
        let output = killport_with(arguments, |command| {
            // Developers can have this setting for their own programs.
            command.env("DOCKER_HOST", &host).env("RUST_LOG", "debug");
        });
        assert!(output.stdout.contains("container 'shop'"), "{output:?}");
        assert!(!output.stderr.contains("secret"), "{output:?}");
    }
}

#[cfg(unix)]
#[test]
fn podman_is_found_without_a_setting() {
    use std::os::unix::fs::PermissionsExt;

    if is_docker_running() {
        eprintln!("skipping: killport would use the default Docker");
        return;
    }
    let port = free_port();
    let ports = json!([{"PrivatePort": 80, "PublicPort": port, "Type": "tcp"}]);
    let list = json!([describe("web", OWN_GATEWAY, &ports)]);
    // On a Mac, it's the socket of a virtual machine.
    let (variable, name) = if cfg!(target_os = "macos") {
        ("TMPDIR", "podman-machine-default-api.sock")
    } else {
        ("XDG_RUNTIME_DIR", "podman.sock")
    };
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir(folder.path().join("podman")).unwrap();
    let podman = folder.path().join("podman").join(name);
    fake_docker(&podman, move |path| match path {
        "/_ping" => Some(json!({})),
        "/containers/json" => Some(list.clone()),
        "/version" => Some(json!({"Components": [{"Name": "Podman Engine"}]})),
        "/containers/web/json" => Some(json!({})),
        _ => panic!("{path}"),
    });
    let run = |mode: &str, config: &Path| {
        killport_with(format!("--dry-run --mode {mode} {port}"), |command| {
            use_docker_config(command, config);
            command.env(variable, folder.path());
        })
    };
    let expected = format!("Would kill container 'web' listening on port {port}\n");
    for mode in ["auto", "container"] {
        run(mode, folder.path()).assert(0, &expected, "");
    }

    // It's the same if there is a Docker that this user may not use.
    if nix::unistd::geteuid().is_root() {
        eprintln!("skipping the rest: root may use everything");
        return;
    }
    let docker = folder.path().join("docker.sock");
    let _listener = open(|| UnixListener::bind(&docker).unwrap());
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o000)).unwrap();
    let host = format!("unix://{}", docker.display());
    let config = docker_config(folder.path(), "forbidden", Some(&host));
    for mode in ["auto", "container"] {
        run(mode, &config).assert(0, &expected, "");
    }

    // Without Podman, that's the problem.
    fs::remove_file(podman).unwrap();
    let real = format!("/run/user/{}/podman/podman.sock", nix::unistd::geteuid());
    if Path::new(&real).exists() {
        eprintln!("skipping the rest: there is a real Podman, which killport finds, too");
        return;
    }
    let error = format!(
        "You don't have permission to use Docker. Try again with {}\n",
        common::sudo()
    );
    run("container", &config).assert(1, "", &error);
}

#[cfg(unix)]
#[test]
fn the_socket_can_be_out_of_reach() {
    use std::os::unix::fs::PermissionsExt;

    if nix::unistd::geteuid().is_root() {
        eprintln!("skipping: root can open every folder");
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let socket = folder.path().join("docker.sock");
    let _listener = open(|| UnixListener::bind(&socket).unwrap());
    fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o000)).unwrap();
    let port = free_port();
    let [any, container] = ["auto", "container"].map(|mode| {
        killport_with(format!("{port} --mode {mode}"), |command| {
            command.env("DOCKER_HOST", format!("unix://{}", socket.display()));
        })
    });
    fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o700)).unwrap();
    // It's normal that not everyone may use Docker.
    any.assert(2, &format!("No service found using port {port}\n"), "");
    container.assert(
        1,
        "",
        &format!(
            "You don't have permission to use Docker. Try again with {}\n",
            common::sudo()
        ),
    );
}

#[cfg(unix)]
#[test]
fn a_program_can_have_the_port_of_a_container() {
    // Colima and OrbStack start a container even if its port is taken.
    let [port, other] = [free_port(), free_port()];
    let server = Server::start([port, other]);
    let ports = json!([{"IP": "0.0.0.0", "PrivatePort": 80, "PublicPort": port, "Type": "tcp"}]);
    let list = json!([describe("web", OWN_GATEWAY, &ports)]);
    let folder = tempfile::tempdir().unwrap();
    let host = fake_docker(&folder.path().join("docker.sock"), move |_| {
        Some(list.clone())
    });
    let run = |arguments: String| {
        killport_with(arguments, |command| {
            command.env("DOCKER_HOST", &host);
        })
    };
    let service = server.service();
    let web = format!("Would kill container 'web' listening on port {port}\n");
    let error = format!(
        "Port {port}: In use by {service}, which could be what forwards the port to a container. \
         If it isn't, use --mode process to kill it\n"
    );
    run(format!("{port} --dry-run")).assert(1, &web, &error);

    // It also uses another port, and that's clear.
    let [first, second] = [port, other].map(|port| format!("{service} listening on port {port}\n"));
    let expected = format!("{web}Would kill {first}Would kill {second}");
    run(format!("{port} {other} --dry-run")).assert(0, &expected, "");
}

#[cfg(unix)]
#[test]
fn podman_does_not_list_all_ports() {
    // Before version 5.5, the list only has the first one of several neighbouring ports.
    let port = free_ports(2);
    let first = json!([{"PrivatePort": 9000, "PublicPort": port, "Type": "tcp"}]);
    // The first one stops before killport asks for its details.
    let list = json!([
        describe("job", OWN_GATEWAY, &json!([])),
        describe("minio", OWN_GATEWAY, &first),
    ]);
    let ports = json!({
        "80/tcp": null,
        "9000/tcp": [{"HostIp": "", "HostPort": port.to_string()}],
        "9001/tcp": [{"HostIp": "", "HostPort": (port + 1).to_string()}],
    });
    let details = json!({
        "NetworkSettings": {"Ports": ports},
        // Docker doesn't have this one.
        "State": {"Running": true, "Health": {"Status": "reset"}},
    });
    let forwarder = Server::with_options(ServerOptions {
        sockets: &[port, port + 1].map(|port| format!("tcp 127.0.0.1:{port}")),
        name: Some("rootlessport"),
        ..Default::default()
    });

    let run = |engine: &str, details: Option<Value>| {
        let list = list.clone();
        let version = json!({"Components": [{"Name": engine, "Version": "4.3.1"}]});
        let folder = tempfile::tempdir().unwrap();
        let host = fake_docker(&folder.path().join("docker.sock"), move |path| match path {
            "/version" => Some(version.clone()),
            "/containers/json" => Some(list.clone()),
            "/containers/job/json" => Some(Value::Null),
            "/containers/minio/json" => details.clone(),
            _ => panic!("{path}"),
        });
        killport_with(format!("--dry-run {port}-{}", port + 1), |command| {
            command.env("DOCKER_HOST", host);
        })
    };
    let expected = |port| format!("Would kill container 'minio' listening on port {port}\n");
    let both = format!("{}{}", expected(port), expected(port + 1));
    run("Podman Engine", Some(details)).assert(0, &both, "");

    let error = |port| {
        format!(
            "Port {port}: In use by {}, which containers or virtual machines depend on. Stop \
             those instead, or use --mode process to kill it anyway\n",
            forwarder.service()
        )
    };
    // Docker lists all of them. It doesn't answer other questions if a container hangs.
    run("Engine", None).assert(1, &expected(port), &error(port + 1));
    let warning = "Containers were not checked: Docker didn't respond within 10 seconds\n";
    let errors = format!("{warning}{}{}", error(port), error(port + 1));
    run("Podman Engine", None).assert(1, "", &errors);
}
