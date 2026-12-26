//! Runs the `killport` command on ports of other users.
//!
//! These tests need sudo without a password. CI runs them with
//! `cargo test --test permissions -- --ignored`.
#![cfg(unix)]

mod common;

use common::{Output, Server, ServerOptions, free_port, killport, output_of};
use std::process::Command;

fn sudo(arguments: &[&str]) -> Output {
    output_of(Command::new("sudo").arg("-n").args(arguments))
}

fn killport_as_root(arguments: &[&str]) -> Output {
    sudo(&[&[env!("CARGO_BIN_EXE_killport")], arguments].concat())
}

#[test]
#[ignore = "needs sudo without a password"]
fn root_can_kill_everything() {
    let port = free_port();
    let server = Server::with_options(ServerOptions {
        sockets: &[format!("tcp 127.0.0.1:{port}")],
        with: &["sudo", "-n"],
        ..Default::default()
    });

    let expected =
        format!("Port {port}: In use by a process of user 'root'. Try again with sudo\n");
    killport(port).assert(1, "", &expected);

    // The advice has to be right.
    let output = killport_as_root(&[&port.to_string()]);
    let start = format!("Successfully killed process '{}' (PID ", server.name());
    assert!(output.stdout.starts_with(&start), "{output:?}");
    assert_eq!((output.code, output.stderr), (Some(0), String::new()));
    killport(port).assert(2, &format!("No service found using port {port}\n"), "");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs sudo without a password"]
fn systemd_is_protected() {
    // It starts the service with the first connection, and there is none here.
    let port = free_port();
    let unit = format!("killport-test-{port}");
    let started = sudo(&[
        "systemd-run",
        "--quiet",
        &format!("--unit={unit}"),
        &format!("--socket-property=ListenStream=127.0.0.1:{port}"),
        "/bin/sleep",
        "60",
    ]);
    assert_eq!(started.code, Some(0), "{started:?}");

    // This has to be a dry run, because a mistake here could restart the computer.
    let output = killport_as_root(&[&port.to_string(), "--dry-run"]);
    sudo(&["systemctl", "stop", &format!("{unit}.socket")]);
    let expected = format!(
        "Port {port}: In use by process 'systemd' (PID 1), which starts a service when it's \
         needed. Stop its socket unit instead, which 'systemctl list-sockets' shows\n"
    );
    output.assert(1, "", &expected);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs sudo without a password"]
fn systemd_of_a_user_is_protected() {
    let port = free_port();
    let unit = format!("killport-test-{port}");
    let mut systemd_run = Command::new("systemd-run");
    systemd_run.args(["--user", "--quiet", &format!("--unit={unit}")]);
    systemd_run.arg(format!("--socket-property=ListenStream=127.0.0.1:{port}"));
    let started = output_of(systemd_run.args(["/bin/sleep", "60"]));
    if started.code != Some(0) {
        eprintln!("skipping: systemd doesn't run services for this user");
        return;
    }

    // These have to be dry runs, because a mistake here would end everything that the user
    // runs, including the desktop.
    let as_user = killport(format!("{port} --dry-run"));
    let as_root = killport_as_root(&[&port.to_string(), "--dry-run"]);
    let stop = ["--user", "stop", &format!("{unit}.socket")];
    output_of(Command::new("systemctl").args(stop));

    // Since version 254, systemd has a privilege that hides it from its own user, so the
    // message can also be to try again with sudo.
    assert_eq!((as_user.code, as_user.stdout.as_str()), (Some(1), ""));
    let start = format!("Port {port}: In use by process 'systemd' (PID ");
    let end = "), which starts a service when it's needed. Stop its socket unit instead, which \
               'systemctl --user list-sockets' shows\n";
    assert!(as_root.stderr.starts_with(&start), "{as_root:?}");
    assert!(as_root.stderr.ends_with(end), "{as_root:?}");
    assert_eq!((as_root.code, as_root.stdout.as_str()), (Some(1), ""));
}
