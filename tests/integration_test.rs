mod utils;
use regex::bytes::Regex;
#[cfg(unix)]
use std::net::UdpSocket;
use std::net::{TcpListener, TcpStream};
use std::process::Command as SystemCommand;
#[cfg(target_os = "linux")]
use utils::start_udp_listener;
use utils::{
    compile_listener, create_docker_config, get_available_port, is_process_alive, start,
    start_listener, start_tcp_listener,
};

use tempfile::tempdir;

#[cfg(unix)]
const MOCK_PROCESS_NAME: &str = "mock_process";
#[cfg(windows)]
const MOCK_PROCESS_NAME: &str = "mock_process.exe";

// test helper
fn assert_match(data: &[u8], msg: &str, port: u16) {
    let re = Regex::new(&format!(
        r"{msg} process '(\/tmp\/\.tmp\w+\/)?{MOCK_PROCESS_NAME}' listening on port {port}\n"
    ))
    .unwrap();
    assert!(
        re.is_match(data),
        "Output did not match expected pattern. Got: {}",
        String::from_utf8_lossy(data)
    );
}

// ─── CLI Basics ──────────────────────────────────────────────────────────────

#[test]
fn test_cli_no_args() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.assert().failure();
}

#[test]
fn test_cli_help_flag() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["--help"]).assert().success();
}

#[test]
fn test_cli_version_flag() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["--version"]).assert().success();
}

#[test]
fn test_cli_invalid_port_string() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["abc"]).assert().failure();
}

#[test]
fn test_cli_invalid_port_overflow() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["99999"]).assert().failure();
}

#[test]
fn test_cli_invalid_port_negative() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["-1"]).assert().failure();
}

#[test]
fn test_cli_invalid_mode() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["8080", "--mode", "foobar"]).assert().failure();
}

#[cfg(unix)]
#[test]
fn test_cli_invalid_signal() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["8080", "-s", "NOTASIGNAL"]).assert().failure();
}

// ─── Basic Kill Behavior ─────────────────────────────────────────────────────

#[test]
fn test_basic_kill_no_process() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string()])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", port));
}

#[test]
fn test_basic_kill_process() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string()]).assert().success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

// ─── TCP Killing ─────────────────────────────────────────────────────────────

#[test]
fn test_kill_tcp_ipv4_process() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string()]).assert().success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_kill_tcp_process_already_dead() {
    let port = get_available_port();
    // No listener started, port is free
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string()])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", port));
}

// ─── UDP Killing ─────────────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
#[test]
fn test_kill_udp_process() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_udp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string()]).assert().success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

// ─── Multiple Ports ──────────────────────────────────────────────────────────

#[test]
fn test_kill_multiple_ports_all_succeed() {
    let port1 = get_available_port();
    let port2 = get_available_port();
    let tempdir1 = tempdir().unwrap();
    let mut child1 = start_tcp_listener(tempdir1.path(), port1);
    let tempdir2 = tempdir().unwrap();
    let mut child2 = start_tcp_listener(tempdir2.path(), port2);

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port1.to_string(), &port2.to_string()])
        .assert()
        .success();
    let stdout = &command.get_output().stdout;
    let stdout_str = String::from_utf8_lossy(stdout);
    assert!(
        stdout_str.contains(&format!("listening on port {}", port1)),
        "Expected port {} in output: {}",
        port1,
        stdout_str
    );
    assert!(
        stdout_str.contains(&format!("listening on port {}", port2)),
        "Expected port {} in output: {}",
        port2,
        stdout_str
    );

    let _ = child1.kill();
    let _ = child1.wait();
    let _ = child2.kill();
    let _ = child2.wait();
}

#[test]
fn test_kill_multiple_ports_some_empty() {
    let port1 = get_available_port();
    let port2 = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port1);
    // port2 has no listener

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port1.to_string(), &port2.to_string()])
        .assert()
        .code(2);
    let stdout_str = String::from_utf8_lossy(&command.get_output().stdout);
    assert!(stdout_str.contains(&format!("listening on port {}", port1)));
    assert!(stdout_str.contains(&format!("No service found using port {}", port2)));

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_kill_multiple_ports_all_empty() {
    let port1 = get_available_port();
    let port2 = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port1.to_string(), &port2.to_string()])
        .assert()
        .code(2)
        .stdout(format!(
            "No service found using port {}\nNo service found using port {}\n",
            port1, port2
        ));
}

