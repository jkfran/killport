#![allow(dead_code)]

use std::io::ErrorKind;
use std::net::{TcpListener, UdpSocket};
use std::ops::{Deref, DerefMut};
use std::process::{Child, Command as SystemCommand};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{fs, fs::File, io::Write, path::Path, path::PathBuf, thread};

/// Makes sure that no program is started while a port is being opened.
///
/// On macOS, that program could inherit the port, because a socket can't be opened
/// and protected against this in one step. killport would then kill the mock process
/// of another test.
fn lock_ports() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts a program for a test.
fn spawn(command: &mut SystemCommand) -> Child {
    // The background jobs of a shell ignore SIGINT, and so do the programs they start.
    #[cfg(unix)]
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, || {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let _lock = lock_ports();
    command
        .spawn()
        .unwrap_or_else(|e| panic!("Failed to start {:?}: {}", command, e))
}

/// Returns a port that is free for both TCP and UDP.
///
/// killport matches either protocol, so handing out a port that another
/// program holds over UDP would get that program killed.
pub fn get_available_port() -> u16 {
    loop {
        let lock = lock_ports();
        let listener = TcpListener::bind("127.0.0.1:0").expect("Failed to bind to port 0");
        let port = listener.local_addr().unwrap().port();
        if udp_port_in_use("0.0.0.0", port) || udp_port_in_use("::", port) {
            continue;
        }
        drop(listener);
        drop(lock);
        // Small delay to ensure the OS releases the port
        thread::sleep(Duration::from_millis(50));
        return port;
    }
}

/// Other bind errors (such as IPv6 being disabled) don't mean the port is taken.
fn udp_port_in_use(address: &str, port: u16) -> bool {
    matches!(UdpSocket::bind((address, port)), Err(e) if e.kind() == ErrorKind::AddrInUse)
}

/// Polls until a TCP connection can be established on the given port, or times out.
pub fn wait_for_tcp_port(port: u16, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if std::net::TcpStream::connect(format!("127.0.0.1:{}", port)).is_ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

/// Checks if a process with the given PID is still alive.
#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    use std::process::Command;
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid)])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

/// Compiles a mock Rust source file and returns the path of the binary.
fn compile(tempdir_path: &Path, source: &str, binary_name: &str) -> PathBuf {
    let source_path = tempdir_path.join(format!("{}.rs", binary_name));
    let mut file = File::create(&source_path).expect("Failed to create source file");
    file.write_all(source.as_bytes())
        .expect("Failed to write source code");

    let status = spawn(SystemCommand::new("rustc").args([
        source_path.to_str().unwrap(),
        "--out-dir",
        tempdir_path.to_str().unwrap(),
    ]))
    .wait()
    .unwrap();

    assert!(status.success(), "Compilation of mock process failed");

    tempdir_path.join(binary_name)
}

/// Compiles a mock Rust source file and spawns it as a child process.
fn compile_and_spawn(tempdir_path: &Path, source: &str, binary_name: &str) -> Child {
    let binary = compile(tempdir_path, source, binary_name);
    spawn(&mut SystemCommand::new(binary))
}

/// A program that listens on several ports. `BEHAVIOR` is what makes it special.
const LISTENER: &str = r#"
    #![allow(unused)]
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::{thread, time::Duration};

    static SIGNALED: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_: i32) {
        SIGNALED.store(true, SeqCst);
    }

    #[cfg(unix)]
    extern "C" {
        fn signal(number: i32, handler: usize) -> usize;
    }

    #[cfg(target_os = "linux")]
    extern "C" {
        fn prctl(option: i32, value: usize) -> i32;
    }

    fn main() {
        // The test goes on once the ports are open, so everything else comes first.
        #[cfg(unix)]
        match "BEHAVIOR" {
            "ignores SIGTERM" => unsafe { signal(15, 1); },
            "exits a second after SIGTERM" | "only stops listening on SIGTERM" => unsafe {
                signal(15, on_signal as *const () as usize);
            },
            "reloads on SIGHUP" => unsafe { signal(1, on_signal as *const () as usize); },
            // It has the same name as the control socket of an SSH connection in Lima.
            "has an ssh.sock" => {
                let path = std::env::current_exe().unwrap();
                let path = path.with_file_name("ssh.sock.1234567890123456");
                std::mem::forget(std::os::unix::net::UnixListener::bind(path).unwrap());
            }
            // PR_SET_DUMPABLE: only root can see its open files and sockets now.
            #[cfg(target_os = "linux")]
            "hides its sockets" => unsafe { prctl(4, 0); },
            _ => {}
        }

        let ports: &[u16] = &[PORTS];
        let mut listeners: Vec<_> = ports
            .iter()
            .map(|port| TcpListener::bind(("127.0.0.1", *port)).expect("Failed to bind"))
            .collect();

        loop {
            thread::sleep(Duration::from_millis(10));
            if SIGNALED.load(SeqCst) {
                match "BEHAVIOR" {
                    "exits a second after SIGTERM" => {
                        thread::sleep(Duration::from_secs(1));
                        return;
                    }
                    "only stops listening on SIGTERM" => listeners.clear(),
                    _ => {}
                }
            }
        }
    }
"#;

/// Compiles a mock process that listens on all of the given TCP ports (IPv4).
///
/// See `LISTENER` for what `behavior` can be.
pub fn compile_listener(tempdir_path: &Path, ports: &[u16], behavior: &str) -> PathBuf {
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    let source = LISTENER
        .replace("BEHAVIOR", behavior)
        .replace("PORTS", &ports.join(", "));
    compile(tempdir_path, &source, "mock_process")
}

