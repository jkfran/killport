#![cfg(unix)]

mod utils;

use std::process::Command as SystemCommand;
use std::time::Duration;
use tempfile::tempdir;
use utils::{compile_listener, get_available_port, wait_for_tcp_port};

// ─── Ports Of Other Users ────────────────────────────────────────────────────
// All tests are #[ignore] because they need sudo without a password. CI runs them
// with `cargo test --test permission_test -- --ignored`

#[test]
#[ignore = "needs sudo without a password"]
fn test_port_of_another_user() {
    let port = get_available_port();
    let tempdir = tempdir().unwrap();
    let binary = compile_listener(tempdir.path(), &[port], "nothing special");
    let mut sudo = SystemCommand::new("sudo")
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
    let output = SystemCommand::new("sudo")
        .args(["-n", env!("CARGO_BIN_EXE_killport"), &port.to_string()])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "Got: {:?}", output);
    assert!(
        stdout.starts_with("Successfully killed process '")
            && stdout.ends_with(&format!("mock_process' listening on port {}\n", port)),
        "Got: {}",
        stdout
    );
    let _ = sudo.wait();
}