#[test]
fn test_kill_one_process_on_several_ports() {
    let ports = [get_available_port(), get_available_port()];
    let tempdir = tempdir().unwrap();
    let _child = start_listener(tempdir.path(), &ports, "nothing special");

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args(ports.map(|port| port.to_string())).assert();
    let output = command.get_output();
    assert_match(&output.stdout, "Successfully killed", ports[0]);
    assert_match(&output.stdout, "Successfully killed", ports[1]);
    command.success();
}

#[test]
fn test_repeated_port_is_only_reported_once() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let _child = start_listener(tempdir.path(), &[port], "nothing special");

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([port.to_string(), port.to_string()]).assert();
    let output = command.get_output();
    assert_match(&output.stdout, "Successfully killed", port);
    assert_eq!(output.stdout.iter().filter(|c| **c == b'\n').count(), 1);
    command.success();
}

#[test]
fn test_process_with_a_long_name_that_is_not_english() {
    // macOS cuts this name in the middle of a character.
    let name = "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{958b}\u{767a}\u{30b5}\u{30fc}\u{30d0}\u{30fc}";
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let binary = compile_listener(tempdir.path(), &[port], "nothing special")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let renamed = tempdir
        .path()
        .join(format!("{name}{name}{}", std::env::consts::EXE_SUFFIX));
    std::fs::rename(binary, &renamed).unwrap();
    let _child = start(&mut SystemCommand::new(renamed), &[port]);

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.arg(port.to_string()).assert();
    let stdout = String::from_utf8_lossy(&command.get_output().stdout).to_string();
    assert!(
        stdout.starts_with("Successfully killed process '")
            && stdout.ends_with(&format!("' listening on port {}\n", port)),
        "Got: {}",
        stdout
    );
    // Windows reports such names in the character set of the system.
    if cfg!(unix) {
        assert!(stdout.contains(name), "Got: {}", stdout);
    }
    command.success();
}

// ─── Waiting For The Process To Exit ─────────────────────────────────────────

#[test]
fn test_port_is_free_after_kill() {
    for _ in 0..5 {
        let port = get_available_port();
        let tempdir = tempdir().unwrap();
        let _child = start_listener(tempdir.path(), &[port], "nothing special");

        let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
        cmd.args([port.to_string()]).assert().success();
        if let Err(e) = TcpListener::bind(("127.0.0.1", port)) {
            panic!(
                "Port {} is still in use after killport is done: {}",
                port, e
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn test_waits_for_process_that_exits_late() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_listener(tempdir.path(), &[port], "exits a second after SIGTERM");

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string(), "-s", "sigterm"]).assert();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    command.success();
    assert!(
        child.try_wait().unwrap().is_some(),
        "killport didn't wait for the process to exit"
    );
}

#[cfg(unix)]
#[test]
fn test_process_that_ignores_the_signal_is_an_error() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let _child = start_listener(tempdir.path(), &[port], "ignores SIGTERM");

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string(), "-s", "sigterm"]).assert();
    let output = command.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("Port {}: Sent SIGTERM to process", port))
            && stderr.contains("it's still running"),
        "Got: {}",
        stderr
    );
    assert!(output.stdout.is_empty(), "Got: {:?}", output.stdout);
    command.code(1);

    // The signal that can't be ignored still works.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([port.to_string()]).assert().success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
}

#[cfg(unix)]
#[test]
fn test_process_that_only_closes_its_port() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let child = start_listener(tempdir.path(), &[port], "only stops listening on SIGTERM");

    // The port is free, which is what counts, but the process wasn't killed.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string(), "-s", "sigterm"]).assert();
    let stdout = String::from_utf8_lossy(&command.get_output().stdout).to_string();
    assert!(
        stdout.starts_with("Stopped process '")
            && stdout.ends_with(&format!(
                "' from listening on port {}, but it's still running\n",
                port
            )),
        "Got: {}",
        stdout
    );
    command.success();
    assert!(is_process_alive(child.id()));
}

#[cfg(unix)]
#[test]
fn test_signal_that_does_not_end_the_process() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let child = start_listener(tempdir.path(), &[port], "reloads on SIGHUP");

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string(), "-s", "sighup"]).assert();
    assert_match(&command.get_output().stdout, "Sent SIGHUP to", port);
    command.success();
    assert!(is_process_alive(child.id()));
}

// ─── Ports Of Other Users ────────────────────────────────────────────────────
// See permission_test.rs for the real thing, which needs sudo.