/// Creates Docker settings whose current context points to `host`, or doesn't exist.
///
/// Returns the folder for the `DOCKER_CONFIG` environment variable.
pub fn create_docker_config(tempdir_path: &Path, name: &str, host: Option<&str>) -> PathBuf {
    let config = tempdir_path.join(name);
    let context = config.join("contexts").join("meta").join(name);
    fs::create_dir_all(&context).unwrap();
    fs::write(
        config.join("config.json"),
        format!(r#"{{"currentContext": "{name}"}}"#),
    )
    .unwrap();
    if let Some(host) = host {
        fs::write(
            context.join("meta.json"),
            format!(r#"{{"Name": "{name}", "Endpoints": {{"docker": {{"Host": "{host}"}}}}}}"#),
        )
        .unwrap();
    }
    config
}

/// A mock process that doesn't outlive its test, even if the test fails.
pub struct MockProcess(pub Child);

impl Deref for MockProcess {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for MockProcess {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for MockProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts a mock process that listens on all of the given TCP ports (IPv4).
///
/// See `LISTENER` for what `behavior` can be.
pub fn start_listener(tempdir_path: &Path, ports: &[u16], behavior: &str) -> MockProcess {
    let binary = compile_listener(tempdir_path, ports, behavior);
    start(&mut SystemCommand::new(binary), ports)
}

/// Starts a program, and waits until it listens on all of the given TCP ports (IPv4).
pub fn start(command: &mut SystemCommand, ports: &[u16]) -> MockProcess {
    let child = MockProcess(spawn(command));
    for port in ports {
        assert!(
            wait_for_tcp_port(*port, Duration::from_secs(5)),
            "TCP listener did not start on port {} within timeout",
            port
        );
    }
    child
}

/// Generates and starts a mock Rust application that listens on a given TCP port (IPv4).
pub fn start_listener_process(tempdir_path: &Path, port: u16) -> Child {
    start_tcp_listener(tempdir_path, port)
}

/// Generates and starts a mock Rust application that listens on a given TCP port (IPv4).
pub fn start_tcp_listener(tempdir_path: &Path, port: u16) -> Child {
    let code = format!(
        r#"
        use std::net::TcpListener;
        use std::time::Duration;
        use std::thread;

        fn main() {{
            let mut listener = None;
            for _ in 0..5 {{
                match TcpListener::bind("127.0.0.1:{}") {{
                    Ok(l) => {{
                        listener = Some(l);
                        break;
                    }},
                    Err(_) => thread::sleep(Duration::from_millis(500)),
                }}
            }}
            let listener = listener.expect("Failed to bind to port after several attempts");
            println!("Listening on port {}");
            loop {{ let _ = listener.accept(); }}
        }}
    "#,
        port, port
    );

    let child = compile_and_spawn(tempdir_path, &code, "mock_process");
    assert!(
        wait_for_tcp_port(port, Duration::from_secs(5)),
        "TCP listener did not start on port {} within timeout",
        port
    );
    child
}

/// Generates and starts a mock Rust application that listens on a given TCP port (IPv6).
pub fn start_tcp6_listener(tempdir_path: &Path, port: u16) -> Child {
    let code = format!(
        r#"
        use std::net::TcpListener;
        use std::time::Duration;
        use std::thread;

        fn main() {{
            let mut listener = None;
            for _ in 0..5 {{
                match TcpListener::bind("[::1]:{}") {{
                    Ok(l) => {{
                        listener = Some(l);
                        break;
                    }},
                    Err(_) => thread::sleep(Duration::from_millis(500)),
                }}
            }}
            let listener = listener.expect("Failed to bind to port after several attempts");
            println!("Listening on port {}");
            loop {{ let _ = listener.accept(); }}
        }}
    "#,
        port, port
    );

    let child = compile_and_spawn(tempdir_path, &code, "mock_process");
    // Wait a bit for the IPv6 listener to bind
    thread::sleep(Duration::from_secs(1));
    child
}

/// Generates and starts a mock Rust application that listens on a given UDP port (IPv4).
pub fn start_udp_listener(tempdir_path: &Path, port: u16) -> Child {
    let code = format!(
        r#"
        use std::net::UdpSocket;

        fn main() {{
            let socket = UdpSocket::bind("127.0.0.1:{}").expect("Failed to bind UDP socket");
            println!("Listening on UDP port {}");
            let mut buf = [0u8; 1024];
            loop {{ let _ = socket.recv_from(&mut buf); }}
        }}
    "#,
        port, port
    );

    let child = compile_and_spawn(tempdir_path, &code, "mock_process");
    // Wait for the UDP socket to bind
    thread::sleep(Duration::from_secs(1));
    child
}

/// Generates and starts a mock Rust application that listens on a given UDP port (IPv6).
pub fn start_udp6_listener(tempdir_path: &Path, port: u16) -> Child {
    let code = format!(
        r#"
        use std::net::UdpSocket;

        fn main() {{
            let socket = UdpSocket::bind("[::1]:{}").expect("Failed to bind UDP socket");
            println!("Listening on UDP port {}");
            let mut buf = [0u8; 1024];
            loop {{ let _ = socket.recv_from(&mut buf); }}
        }}
    "#,
        port, port
    );

    let child = compile_and_spawn(tempdir_path, &code, "mock_process");
    // Wait for the UDP socket to bind
    thread::sleep(Duration::from_secs(1));
    child
}
