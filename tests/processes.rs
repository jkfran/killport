//! Runs the `killport` command on real processes.

mod common;

#[cfg(any(target_os = "macos", windows))]
use common::output_of;
use common::{
    OTHER_ADDRESS, Server, ServerOptions, free_port, free_ports, has_ipv6, killport, killport_with,
    open,
};
use serde_json::{Value, json};
use std::io::PipeWriter;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::Path;
#[cfg(any(target_os = "macos", windows))]
use std::process::Command;

// ─── Finding and killing ─────────────────────────────────────────────────────

#[test]
fn a_process_is_killed() {
    let port = free_port();
    let mut server = Server::start([port]);
    let service = server.service();

    let expected = format!("Would kill {service} listening on port {port}\n");
    killport(format!("{port} --dry-run")).assert(0, &expected, "");
    assert!(server.is_running());

    let expected = format!("Successfully killed {service} listening on port {port}\n");
    killport(port).assert(0, &expected, "");
    // killport waits until the process is gone, so the port can be used again right away.
    let _socket = open(|| TcpListener::bind(("127.0.0.1", port)).unwrap());
    assert!(!server.is_running());
}

#[test]
fn all_kinds_of_sockets_are_found() {
    for (protocols, sockets) in [
        ("tcp", &["tcp 127.0.0.1"][..]),
        ("tcp", &["tcp [::1]"]),
        ("tcp", &["tcp 0.0.0.0", "tcp [::1]"]),
        ("udp", &["udp 127.0.0.1"]),
        ("udp", &["udp [::1]"]),
        ("tcp,udp", &["udp 127.0.0.1", "tcp 127.0.0.1", "udp [::1]"]),
    ] {
        if !has_ipv6() && sockets.iter().any(|socket| socket.contains("[::1]")) {
            eprintln!("skipping {sockets:?}: there is no IPv6");
            continue;
        }
        let port = free_port();
        let sockets: Vec<_> = sockets.iter().map(|s| format!("{s}:{port}")).collect();
        let server = Server::with_options(ServerOptions {
            sockets: &sockets,
            ..Default::default()
        });

        let list = killport(format!("--list {port}"));
        assert_eq!(list.code, Some(0), "{sockets:?}: {list:?}");
        let lines: Vec<Vec<&str>> = list
            .stdout
            .lines()
            .map(|l| l.split_whitespace().collect())
            .collect();
        let (port_text, pid) = (port.to_string(), server.pid().to_string());
        assert_eq!(
            lines,
            [
                ["PORT", "PROTOCOL", "TYPE", "PID", "NAME"],
                [&port_text, protocols, "process", &pid, server.name()],
            ]
        );

        let expected = format!(
            "Successfully killed {} listening on port {port}\n",
            server.service()
        );
        killport(port).assert(0, &expected, "");
        killport(port).assert(2, &format!("No service found using port {port}\n"), "");
    }
}

#[test]
fn several_ports_can_be_given() {
    let ports = [free_port(), free_port(), free_port()];
    let [first, second, unused] = ports;
    let several = Server::start([first, second]);
    let another = Server::with_options(ServerOptions {
        sockets: &[format!("tcp {OTHER_ADDRESS}:{first}")],
        ..Default::default()
    });

    // The ones on the first port are in the order of their process IDs.
    let mut services = [several.service(), another.service()];
    if another.pid() < several.pid() {
        services.reverse();
    }
    let expected = format!(
        "No service found using port {unused}\n\
         Successfully killed {} listening on port {second}\n\
         Successfully killed {} listening on port {first}\n\
         Successfully killed {} listening on port {first}\n",
        several.service(),
        services[0],
        services[1],
    );
    let output = killport(format!("{unused} {second} {first} :{second} {unused}"));
    output.assert(2, &expected, "");
}