#[cfg(target_os = "linux")]
#[test]
fn test_port_of_a_process_that_can_not_be_seen() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping: nothing can be hidden from root");
        return;
    }
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let _child = start_listener(tempdir.path(), &[port], "hides its sockets");

    for extra in ["--mode=auto", "--mode=process", "--dry-run", "--no-fail"] {
        let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
        cmd.args([&port.to_string(), extra])
            .assert()
            .code(1)
            .stdout("")
            .stderr(format!(
                "Port {}: In use by a process that you don't have permission to access. Try again with sudo\n",
                port
            ));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn test_port_that_systemd_listens_on_for_a_user() {
    // systemd starts the service on the first connection, and there is none here.
    let port = get_available_port();
    let unit = format!("killport-test-{}", port);
    let started = SystemCommand::new("systemd-run")
        .args(["--user", "--quiet"])
        .arg(format!("--unit={}", unit))
        .arg(format!("--socket-property=ListenStream=127.0.0.1:{}", port))
        .args(["/bin/sleep", "60"])
        .output();
    if !started.is_ok_and(|output| output.status.success()) {
        eprintln!("skipping: systemd doesn't run services for this user");
        return;
    }

    // This must stay a dry run. If killport got it wrong, it would end everything that
    // the user runs, including the desktop.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string(), "--dry-run"]).assert();
    let _ = SystemCommand::new("systemctl")
        .args(["--user", "stop", &format!("{}.socket", unit)])
        .output();
    command.code(1).stdout("").stderr(format!(
        "Port {}: In use by systemd, which starts a service when it's needed. \
         Stop its socket unit instead, which 'systemctl --user list-sockets' shows\n",
        port
    ));
}

#[cfg(windows)]
#[test]
fn test_port_of_windows_itself() {
    use std::time::Duration;

    // This uses the web server that is part of Windows. IIS works the same way.
    let port = get_available_port();
    let script = format!(
        "$server = New-Object System.Net.HttpListener; \
         $server.Prefixes.Add('http://localhost:{port}/'); \
         $server.Start(); Start-Sleep 60"
    );
    let _server = utils::MockProcess(
        SystemCommand::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .spawn()
            .unwrap(),
    );
    assert!(
        utils::wait_for_tcp_port(port, Duration::from_secs(30)),
        "The web server did not start on port {}",
        port
    );

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.arg(port.to_string())
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!(
            "Port {}: In use by Windows itself, which can't be killed. \
             If it's a website, stop it in IIS or the program that runs it\n",
            port
        ));
}

// ─── Finding Docker ──────────────────────────────────────────────────────────
// See container_integration_test.rs for the rest, which needs Docker.

#[cfg(unix)]
#[test]
fn test_port_of_a_virtual_machine() {
    use std::os::unix::process::CommandExt;

    // Lima, which Colima uses, forwards all ports with a single SSH connection. On
    // Linux, killport recognizes it by its title. On macOS, by its control socket.
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let ssh = tempdir.path().join("ssh");
    let binary = compile_listener(tempdir.path(), &[port], "has an ssh.sock");
    std::fs::rename(binary, &ssh).unwrap();
    let title = format!("ssh: {}/ssh.sock", tempdir.path().display());
    let child = start(SystemCommand::new(ssh).arg0(&title), &[port]);

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.arg(port.to_string())
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!(
            "Port {port}: In use by '{title}', which containers or virtual machines depend on. \
             Use --mode process to kill it anyway\n"
        ));
    assert!(is_process_alive(child.id()));

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--mode", "process"])
        .assert()
        .success()
        .stdout(format!(
            "Successfully killed process '{title}' listening on port {port}\n"
        ));
}

#[test]
fn test_docker_on_another_computer_is_ignored() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let remote = TcpListener::bind("127.0.0.1:0").unwrap();
    remote.set_nonblocking(true).unwrap();
    let host = format!("tcp://{}", remote.local_addr().unwrap());

    let mut by_host = assert_cmd::cargo_bin_cmd!("killport");
    by_host.env("DOCKER_HOST", &host);
    let mut by_context = assert_cmd::cargo_bin_cmd!("killport");
    by_context
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT")
        .env(
            "DOCKER_CONFIG",
            create_docker_config(tempdir.path(), "remote", Some(&host)),
        );

    for mut cmd in [by_host, by_context] {
        // The result depends on whether this computer has Docker.
        cmd.args([&port.to_string(), "--mode", "container"])
            .output()
            .unwrap();
        assert!(
            remote.accept().is_err(),
            "killport must not kill containers on another computer"
        );
    }
}

