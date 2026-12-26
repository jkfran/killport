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

    let advice = common::sudo();
    let expected =
        format!("Port {port}: In use by a process of user 'root'. Try again with {advice}\n");
    killport(port).assert(1, "", &expected);

    // The advice has to be right. On macOS, sudo finds killport like the shell does.
    let killport_as_root = if advice == "sudo" {
        format!("sudo {}", env!("CARGO_BIN_EXE_killport"))
    } else {
        advice
    };
    let output = output_of(Command::new("sh").args(["-c", &format!("{killport_as_root} {port}")]));
    let start = format!("Successfully killed process '{}' (PID ", server.name());
    assert!(output.stdout.starts_with(&start), "{output:?}");
    assert_eq!((output.code, output.stderr), (Some(0), String::new()));
    killport(port).assert(2, &format!("No service found using port {port}\n"), "");
}

#[cfg(unix)]
#[test]
#[ignore = "needs sudo without a password"]
fn a_port_can_come_from_another_user() {
    // Any user can open a port, and pass it on to a program of root that accepts such things.
    // This program opens it as another user itself, which looks the same.
    let port = free_port();
    let mut server = Server::with_options(ServerOptions {
        sockets: &[format!("tcp 127.0.0.1:{port}")],
        behavior: "opens its ports as another user",
        with: &["sudo", "-n"],
        ..Default::default()
    });
    let start = format!("Port {port}: In use by process '{}' (PID ", server.name());
    let reason = "), which got the port from a program of another user. That can be a trick";
    for mode in ["auto", "process"] {
        let output = killport_as_root(&[&port.to_string(), "--mode", mode]);
        assert!(output.stderr.starts_with(&start), "{output:?}");
        assert!(output.stderr.contains(reason), "{output:?}");
        assert_eq!((output.code, output.stdout.as_str()), (Some(1), ""));
        assert!(server.is_running());
    }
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

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs sudo without a password"]
fn launchd_is_protected() {
    // It starts the service with the first connection, and there is none here.
    let port = free_port();
    let service = format!(
        "<plist version=\"1.0\"><dict>
           <key>Label</key><string>killport-test-{port}</string>
           <key>ProgramArguments</key><array><string>/bin/sleep</string><string>60</string></array>
           <key>Sockets</key><dict><key>Listener</key><dict>
             <key>SockNodeName</key><string>127.0.0.1</string>
             <key>SockServiceName</key><string>{port}</string>
           </dict></dict>
         </dict></plist>"
    );
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("service.plist");
    std::fs::write(&file, service).unwrap();
    let launchctl = |action: &str| output_of(Command::new("launchctl").arg(action).arg(&file));
    let loaded = launchctl("load");

    // This has to be a dry run, because a mistake here could restart the computer.
    let output = killport_as_root(&[&port.to_string(), "--dry-run"]);
    launchctl("unload");
    let start = format!("Port {port}: In use by process 'launchd' (PID 1), which starts a service");
    assert!(output.stderr.starts_with(&start), "{loaded:?} {output:?}");
    assert_eq!((output.code, output.stdout.as_str()), (Some(1), ""));
}

/// Changes the permission to access the processes of all users. An administrator has it, but
/// it's normally off. PowerShell turns it on for everything that it starts.
#[cfg(windows)]
fn change_debug_privilege(attributes: u32) {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, SE_DEBUG_NAME, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        ..Default::default()
    };
    let privilege = &mut privileges.Privileges[0];
    privilege.Attributes = attributes;
    let luid = &mut privilege.Luid;
    let mut token = null_mut();
    // SAFETY: all pointers are valid.
    unsafe {
        assert_ne!(LookupPrivilegeValueW(null(), SE_DEBUG_NAME, luid), FALSE);
        let access = TOKEN_ADJUST_PRIVILEGES;
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), access, &mut token),
            FALSE
        );
        let result = AdjustTokenPrivileges(token, FALSE, &privileges, 0, null_mut(), null_mut());
        assert_ne!(result, FALSE);
        CloseHandle(token);
    }
}

