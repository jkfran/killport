#![cfg(unix)]

mod utils;

use std::process::{Command as SystemCommand, Output};
use std::time::Duration;
use tempfile::tempdir;
use utils::{compile_listener, get_available_port, wait_for_tcp_port};

// ─── Ports Of Other Users ────────────────────────────────────────────────────
// All tests are #[ignore] because they need sudo without a password. CI runs them
// with `cargo test --test permission_test -- --ignored`

/// Helper: run a command with sudo.
fn sudo(args: &[&str]) -> Output {
    SystemCommand::new("sudo")
        .arg("-n")
        .args(args)
        .output()
        .unwrap()
}

#[test]
#[ignore = "needs sudo without a password"]
fn test_port_of_another_user() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let binary = compile_listener(tempdir.path(), &[port], "nothing special");
    let mut child = SystemCommand::new("sudo")
        .arg("-n")
        .arg(binary)
        .spawn()
        .expect("Failed to start the mock process with sudo");
    assert!(
        wait_for_tcp_port(port, Duration::from_secs(5)),
        "The mock process did not start with sudo"
    );

    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    cmd.arg(port.to_string()).assert().code(1).stdout("").stderr(format!(
        "Port {}: In use by a process that you don't have permission to access. Try again with sudo\n",
        port
    ));

    // The advice has to be right.
    let output = sudo(&[env!("CARGO_BIN_EXE_killport"), &port.to_string()]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "Got: {:?}", output);
    assert!(
        stdout.starts_with("Successfully killed process '")
            && stdout.ends_with(&format!("mock_process' listening on port {}\n", port)),
        "Got: {}",
        stdout
    );
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs sudo without a password"]
fn test_port_that_systemd_listens_on() {
    // systemd starts the service on the first connection, and there is none here.
    let port = get_available_port();
    let unit = format!("killport-test-{}", port);
    let started = sudo(&[
        "systemd-run",
        "--quiet",
        &format!("--unit={}", unit),
        &format!("--socket-property=ListenStream=127.0.0.1:{}", port),
        "/bin/sleep",
        "60",
    ]);
    assert!(started.status.success(), "Got: {:?}", started);

    let output = sudo(&[env!("CARGO_BIN_EXE_killport"), &port.to_string()]);
    sudo(&["systemctl", "stop", &format!("{}.socket", unit)]);

    assert_eq!(output.status.code(), Some(1), "Got: {:?}", output);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "Port {}: In use by systemd, which starts a service when it's needed. \
             Stop its socket unit instead, which 'systemctl list-sockets' shows\n",
            port
        )
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs sudo without a password"]
fn test_port_that_systemd_listens_on_for_a_user() {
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

    // These must stay dry runs. If killport got it wrong, it would end everything that
    // the user runs, including the desktop.
    let mut cmd = assert_cmd::cargo_bin_cmd!("killport");
    let as_user = cmd.args([&port.to_string(), "--dry-run"]).assert();
    let as_root = sudo(&[
        env!("CARGO_BIN_EXE_killport"),
        &port.to_string(),
        "--dry-run",
    ]);
    let _ = SystemCommand::new("systemctl")
        .args(["--user", "stop", &format!("{}.socket", unit)])
        .output();

    // Since version 254, systemd has a privilege that hides it from its own user, so
    // the message can also be to try again with sudo.
    as_user.code(1).stdout("");
    assert_eq!(as_root.status.code(), Some(1), "Got: {:?}", as_root);
    assert_eq!(
        String::from_utf8_lossy(&as_root.stderr),
        format!(
            "Port {}: In use by systemd, which starts a service when it's needed. \
             Stop its socket unit instead, which 'systemctl --user list-sockets' shows\n",
            port
        )
    );
}
