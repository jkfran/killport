mod utils;

use std::net::TcpListener;
use std::process::Command as SystemCommand;
use std::time::{Duration, Instant};
use utils::get_available_port;

/// Helper: run a container that listens on the given port.
/// Returns the container ID.
fn start_container(port: u16) -> String {
    run_container(&["-p", &format!("{}:80", port), "nginx:alpine"])
}

/// Helper: run a container with these arguments for `docker run`.
/// Returns the container ID.
fn run_container(args: &[&str]) -> String {
    let output = SystemCommand::new("docker")
        .args(["run", "-d", "--rm"])
        .args(args)
        .output()
        .expect("Failed to start container");

    assert!(
        output.status.success(),
        "docker run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8(output.stdout)
        .expect("Invalid container ID")
        .trim()
        .to_string()
}

/// Helper: check if a container is running.
fn is_container_running(container_id: &str) -> bool {
    let output = SystemCommand::new("docker")
        .args(["inspect", "-f", "{{.State.Running}}", container_id])
        .output();

    match output {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim() == "true",
        Err(_) => false,
    }
}

/// Helper: wait for a container to be healthy/running and its port to be reachable.
fn wait_for_container(container_id: &str, port: u16, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if is_container_running(container_id)
            && std::net::TcpStream::connect(format!("127.0.0.1:{}", port)).is_ok()
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Helper: check that the port can be used again. There is no waiting here, because
/// killport does that.
fn assert_port_is_free(port: u16) {
    if let Err(e) = TcpListener::bind(("0.0.0.0", port)) {
        panic!(
            "Port {} is still in use after killport is done: {}",
            port, e
        );
    }
}

/// Helper: force-remove a container (cleanup).
fn remove_container(container_id: &str) {
    let _ = SystemCommand::new("docker")
        .args(["rm", "-f", container_id])
        .output();
}

// ─── Container Integration Tests ─────────────────────────────────────────────
// All tests are #[ignore] so they only run when explicitly requested
// via `cargo test --test container_integration_test -- --ignored`

#[test]
#[ignore]
fn test_container_runtime_is_present() {
    // Verify container runtime is available in this environment
    let output = SystemCommand::new("docker")
        .args(["version"])
        .output()
        .expect("Container runtime not found");
    assert!(
        output.status.success(),
        "Container runtime is not running: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn test_kill_container_mode_container() {
    let port = get_available_port();
    let container_id = start_container(port);

    assert!(
        wait_for_container(&container_id, port, Duration::from_secs(15)),
        "Container did not become ready on port {}",
        port
    );

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd
        .args([&port.to_string(), "--mode", "container"])
        .assert()
        .success();

    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        stdout.contains("Successfully killed"),
        "Expected kill message, got: {}",
        stdout
    );
    assert!(
        stdout.contains("container"),
        "Expected 'container' in output, got: {}",
        stdout
    );

    assert!(
        !is_container_running(&container_id),
        "Container should be stopped after kill"
    );
    assert_port_is_free(port);

    remove_container(&container_id);
}

#[test]
#[ignore]
fn test_kill_container_mode_auto() {
    let port = get_available_port();
    let container_id = start_container(port);

    assert!(
        wait_for_container(&container_id, port, Duration::from_secs(15)),
        "Container did not become ready on port {}",
        port
    );

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd.args([&port.to_string()]).assert().success();

    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        stdout.contains("Successfully killed"),
        "Expected kill message, got: {}",
        stdout
    );

    assert!(
        !is_container_running(&container_id),
        "Container should be stopped after kill"
    );
    assert_port_is_free(port);

    remove_container(&container_id);
}

#[test]
#[ignore]
fn test_dry_run_container_still_alive() {
    let port = get_available_port();
    let container_id = start_container(port);

    assert!(
        wait_for_container(&container_id, port, Duration::from_secs(15)),
        "Container did not become ready on port {}",
        port
    );

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd
        .args([&port.to_string(), "--mode", "container", "--dry-run"])
        .assert()
        .success();

    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        stdout.contains("Would kill"),
        "Dry run should say 'Would kill', got: {}",
        stdout
    );

    // Container should still be running after dry run
    assert!(
        is_container_running(&container_id),
        "Container should still be alive after dry run"
    );

    remove_container(&container_id);
}

#[test]
#[ignore]
fn test_no_container_on_port() {
    let port = get_available_port();
    // No container started on this port

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--mode", "container"])
        .assert()
        .code(2)
        .stdout(format!("No container found using port {}\n", port));
}