#[cfg(windows)]
#[test]
#[ignore = "needs an administrator"]
fn rules_for_ports_are_protected() {
    // Microsoft recommends this for servers in the Windows Subsystem for Linux.
    let port = free_port().to_string();
    let netsh = |arguments: String| {
        let mut command = Command::new("netsh");
        command.args(["interface", "portproxy"]);
        output_of(command.args(arguments.split(' ')))
    };
    let listen = format!("v4tov4 listenaddress=127.0.0.1 listenport={port}");
    netsh(format!(
        "add {listen} connectaddress=127.0.0.1 connectport=9"
    ));
    // The service opens the port a moment later.
    let started = std::time::Instant::now();
    let mut output = killport(format!("--dry-run {port}"));
    while output.code == Some(2) && started.elapsed().as_secs() < 20 {
        output = killport(format!("--dry-run {port}"));
    }
    netsh(format!("delete {listen}"));

    let start = format!("Port {port}: In use by process 'svchost.exe' (PID ");
    assert!(output.stderr.starts_with(&start), "{output:?}");
    assert!(
        output
            .stderr
            .contains("'netsh interface portproxy show all'"),
        "{output:?}"
    );
    assert_eq!((output.code, output.stdout.as_str()), (Some(1), ""));
}

#[cfg(windows)]
#[test]
#[ignore = "needs an administrator"]
fn administrators_can_kill_services() {
    use windows_sys::Win32::Security::SE_PRIVILEGE_REMOVED;

    let schtasks = |arguments: &[&str]| {
        let output = output_of(Command::new("schtasks").args(arguments));
        assert_eq!(output.code, Some(0), "{output:?}");
    };
    // Runs killport on a server of another user, after a rehearsal.
    let killport_on_service = |user: &str| {
        let port = free_port();
        let task = format!("killport-test-{port}");
        let server = format!(
            "powershell -NoProfile -Command $s = [Net.Sockets.TcpListener]::new([Net.IPAddress]\
             ::Loopback, {port}); $s.Start(); Start-Sleep 100"
        );
        let create = ["/Create", "/TN", &task, "/TR", &server, "/RU", user];
        schtasks(&[&create[..], &["/SC", "ONCE", "/ST", "00:00"]].concat());
        schtasks(&["/Run", "/TN", &task]);
        let started = std::time::Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(started.elapsed().as_secs() < 90, "The server didn't start");
        }
        let outputs = [killport(format!("--dry-run {port}")), killport(port)];
        // This one can fail, because the server should be gone.
        output_of(Command::new("schtasks").args(["/End", "/TN", &task]));
        schtasks(&["/Delete", "/F", "/TN", &task]);
        outputs
    };

    change_debug_privilege(0);
    for user in ["SYSTEM", r"NT AUTHORITY\NETWORKSERVICE"] {
        let results = ["Would kill", "Successfully killed"];
        for (output, result) in killport_on_service(user).into_iter().zip(results) {
            let start = format!("{result} process 'powershell.exe' (PID ");
            assert!(output.stdout.starts_with(&start), "{output:?}");
            assert_eq!((output.code, output.stderr.as_str()), (Some(0), ""));
        }
    }

    // Windows crashes without this service, which every computer has.
    let output = killport("--dry-run 135");
    let start = "Port 135: In use by process 'svchost.exe' (PID ";
    assert!(output.stderr.starts_with(start), "{output:?}");
    let advice = "), which is a part of Windows. 'tasklist /svc /fi \"PID eq ";
    assert!(output.stderr.contains(advice), "{output:?}");
    assert_eq!((output.code, output.stdout.as_str()), (Some(1), ""));

    // Other users don't have that permission.
    change_debug_privilege(SE_PRIVILEGE_REMOVED);
    for output in killport_on_service("SYSTEM") {
        assert!(
            output
                .stderr
                .contains(": In use by process 'powershell.exe' (PID ")
        );
        let end = "). Try again as Administrator\n";
        assert!(output.stderr.ends_with(end), "{output:?}");
        assert_eq!((output.code, output.stdout.as_str()), (Some(1), ""));
    }
}