#[cfg(unix)]
#[test]
fn test_docker_that_does_not_respond() {
    let ports = [get_available_port(), get_available_port()];
    let tempdir = tempdir().unwrap();
    let _child = start_listener(tempdir.path(), &ports, "nothing special");

    // Accepts connections, because the system does that, but never answers.
    let socket = tempdir.path().join("docker.sock");
    let _docker = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let docker_host = format!("unix://{}", socket.display());
    let message = "Docker didn't respond within 5 seconds";

    // It's unknown whether a container uses the ports.
    let started = std::time::Instant::now();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(ports.map(|port| port.to_string()))
        .args(["--mode", "container"])
        .env("DOCKER_HOST", &docker_host)
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!(
            "Port {}: {message}\nPort {}: {message}\n",
            ports[0], ports[1]
        ));

    // Processes can still be killed. This time, the current context leads to Docker.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args(ports.map(|port| port.to_string()))
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT")
        .env(
            "DOCKER_CONFIG",
            create_docker_config(tempdir.path(), "slow", Some(&docker_host)),
        )
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stderr(format!("Containers were not checked: {message}\n"));
    assert_match(
        &command.get_output().stdout,
        "Successfully killed",
        ports[0],
    );
    assert_match(
        &command.get_output().stdout,
        "Successfully killed",
        ports[1],
    );

    // Docker is only waited for once per run, not once per port.
    assert!(
        started.elapsed().as_secs() < 18,
        "Took {:?}",
        started.elapsed()
    );
}

// ─── Signal Handling ─────────────────────────────────────────────────────────

#[cfg(unix)]
#[test]
fn test_signal_sigkill() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "-s", "sigkill"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
fn test_signal_sigterm() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "-s", "sigterm"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
fn test_signal_sighup() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "-s", "sighup"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
fn test_signal_sigint() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "-s", "sigint"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

// ─── Mode Options ────────────────────────────────────────────────────────────

#[test]
fn test_mode_auto_finds_process() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "--mode", "auto"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_mode_process_finds_process() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "--mode", "process"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_mode_container_does_not_find_native_process() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd
        .args([&port.to_string(), "--mode", "container"])
        .assert()
        .code(2);
    let stdout_str = String::from_utf8_lossy(&output.get_output().stdout);
    // In container mode, native processes should not be killed
    assert!(
        stdout_str.contains("No container found") || stdout_str.contains("No service found"),
        "Expected no container found message, got: {}",
        stdout_str
    );
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_mode_auto_no_service_message() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--mode", "auto"])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", port));
}

#[test]
fn test_mode_process_no_service_message() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--mode", "process"])
        .assert()
        .code(2)
        .stdout(format!("No process found using port {}\n", port));
}

#[test]
fn test_mode_container_no_service_message() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--mode", "container"])
        .assert()
        .code(2)
        .stdout(format!("No container found using port {}\n", port));
}

#[test]
fn test_mode_short_flag() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "-m", "process"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Successfully killed", port);
    let _ = child.kill();
    let _ = child.wait();
}

// ─── Dry Run ─────────────────────────────────────────────────────────────────

#[test]
fn test_dry_run_does_not_kill() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let pid = child.id();

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "--dry-run"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Would kill", port);

    // Verify the process is still alive after dry run
    assert!(
        is_process_alive(pid),
        "Process should still be alive after dry run"
    );

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_dry_run_output_format() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "--dry-run"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&command.get_output().stdout);
    assert!(
        stdout.contains("Would kill"),
        "Dry run should say 'Would kill', got: {}",
        stdout
    );
    assert!(
        !stdout.contains("Successfully killed"),
        "Dry run should not say 'Successfully killed'"
    );

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_dry_run_no_process() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--dry-run"])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", port));
}

#[cfg(unix)]
#[test]
fn test_dry_run_with_signal() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port.to_string(), "--dry-run", "-s", "sigterm"])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Would kill", port);

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_dry_run_multiple_ports() {
    let port1 = get_available_port();
    let port2 = get_available_port();
    let tempdir1 = tempdir().unwrap();
    let tempdir2 = tempdir().unwrap();
    let mut child1 = start_tcp_listener(tempdir1.path(), port1);
    let mut child2 = start_tcp_listener(tempdir2.path(), port2);

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&port1.to_string(), &port2.to_string(), "--dry-run"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&command.get_output().stdout);
    assert!(stdout.contains("Would kill"));
    assert!(stdout.contains(&format!("port {}", port1)));
    assert!(stdout.contains(&format!("port {}", port2)));

    let _ = child1.kill();
    let _ = child1.wait();
    let _ = child2.kill();
    let _ = child2.wait();
}

// ─── Exit Codes ──────────────────────────────────────────────────────────────

#[test]
fn test_exit_code_success_on_kill() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string()]).assert().success();
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_exit_code_not_found() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string()]).assert().code(2);
}

#[test]
fn test_exit_code_not_found_with_no_fail() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--no-fail"])
        .assert()
        .success();
}