#[test]
fn a_range_of_ports_can_be_given() {
    let port = free_ports(4);
    let range = format!("{port}-{}", port + 3);
    let unused = format!("No service found using ports {range}\n");
    killport(&range).assert(2, &unused, "");
    killport(format!("{range} --no-fail")).assert(0, &unused, "");

    let last = Server::start([port + 3]);
    let first = Server::start([port]);
    let expected = format!(
        "Successfully killed {} listening on port {port}\n\
         Successfully killed {} listening on port {}\n",
        first.service(),
        last.service(),
        port + 3
    );
    killport(&range).assert(0, &expected, "");
}

#[test]
fn ports_have_names() {
    // Some distributions build their packages without it.
    if cfg!(unix) && !Path::new("/etc/services").exists() {
        eprintln!("skipping: there is no list of services");
        return;
    }
    // The tests don't own this port, so this has to be a dry run.
    let output = killport("--dry-run --no-fail http");
    let text = format!("{}{}", output.stdout, output.stderr).to_lowercase();
    assert!(text.contains("port 80"), "{output:?}");
}

#[test]
fn only_the_name_of_the_program_is_shown() {
    let port = free_port();
    let server = Server::start([port]);
    // This is one of its arguments. It could be a password, too.
    let argument = "common::server";

    let output = killport(format!("--dry-run {port}"));
    assert!(output.stdout.contains(&server.service()), "{output:?}");
    assert!(!format!("{output:?}").contains(argument), "{output:?}");

    // This is a detail that nobody expects.
    let output = killport(format!("--dry-run --verbose {port}"));
    assert!(!format!("{output:?}").contains(argument), "{output:?}");

    let output = killport(format!("--dry-run -vv {port}"));
    let start = format!("DEBUG: PID {} is '", server.pid());
    assert!(output.stderr.contains(&start), "{output:?}");
    assert!(output.stderr.contains(argument), "{output:?}");
}