#[test]
#[ignore]
fn test_container_mode_ignores_native_process() {
    // Start a native TCP listener, but use --mode container
    // The native process should NOT be killed
    let port = get_available_port();
    let tempdir = tempfile::tempdir().unwrap();
    let mut child = utils::start_tcp_listener(tempdir.path(), port);
    let pid = child.id();

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd
        .args([&port.to_string(), "--mode", "container"])
        .assert()
        .code(2);

    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        stdout.contains("No container found"),
        "Expected 'No container found', got: {}",
        stdout
    );

    // Native process should still be alive
    assert!(
        utils::is_process_alive(pid),
        "Native process should not be killed in container mode"
    );

    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
#[ignore]
fn test_kill_container_with_signal() {
    let port = get_available_port();
    let container_id = start_container(port);

    assert!(
        wait_for_container(&container_id, port, Duration::from_secs(15)),
        "Container did not become ready on port {}",
        port
    );

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd
        .args([&port.to_string(), "--mode", "container", "-s", "sigkill"])
        .assert()
        .success();

    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        stdout.contains("Successfully killed"),
        "Expected kill message, got: {}",
        stdout
    );

    assert!(
        !is_container_running(&container_id),
        "Container should be stopped after SIGKILL"
    );

    remove_container(&container_id);
}

#[test]
#[ignore]
fn test_auto_mode_port_forwarder_not_in_output() {
    // In auto mode with a container, port forwarder processes (docker-proxy,
    // OrbStack Helper, etc.) should be skipped — only the container is killed
    let port = get_available_port();
    let container_id = start_container(port);

    assert!(
        wait_for_container(&container_id, port, Duration::from_secs(15)),
        "Container did not become ready on port {}",
        port
    );

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd.args([&port.to_string()]).assert().success();

    let stdout = String::from_utf8_lossy(&output.get_output().stdout);
    // docker-proxy should not appear as a killed process
    assert!(
        !stdout.contains("docker-proxy"),
        "docker-proxy should be filtered out, got: {}",
        stdout
    );

    remove_container(&container_id);
}

#[test]
#[ignore]
fn test_container_on_several_ports() {
    let ports = [get_available_port(), get_available_port()];
    let name = format!("killport-test-{}", ports[0]);
    let container_id = run_container(&[
        "--name",
        &name,
        "-p",
        &format!("{}:80", ports[0]),
        "-p",
        &format!("{}:80/udp", ports[1]),
        "nginx:alpine",
    ]);
    let is_ready = wait_for_container(&container_id, ports[0], Duration::from_secs(15));

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args(ports.map(|port| port.to_string())).assert();

    remove_container(&container_id);
    assert!(is_ready, "Container did not become ready");
    command.success().stdout(format!(
        "Successfully killed container '{name}' listening on port {}\n\
         Successfully killed container '{name}' listening on port {}\n",
        ports[0], ports[1]
    ));
}

#[test]
#[ignore]
fn test_container_and_process_on_one_port() {
    // They can share a port, because the container only uses it for UDP.
    let port = get_available_port();
    let name = format!("killport-test-{}", port);
    let tempdir = tempfile::tempdir().unwrap();
    let mut child = utils::start_listener(tempdir.path(), &[port], "nothing special");
    let container_id = run_container(&[
        "--name",
        &name,
        "-p",
        &format!("{}:80/udp", port),
        "nginx:alpine",
    ]);

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.arg(port.to_string()).assert();

    let is_running = is_container_running(&container_id);
    remove_container(&container_id);
    let stdout = String::from_utf8_lossy(&command.get_output().stdout).to_string();
    assert!(
        stdout.starts_with(&format!(
            "Successfully killed container '{name}' listening on port {port}\n\
             Successfully killed process '"
        )) && stdout.lines().count() == 2,
        "Got: {}",
        stdout
    );
    command.success().stderr("");
    assert!(!is_running, "The container should be stopped");
    assert!(
        child.try_wait().unwrap().is_some(),
        "The process should be killed"
    );
}