#[test]
fn test_exit_code_error_invalid_args() {
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.assert().failure();
}

// ─── Only Listening Sockets Are Targets ──────────────────────────────────────
// This test process owns the sockets below, so these tests must use --dry-run.

#[test]
fn test_outgoing_tcp_connection_is_not_a_target() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let server_port = server.local_addr().unwrap().port();
    let client = TcpStream::connect(("127.0.0.1", server_port)).unwrap();
    let client_port = client.local_addr().unwrap().port();

    // Nothing listens on the client's port; the OS picked it for the connection.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&client_port.to_string(), "--dry-run"])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", client_port));

    // The server is still a target while it has an open connection.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&server_port.to_string(), "--dry-run"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&command.get_output().stdout);
    assert!(stdout.contains("Would kill process"), "Got: {}", stdout);
}

// Windows doesn't report whether a UDP socket is connected to a peer.
#[cfg(unix)]
#[test]
fn test_connected_udp_socket_is_not_a_target() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let server_port = server.local_addr().unwrap().port();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client.connect(("127.0.0.1", server_port)).unwrap();
    let client_port = client.local_addr().unwrap().port();

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&client_port.to_string(), "--dry-run"])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", client_port));

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([&server_port.to_string(), "--dry-run"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&command.get_output().stdout);
    assert!(stdout.contains("Would kill process"), "Got: {}", stdout);
}

// ─── Edge Cases ──────────────────────────────────────────────────────────────

#[test]
fn test_port_zero_is_rejected() {
    // Sockets that were never bound report port 0, so accepting it would kill
    // unrelated processes. Keep --dry-run: without it, a regression kills them.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args(["0", "--dry-run"]).assert().failure();
    let stderr = String::from_utf8_lossy(&command.get_output().stderr);
    assert!(stderr.contains("invalid value '0'"), "Got: {}", stderr);
}

#[test]
fn test_port_65535() {
    // No test process owns this port, so don't kill whatever might.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args(["65535", "--dry-run"])
        .assert()
        .code(2)
        .stdout("No service found using port 65535\n");
}

#[test]
fn test_kill_same_port_twice_rapidly() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);

    // First kill should succeed
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string()]).assert().success();

    // Wait briefly for process to fully die
    std::thread::sleep(std::time::Duration::from_millis(200));

    // Second kill should find nothing
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string()])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", port));

    let _ = child.kill();
    let _ = child.wait();
}

// ─── Output Format Verification ──────────────────────────────────────────────

#[test]
fn test_output_no_service_format_auto() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string()])
        .assert()
        .code(2)
        .stdout(format!("No service found using port {}\n", port));
}

#[test]
fn test_output_no_process_format() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--mode", "process"])
        .assert()
        .code(2)
        .stdout(format!("No process found using port {}\n", port));
}

#[test]
fn test_output_no_container_format() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "--mode", "container"])
        .assert()
        .code(2)
        .stdout(format!("No container found using port {}\n", port));
}

#[test]
fn test_output_kill_message_contains_process_name() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd.args([&port.to_string()]).assert().success();
    let stdout = String::from_utf8_lossy(&command.get_output().stdout);
    assert!(stdout.contains("Successfully killed"));
    assert!(stdout.contains("mock_process"));
    assert!(stdout.contains(&format!("port {}", port)));
    let _ = child.kill();
    let _ = child.wait();
}

// ─── Combined Flags ──────────────────────────────────────────────────────────

#[cfg(unix)]
#[test]
fn test_combined_flags() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let mut child = start_tcp_listener(tempdir.path(), port);
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let command = cmd
        .args([
            &port.to_string(),
            "-m",
            "process",
            "-s",
            "sigterm",
            "--dry-run",
        ])
        .assert()
        .success();
    assert_match(&command.get_output().stdout, "Would kill", port);
    let _ = child.kill();
    let _ = child.wait();
}

// ─── Verbosity ──────────────────────────────────────────────────────────────

#[test]
fn test_verbose_output_succeeds() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.args([&port.to_string(), "-vvv", "--no-fail"])
        .assert()
        .success();
}

#[test]
fn test_quiet_suppresses_stderr() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd
        .args([&port.to_string(), "-q", "--no-fail"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.is_empty(),
        "Quiet mode should not produce stderr output, got: {}",
        stderr
    );
}

#[test]
fn test_very_quiet_suppresses_stderr() {
    let port = get_available_port();
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let output = cmd
        .args([&port.to_string(), "-qq", "--no-fail"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.is_empty(),
        "Very quiet mode should produce no stderr, got: {}",
        stderr
    );
}
