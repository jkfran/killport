//! Runs the `killport` command on ports of other users.
//!
//! These tests need sudo without a password, or an administrator on Windows. CI runs them with
//! `cargo test --test permissions -- --ignored`.

mod common;

#[cfg(unix)]
use common::{Output, Server, ServerOptions};
use common::{free_port, killport, output_of};
use std::process::Command;

#[cfg(unix)]
fn sudo(arguments: &[&str]) -> Output {
    output_of(Command::new("sudo").arg("-n").args(arguments))
}

#[cfg(unix)]
fn killport_as_root(arguments: &[&str]) -> Output {
    sudo(&[&[env!("CARGO_BIN_EXE_killport")], arguments].concat())
}

#[cfg(unix)]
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
fn process_ids_have_to_be_the_right_ones() {
    // Without a /proc of its own, a sandbox shows IDs that mean other processes in there.
    let port = free_port();
    let mut server = Server::start([port]);
    let command = [env!("CARGO_BIN_EXE_killport"), &port.to_string()];
    let sandbox = ["unshare", "--pid", "--fork"];
    let expected = "Can't find out which processes use the ports, because /proc has the process \
                    IDs of another PID namespace\n";
    sudo(&[&sandbox[..], &command].concat()).assert(1, "", expected);
    assert!(server.is_running());

    // With one, there is nothing to see.
    let sandbox = ["unshare", "--pid", "--fork", "--mount-proc"];
    let output = sudo(&[&sandbox[..], &command].concat());
    let start = format!("Port {port}: In use by a process of user '");
    assert!(output.stderr.starts_with(&start), "{output:?}");
    assert_eq!((output.code, output.stdout.as_str()), (Some(1), ""));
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

#[cfg(windows)]
#[test]
#[ignore = "needs an administrator"]
fn administrators_can_kill_services() {
    // This runs a server as the user that most services have.
    let port = free_port();
    let task = format!("killport-test-{port}");
    let server = format!(
        "powershell -NoProfile -Command $s = [Net.Sockets.TcpListener]::new([Net.IPAddress]\
         ::Loopback, {port}); $s.Start(); Start-Sleep 100"
    );
    let schtasks = |arguments: &[&str]| {
        let output = output_of(Command::new("schtasks").args(arguments));
        assert_eq!(output.code, Some(0), "{output:?}");
    };
    let start = ["/Create", "/TN", &task, "/TR", &server, "/RU", "SYSTEM"];
    schtasks(&[&start[..], &["/SC", "ONCE", "/ST", "00:00"]].concat());
    schtasks(&["/Run", "/TN", &task]);
    let started = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(started.elapsed().as_secs() < 90, "The server didn't start");
    }

    let output = killport(port);
    schtasks(&["/Delete", "/F", "/TN", &task]);
    let start = "Successfully killed process 'powershell.exe' (PID ";
    assert!(output.stdout.starts_with(start), "{output:?}");
    assert_eq!((output.code, output.stderr.as_str()), (Some(0), ""));
}