#[test]
#[ignore]
fn test_containers_in_a_pod() {
    let version = SystemCommand::new("docker")
        .arg("version")
        .output()
        .unwrap();
    if !String::from_utf8_lossy(&version.stdout).contains("Podman") {
        eprintln!("skipping: only Podman has pods");
        return;
    }
    let podman = |args: &[&str]| {
        let output = SystemCommand::new("podman").args(args).output().unwrap();
        assert!(output.status.success(), "podman {:?}: {:?}", args, output);
    };
    const IMAGE: &str = "docker.io/library/nginx:alpine";

    // The ports belong to the pod, so it isn't known which container uses them. It
    // could be the database as well.
    let port = get_available_port();
    let pod = format!("killport-test-{}", port);
    let [app, db] = ["app", "db"].map(|name| format!("{pod}-{name}"));
    let published = format!("{}:80", port);
    podman(&["pod", "create", "--name", &pod, "-p", &published]);
    podman(&["run", "-d", "--pod", &pod, "--name", &app, IMAGE]);
    podman(&[
        "run", "-d", "--pod", &pod, "--name", &db, IMAGE, "sleep", "60",
    ]);
    let is_ready = wait_for_container(&app, port, Duration::from_secs(15));

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.arg(port.to_string()).assert();

    let are_running = [&app, &db].map(|name| is_container_running(name));
    podman(&["pod", "rm", "-f", &pod]);
    assert!(is_ready, "The pod did not become ready on port {}", port);
    assert_eq!(are_running, [true, true]);
    let stderr = String::from_utf8_lossy(&command.get_output().stderr).to_string();
    assert!(
        stderr.starts_with(&format!(
            "Port {port}: In use by containers that share a network: '"
        )) && stderr.contains(&format!("'{app}'"))
            && stderr.contains(&format!("'{db}'")),
        "Got: {}",
        stderr
    );
    command.code(1).stdout("");
}

#[cfg(unix)]
#[test]
#[ignore]
fn test_container_that_ignores_the_signal() {
    // A shell doesn't react to SIGTERM when it's the main process of a container.
    let port = get_available_port();
    let name = format!("killport-test-{}", port);
    let container_id = run_container(&[
        "--name",
        &name,
        "-p",
        &format!("{}:80", port),
        "nginx:alpine",
        "sh",
        "-c",
        "nginx; while true; do sleep 1; done",
    ]);
    let is_ready = wait_for_container(&container_id, port, Duration::from_secs(15));

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let ignored = cmd.args([&port.to_string(), "-s", "sigterm"]).assert();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let killed = cmd.arg(port.to_string()).assert();

    remove_container(&container_id);
    assert!(is_ready, "Container did not become ready");
    ignored.code(1).stdout("").stderr(format!(
        "Port {port}: Sent SIGTERM to container '{name}', but it's still running 5 seconds later. \
         Run killport without --signal to force it to stop\n"
    ));
    killed.success().stdout(format!(
        "Successfully killed container '{name}' listening on port {port}\n"
    ));
}

#[cfg(unix)]
#[test]
#[ignore]
fn test_signal_that_does_not_end_the_container() {
    // nginx reloads its configuration.
    let port = get_available_port();
    let name = format!("killport-test-{}", port);
    let container_id = run_container(&[
        "--name",
        &name,
        "-p",
        &format!("{}:80", port),
        "nginx:alpine",
    ]);
    let is_ready = wait_for_container(&container_id, port, Duration::from_secs(15));

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string(), "-s", "sighup"]).assert();

    let is_running = is_container_running(&container_id);
    remove_container(&container_id);
    assert!(is_ready, "Container did not become ready");
    command.success().stdout(format!(
        "Sent SIGHUP to container '{name}' listening on port {port}\n"
    ));
    assert!(is_running);
}

#[cfg(unix)]
#[test]
#[ignore]
fn test_docker_context_that_does_not_work() {
    if std::env::var_os("DOCKER_HOST").is_some() {
        eprintln!("skipping: this needs a container in the default Docker");
        return;
    }
    let port = get_available_port();
    let container_id = start_container(port);

    // Nobody listens on this socket anymore.
    let tempdir = tempfile::tempdir().unwrap();
    let socket = tempdir.path().join("docker.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    let stopped = format!("unix://{}", socket.display());

    let commands = [
        ("removed", None),
        ("stopped", Some(stopped.as_str())),
        ("remote", Some("tcp://127.0.0.1:1")),
    ]
    .map(|(name, host)| {
        let config = utils::create_docker_config(tempdir.path(), name, host);
        let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
        cmd.args([&port.to_string(), "--mode", "container", "--dry-run"])
            .env_remove("DOCKER_CONTEXT")
            .env("DOCKER_CONFIG", config)
            .assert()
    });

    remove_container(&container_id);
    for command in commands {
        let command = command.success();
        let stdout = String::from_utf8_lossy(&command.get_output().stdout);
        assert!(
            stdout.starts_with("Would kill container '"),
            "Got: {}",
            stdout
        );
    }
}