#[test]
fn names_can_be_long_and_foreign() {
    // macOS cuts this one in the middle of a character.
    let name = "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{958b}\u{767a}\u{30b5}\u{30fc}\u{30d0}\u{30fc}";
    let file_name = format!("{name}{name}{}", std::env::consts::EXE_SUFFIX);
    let port = free_port();
    let _server = Server::with_options(ServerOptions {
        sockets: &[format!("tcp 127.0.0.1:{port}")],
        name: Some(&file_name),
        ..Default::default()
    });
    let output = killport(port);
    let start = format!("Successfully killed process '{name}");
    assert!(output.stdout.starts_with(&start), "{output:?}");
    if !cfg!(target_os = "macos") {
        assert!(output.stdout.contains(&file_name), "{output:?}");
    }
    assert_eq!(output.code, Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn programs_can_be_updated() {
    // The new version replaces the file of the one that is still running.
    let port = free_port();
    let server = Server::with_options(ServerOptions {
        sockets: &[format!("tcp 127.0.0.1:{port}")],
        name: Some("app"),
        ..Default::default()
    });
    server.delete_program();
    let expected = format!(
        "Successfully killed process 'app' (PID {}) listening on port {port}\n",
        server.pid()
    );
    killport(port).assert(0, &expected, "");
}

#[cfg(target_os = "linux")]
#[test]
fn the_main_thread_can_be_gone() {
    let port = free_port();
    let mut server = Server::with_behavior("ends its main thread", [port]);
    // The system has only kept the start of its name.
    let name: String = server.name().chars().take(15).collect();
    let expected = format!(
        "Successfully killed process '{name}' (PID {}) listening on port {port}\n",
        server.pid()
    );
    assert!(server.is_running());
    killport(port).assert(0, &expected, "");
    assert!(!server.is_running());
}

#[cfg(windows)]
#[test]
fn another_process_can_have_the_socket() {
    let port = free_port();
    let mut server = Server::with_behavior("shares its socket", [port]);
    let killed = format!(
        "Successfully killed {} listening on port {port}\n",
        server.service()
    );
    let expected = format!(
        "Port {port}: In use by an unknown process. The one that opened the port has ended, but \
         it has probably started another one that still uses it: '{}' (PID ",
        server.name()
    );
    let mut advice = String::new();
    for stdout in [killed.as_str(), ""] {
        let output = killport(port);
        assert!(output.stderr.starts_with(&expected), "{output:?}");
        // There is only one that it can be.
        assert!(!output.stderr.contains(" or '"), "{output:?}");
        assert_eq!((output.code, output.stdout.as_str()), (Some(1), stdout));
        assert!(!server.is_running());
        advice = output.stderr.split('\'').nth(3).unwrap().to_string();
    }

    // The advice has to be right.
    assert!(advice.starts_with("taskkill "), "{advice}");
    let output = output_of(Command::new("cmd").arg("/c").args(advice.split(' ')));
    assert_eq!(output.code, Some(0), "{output:?}");
    killport(port).assert(2, &format!("No service found using port {port}\n"), "");
}

#[test]
fn clients_are_left_alone() {
    // These sockets belong to the test itself, so killport must not kill anything here.
    let server = open(|| TcpListener::bind("127.0.0.1:0").unwrap());
    let client = open(|| TcpStream::connect(server.local_addr().unwrap()).unwrap());
    let udp_port = free_port();
    let udp_server = open(|| UdpSocket::bind(("127.0.0.1", udp_port)).unwrap());
    let udp_client = open(|| UdpSocket::bind("127.0.0.1:0").unwrap());
    let udp_address = udp_server.local_addr().unwrap();
    udp_client.connect(udp_address).unwrap();

    // The system has picked these ports for the connections.
    let client_ports = [
        client.local_addr().unwrap().port(),
        udp_client.local_addr().unwrap().port(),
    ];
    for port in client_ports {
        let expected = format!("No process found using port {port}\n");
        killport(format!("{port} --mode process --dry-run")).assert(2, &expected, "");
    }

    // A server is a server, even if it has a connection.
    for port in [
        server.local_addr().unwrap().port(),
        udp_server.local_addr().unwrap().port(),
    ] {
        let output = killport(format!("{port} --mode process --dry-run"));
        assert_eq!(output.code, Some(0), "{output:?}");
    }
}

// ─── Signals and waiting ─────────────────────────────────────────────────────

#[test]
fn signals_can_be_chosen() {
    let mut signals = vec!["sigkill", "KILL", "9", "SIGTERM", "term", "15", "SIGINT"];
    if cfg!(unix) {
        // This isn't meant to end a program, but it does if the program isn't prepared.
        signals.push("SIGHUP");
    }
    for signal in signals {
        let port = free_port();
        let mut server = Server::start([port]);
        let expected = format!(
            "Successfully killed {} listening on port {port}\n",
            server.service()
        );
        killport(format!("{port} --signal {signal}")).assert(0, &expected, "");
        assert!(!server.is_running(), "{signal}");
    }
}

/// Returns a signal that this system can't send. Windows can only end a program.
fn missing_signal() -> &'static str {
    match std::env::consts::OS {
        "windows" => "SIGHUP",
        "macos" => "SIGPWR",
        _ => "SIGINFO",
    }
}

#[test]
fn not_every_system_has_every_signal() {
    let missing = missing_signal();
    let port = free_port();
    let mut server = Server::start([port]);
    let expected = format!(
        "Port {port}: Failed to kill {}: this system can't send {missing} to a process\n",
        server.service()
    );
    for option in ["--dry-run", ""] {
        killport(format!("{port} --signal {missing} {option}")).assert(1, "", &expected);
    }
    assert!(server.is_running());
}

#[cfg(unix)]
#[test]
fn killport_waits_for_slow_programs() {
    let port = free_port();
    let mut server = Server::with_behavior("exits a second after SIGTERM", [port]);
    let expected = format!(
        "Successfully killed {} listening on port {port}\n",
        server.service()
    );
    killport(format!("{port} --signal SIGTERM")).assert(0, &expected, "");
    assert!(!server.is_running());
}

#[cfg(unix)]
#[test]
fn graceful_ends_what_ignores_the_signal() {
    let port = free_port();
    let mut server = Server::with_behavior("ignores SIGTERM", [port]);
    let service = server.service();

    let expected = format!(
        "Port {port}: Failed to kill {service}: it's still running 0.5 seconds after it got a \
         SIGTERM. Use --graceful to kill it then, or --timeout to wait longer\n"
    );
    killport(format!("{port} --signal SIGTERM --timeout 0.5")).assert(1, "", &expected);
    assert!(server.is_running());

    // Without waiting for it, killport doesn't know whether that worked.
    for (option, result) in [("--dry-run", "Would send"), ("", "Sent")] {
        let expected = format!("{result} SIGTERM to {service} listening on port {port}\n");
        let output = killport(format!("{port} --signal SIGTERM --timeout 0 {option}"));
        output.assert(0, &expected, "");
        assert!(server.is_running());
    }

    let expected = format!("Successfully killed {service} listening on port {port}\n");
    killport(format!("{port} --graceful --timeout 0.5")).assert(0, &expected, "");
    assert!(!server.is_running());
}

#[cfg(unix)]
#[test]
fn a_program_can_close_its_port_first() {
    let port = free_port();
    let mut server = Server::with_behavior("only closes its ports on SIGTERM", [port]);
    let expected = format!(
        "Stopped {} from listening on port {port}, but it's still running\n",
        server.service()
    );
    killport(format!("{port} --signal SIGTERM --timeout 0.5")).assert(0, &expected, "");
    assert!(server.is_running());
}

#[cfg(unix)]
#[test]
fn some_signals_do_not_end_a_program() {
    let port = free_port();
    let mut server = Server::with_behavior("reloads on SIGHUP", [port]);
    let service = server.service();
    let expected = format!("Would send SIGHUP to {service} listening on port {port}\n");
    killport(format!("{port} --signal SIGHUP --dry-run")).assert(0, &expected, "");
    let expected = format!("Sent SIGHUP to {service} listening on port {port}\n");
    killport(format!("{port} --signal SIGHUP")).assert(0, &expected, "");
    assert!(server.is_running());
}

#[cfg(unix)]
#[test]
fn a_program_that_comes_back_is_an_error() {
    let port = free_port();
    let server = Server::with_behavior("starts another one on SIGTERM", [port]);
    let output = killport(format!("{port} --signal SIGTERM"));
    let killed = format!(
        "Successfully killed {} listening on port {port}\n",
        server.service()
    );
    assert_eq!(output.stdout, killed);
    let start = format!("Port {port}: In use by process '{}' (PID ", server.name());
    let end = ") now. Try again, or stop what starts it whenever it ends\n";
    assert!(output.stderr.starts_with(&start), "{output:?}");
    assert!(output.stderr.ends_with(end), "{output:?}");
    assert_eq!(output.code, Some(1));
}

// ─── Processes that can't be killed ──────────────────────────────────────────
// permissions.rs has more of these. They need sudo.

#[cfg(target_os = "linux")]
#[test]
fn a_hidden_process_is_an_error() {
    let me = nix::unistd::geteuid();
    if me.is_root() {
        eprintln!("skipping: nothing can be hidden from root");
        return;
    }
    let port = free_port();
    let mut server = Server::with_behavior("hides its sockets", [port]);
    // Containers can have users without a name.
    let user = nix::unistd::User::from_uid(me).unwrap();
    let user = user.map_or(me.to_string(), |user| user.name);
    let expected = format!(
        "Port {port}: In use by a process of user '{user}'. Try again with {}\n",
        common::sudo()
    );
    for option in ["--mode=auto", "--mode=process", "--dry-run", "--no-fail"] {
        killport(format!("{port} {option}")).assert(1, "", &expected);
    }
    assert!(server.is_running());

    let list = killport(format!("--list {port}"));
    let name = format!("(a process of user '{user}')");
    assert!(list.stdout.contains(&name), "{list:?}");
    assert_eq!(list.code, Some(0));
}

#[cfg(unix)]
#[test]
fn container_runtimes_are_protected() {
    let lima = "ssh: /home/me/.lima/default/ssh.sock [mux]";
    for (name, title) in [
        // Lima, which Colima uses, can forward all ports with a single SSH connection. On
        // Linux, killport recognizes it by its title. On macOS, it's the socket that controls
        // it.
        ("ssh", lima),
        // Podman 3 starts itself again to forward a port. It's only available on Linux.
        ("podman", "containers-rootlessport"),
    ] {
        if name == "podman" && cfg!(not(target_os = "linux")) {
            continue;
        }
        let port = free_port();
        let mut server = Server::with_options(ServerOptions {
            sockets: &[format!("tcp 127.0.0.1:{port}")],
            behavior: "has an ssh.sock",
            name: Some(name),
            title: Some(title),
            ..Default::default()
        });
        let service = server.service();
        let expected = format!(
            "Port {port}: In use by {service}, which containers or virtual machines depend on. \
             Stop those instead, or use --mode process to kill it anyway\n"
        );
        killport(port).assert(1, "", &expected);
        assert!(server.is_running());

        let expected = format!("Successfully killed {service} listening on port {port}\n");
        killport(format!("{port} --mode process")).assert(0, &expected, "");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_sandbox_can_hide_the_ports_of_others() {
    let in_sandbox = |program: &str| {
        let profile = "(version 1) (allow default) (deny sysctl-read \
                       (sysctl-name \"net.inet.tcp.pcblist64\" \"net.inet.udp.pcblist64\"))";
        let mut command = Command::new("sandbox-exec");
        command.args(["-p", profile, program]);
        command
    };
    if output_of(&mut in_sandbox("true")).code != Some(0) {
        eprintln!("skipping: the tests already run in a sandbox");
        return;
    }
    let port = free_port();
    let server = Server::start([port]);
    let mut command = in_sandbox(env!("CARGO_BIN_EXE_killport"));
    let output = output_of(command.arg(port.to_string()));
    let expected = format!(
        "Successfully killed {} listening on port {port}\n",
        server.service()
    );
    let warning =
        "The ports of other users were not checked: Operation not permitted (os error 1)\n";
    output.assert(0, &expected, warning);
}

#[cfg(windows)]
#[test]
fn windows_itself_is_protected() {
    use std::process::Stdio;
    use std::time::Instant;

    // This uses the web server that is a part of Windows. IIS works the same way.
    let port = free_port();
    let script = format!(
        "$server = New-Object System.Net.HttpListener; \
         $server.Prefixes.Add('http://localhost:{port}/'); \
         $server.Start(); 'ready'; [Console]::In.ReadToEnd()"
    );
    let mut powershell = Command::new("powershell");
    powershell.args(["-NoProfile", "-Command", &script]);
    powershell.stdin(Stdio::piped()).stdout(Stdio::null());
    let mut server = powershell.spawn().unwrap();
    let started = Instant::now();
    while TcpStream::connect(("localhost", port)).is_err() {
        assert!(
            started.elapsed().as_secs() < 60,
            "The web server didn't start"
        );
    }

    let output = killport(port);
    let _ = server.kill();
    let _ = server.wait();
    let expected = format!(
        "Port {port}: In use by process 'System' (PID 4), which is a part of Windows. \
         If it's a website, stop it in IIS or in the program that runs it\n"
    );
    output.assert(1, "", &expected);
}

// ─── Output ──────────────────────────────────────────────────────────────────

/// Runs killport with `--json`, and parses the output.
fn json_of(arguments: String) -> (Option<i32>, Value, String) {
    let output = killport(format!("--json {arguments}"));
    let value = serde_json::from_str(&output.stdout).unwrap();
    (output.code, value, output.stderr)
}

#[test]
fn results_can_be_json() {
    let port = free_port();
    let server = Server::start([port]);
    let entry = |status| {
        json!([{
            "port": port,
            "protocols": ["tcp"],
            "type": "process",
            "name": server.name(),
            "pid": server.pid(),
            "status": status,
            "error": null,
        }])
    };
    let mut options = vec![("--list", "listening"), ("--dry-run", "would_kill")];
    if cfg!(unix) {
        options.push(("--dry-run --signal SIGHUP", "would_signal"));
    }
    options.push(("--graceful", "killed"));
    for (option, status) in options {
        let result = json_of(format!("{port} {option}"));
        assert_eq!(result, (Some(0), entry(status), String::new()), "{option}");
    }
    let nothing = json_of(format!("{port}"));
    assert_eq!(nothing, (Some(2), json!([]), String::new()));
}

#[cfg(unix)]
#[test]
fn json_has_the_errors() {
    let port = free_port();
    let server = Server::with_behavior("ignores SIGTERM", [port]);
    let (code, value, stderr) = json_of(format!("{port} --signal TERM --timeout 0.1"));
    let error = format!(
        "Failed to kill {}: it's still running 0.1 seconds after it got a SIGTERM. \
         Use --graceful to kill it then, or --timeout to wait longer",
        server.service()
    );
    assert_eq!(value[0]["status"], "failed");
    assert_eq!(value[0]["error"], error);
    assert_eq!(stderr, "");
    assert_eq!(code, Some(1));
}

#[test]
fn everything_can_be_listed() {
    let ports = [free_port(), free_port()];
    let server = Server::start(ports);
    let list = killport("--list");
    let pid = server.pid().to_string();
    let lines = list.stdout.lines().filter(|line| line.contains(&pid));
    let mut found: Vec<u16> = lines
        .map(|line| line[..5].trim().parse().unwrap())
        .collect();
    found.retain(|port| ports.contains(port));
    let mut ports = ports.to_vec();
    ports.sort_unstable();
    assert_eq!(found, ports, "{list:?}");
    assert_eq!(list.code, Some(0));
}

#[test]
fn unused_ports_are_not_in_the_list() {
    let port = free_port();
    let expected = format!("No service found using port {port}\n");
    killport(format!("--list {port}")).assert(2, "", &expected);
    killport(format!("--list {port} --no-fail --quiet")).assert(0, "", "");
}

#[test]
fn messages_can_be_hidden() {
    let port = free_port();
    let expected = format!("No service found using port {port}\n");
    killport(format!("{port} -qq --no-fail")).assert(0, &expected, "");
    let output = killport(format!("{port} -vvv --no-fail"));
    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, expected);

    // An error is important, so it takes both to hide it.
    let server = Server::start([port]);
    let signal = missing_signal();
    let expected = format!(
        "Port {port}: Failed to kill {}: this system can't send {signal} to a process\n",
        server.service()
    );
    for (option, stderr) in [("-q", expected.as_str()), ("-qq", "")] {
        killport(format!("{port} --signal {signal} {option}")).assert(1, "", stderr);
    }
}

#[cfg(unix)]
#[test]
fn names_can_not_control_the_terminal() {
    let port = free_port();
    let mut server = Server::with_options(ServerOptions {
        sockets: &[format!("tcp 127.0.0.1:{port}")],
        name: Some("\u{1b}[31mred"),
        ..Default::default()
    });
    let (_, list, _) = json_of(format!("--list {port}"));
    assert_eq!(list[0]["name"], server.name());

    let failing = format!("--signal {}", missing_signal());
    for option in ["--list", "--dry-run", &failing, "-v"] {
        let output = killport(format!("{port} {option}"));
        let text = output.stdout + &output.stderr;
        assert!(text.contains("\u{fffd}[31mred"), "{option}: {text:?}");
        assert!(!text.contains('\u{1b}'), "{option}: {text:?}");
    }
    assert!(!server.is_running());
}

/// Returns a pipe that nobody reads from anymore. The one to a program like `head` can get
/// like that at any time.
fn closed_pipe() -> PipeWriter {
    let (_, writer) = open(|| std::io::pipe().unwrap());
    writer
}

#[test]
fn nobody_has_to_read_the_results() {
    let run = |arguments: String| {
        killport_with(arguments, |command| {
            command.stdout(closed_pipe());
        })
    };
    let port = free_port();
    for option in ["--list", "--list --json", "--dry-run", "", "--help"] {
        let _server = Server::start([port]);
        run(format!("{port} {option}")).assert(0, "", "");
    }

    // The first message can't be shown, but the error can.
    let server = Server::start([port]);
    let unused = free_port();
    let signal = missing_signal();
    let expected = format!(
        "Port {port}: Failed to kill {}: this system can't send {signal} to a process\n",
        server.service()
    );
    run(format!("{unused} {port} --signal {signal}")).assert(1, "", &expected);
}

#[test]
fn nobody_has_to_read_the_messages() {
    let port = free_ports(5);
    let ports = [port, port + 1, port + 2, port + 3, port + 4];
    let mut servers = ports.map(|port| Server::start([port]));
    let output = killport_with(format!("{port}-{} -vvv", port + 4), |command| {
        command.stderr(closed_pipe());
    });
    // None of them may be left because of that.
    assert!(!servers.iter_mut().any(Server::is_running));
    assert_eq!(output.stdout.lines().count(), 5, "{output:?}");
    assert_eq!(output.code, Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn printing_can_fail() {
    let port = free_port();
    for option in ["--json", "--list", "--no-fail"] {
        let _server = Server::start([port]);
        let output = killport_with(format!("{port} {option}"), |command| {
            // This behaves like a disk that is full.
            command.stdout(std::fs::File::create("/dev/full").unwrap());
        });
        let start = "Can't print the results: ";
        assert!(output.stderr.starts_with(start), "{option}: {output:?}");
        assert_eq!(output.code, Some(1), "{option}");
    }
}

// ─── Mistakes ────────────────────────────────────────────────────────────────

#[test]
fn mistakes_are_not_the_same_as_nothing_found() {
    // An exit code of 2 would mean that nothing uses the port.
    for arguments in [
        "",
        "0",
        "65536",
        "1-65535",
        "no-such-service",
        "--no-fail abc",
        "80 --signal NOPE",
        "80 --signal 10",
        "80 --graceful --timeout 0",
        "80 --unknown-option",
    ] {
        // If one of these is accepted by mistake, it shouldn't kill anything.
        let output = killport(format!("{arguments} --dry-run"));
        assert_eq!(output.code, Some(1), "{arguments}");
        assert_eq!(output.stdout, "", "{arguments}");
        assert!(output.stderr.starts_with("error: "), "{output:?}");
    }
}

#[test]
fn large_ranges_can_only_be_listed() {
    let port = free_port();
    let server = Server::start([port]);
    let list = killport("--list 1-65535");
    assert!(list.stdout.contains(&server.pid().to_string()), "{list:?}");
    assert_eq!(list.code, Some(0));

    // Other programs can use some of these ports, so there can be other lines and errors, too.
    let output = killport(format!("--dry-run {port}-{}", port + 1023));
    let expected = format!("Would kill {} listening on port {port}\n", server.service());
    assert!(output.stdout.contains(&expected), "{output:?}");

    let range = format!("{port}-{}", port + 1024);
    let output = killport(format!("--dry-run {range}"));
    let start = format!(
        "error: {range} are too many ports to kill something on all of them. The limit is 1024.\n"
    );
    assert!(output.stderr.starts_with(&start), "{output:?}");
    assert_eq!((output.code, output.stdout.as_str()), (Some(1), ""));
}

#[test]
fn help_is_not_a_mistake() {
    for option in ["--help", "-h", "--version", "-V"] {
        let output = killport(option);
        assert_eq!(output.code, Some(0));
        assert!(output.stdout.contains("killport"), "{output:?}");
        assert_eq!(output.stderr, "");
    }
}
