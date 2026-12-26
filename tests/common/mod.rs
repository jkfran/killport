//! What the tests have in common.
#![allow(dead_code)] // No test uses everything.

use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Read};
use std::net::{TcpListener, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

/// What killport has printed, and its exit code.
#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    #[track_caller]
    pub fn assert(&self, code: i32, stdout: &str, stderr: &str) {
        assert_eq!(self.stderr, stderr);
        assert_eq!(self.stdout, stdout);
        assert_eq!(self.code, Some(code));
    }
}

/// Runs killport with these arguments, which are separated by spaces.
pub fn killport(arguments: impl ToString) -> Output {
    killport_with(arguments, |_| {})
}

/// Runs killport, after changing how it's started.
pub fn killport_with(arguments: impl ToString, change: impl FnOnce(&mut Command)) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_killport"));
    command.args(arguments.to_string().split_whitespace());
    // Some settings turn on colors even if the output isn't shown in a terminal.
    command.env("NO_COLOR", "1");
    change(read_output(&mut command));
    wait_for(&mut command)
}

/// Runs a program.
pub fn output_of(command: &mut Command) -> Output {
    wait_for(read_output(command))
}

fn read_output(command: &mut Command) -> &mut Command {
    let command = command.stdin(Stdio::null());
    command.stdout(Stdio::piped()).stderr(Stdio::piped())
}

fn wait_for(command: &mut Command) -> Output {
    let output = spawn(command).wait_with_output().unwrap();
    Output {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Opens sockets while no other test starts a program. `sockets` can't start one either, so it
/// can't call [`free_port`].
///
/// On macOS, that program could inherit the socket, because it takes two steps to open one
/// that can't be inherited. The program would then use the port, too.
pub fn open<T>(sockets: impl FnOnce() -> T) -> T {
    let _lock = lock();
    sockets()
}

fn spawn(command: &mut Command) -> Child {
    let _lock = lock();
    let child = command.spawn();
    child.unwrap_or_else(|e| panic!("Can't start {command:?}: {e}"))
}

fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How killport says that it needs the permissions of root.
#[cfg(unix)]
pub fn sudo() -> String {
    if cfg!(target_os = "linux") {
        // sudo wouldn't find it without the folder.
        let killport = std::fs::canonicalize(env!("CARGO_BIN_EXE_killport")).unwrap();
        let path = killport.display().to_string();
        // Characters that a shell could treat in a special way need quotes.
        if path
            .chars()
            .all(|c| c.is_alphanumeric() || "/._-+@".contains(c))
        {
            format!("sudo {path}")
        } else {
            format!("sudo '{}'", path.replace('\'', r"'\''"))
        }
    } else {
        "sudo".to_string()
    }
}

/// Returns a port that nothing uses, with any protocol or address.
///
/// The tests kill whatever uses it. That's why it's none of the ports that the system gives to
/// programs that don't ask for a specific one, such as browsers.
pub fn free_port() -> u16 {
    free_ports(1)
}

/// Returns the first of several consecutive ports that nothing uses.
pub fn free_ports(count: u16) -> u16 {
    static USED: AtomicU16 = AtomicU16::new(0);
    let start = std::process::id() as u16 % 1000 * 10;
    for _ in 0..10_000 {
        let port = 20_000 + (start + USED.fetch_add(count, Ordering::Relaxed)) % 10_000;
        if (port..port + count).all(|port| claim(port) && is_free(port)) {
            // Another program can use one of them with an address that wasn't tried.
            let list = killport(format!("--list --mode process {port}-{}", port + count - 1));
            match list.code {
                Some(2) => return port,
                Some(0) => {}
                _ => panic!("killport can't list ports: {list:?}"),
            }
        }
    }
    panic!("There are no free ports");
}

/// Makes sure that no other test program picks the same port. The sign for that is a socket on
/// another port, which stays open until this program ends. The system doesn't give that one to
/// programs either.
fn claim(port: u16) -> bool {
    let sign = open(|| UdpSocket::bind(("127.0.0.1", port - 10_000)));
    sign.map(std::mem::forget).is_ok()
}

/// An address of this computer that isn't 127.0.0.1. Two programs can use the same port if they
/// have different addresses.
pub const OTHER_ADDRESS: &str = if cfg!(target_os = "macos") {
    "[::1]"
} else {
    "127.0.0.2"
};

/// Whether this computer has IPv6. It's often turned off in containers.
pub fn has_ipv6() -> bool {
    open(|| UdpSocket::bind("[::1]:0").is_ok())
}

fn is_free(port: u16) -> bool {
    // Other errors just mean that IPv6 is turned off.
    let is_taken = |error: io::Error| {
        matches!(
            error.kind(),
            ErrorKind::AddrInUse | ErrorKind::PermissionDenied
        )
    };
    ["127.0.0.1", "0.0.0.0", "::1", "::"].iter().all(|address| {
        let tcp = open(|| TcpListener::bind((*address, port)).map(drop));
        let udp = open(|| UdpSocket::bind((*address, port)).map(drop));
        !tcp.is_err_and(is_taken) && !udp.is_err_and(is_taken)
    })
}

/// A program that listens on ports. It ends when it's dropped, and also if the test crashes.
///
/// It's a copy of the test program itself, so that there is no need to compile another one.
pub struct Server {
    child: Child,
    name: String,
    folder: Option<TempDir>,
}

/// How to start a [`Server`].
#[derive(Default)]
pub struct ServerOptions<'a> {
    /// The sockets, such as "tcp 127.0.0.1:3000".
    pub sockets: &'a [String],
    /// What is special about it. See [`server`].
    pub behavior: &'a str,
    /// The file name of the program.
    pub name: Option<&'a str>,
    /// The title that the program gives itself.
    pub title: Option<&'a str>,
    /// The program that starts it, such as sudo.
    pub with: &'a [&'a str],
}

impl Server {
    /// Starts a server on some TCP ports.
    pub fn start<const N: usize>(ports: [u16; N]) -> Self {
        Self::with_behavior("", ports)
    }

    /// Starts a server on some TCP ports. See [`server`] for what `behavior` can be.
    pub fn with_behavior<const N: usize>(behavior: &str, ports: [u16; N]) -> Self {
        Self::with_options(ServerOptions {
            sockets: &ports.map(|port| format!("tcp 127.0.0.1:{port}")),
            behavior,
            ..Default::default()
        })
    }

    pub fn with_options(options: ServerOptions) -> Self {
        let mut program = std::env::current_exe().unwrap();
        let mut folder = None;
        if let Some(name) = options.name {
            // Some systems don't run programs in the folder for temporary files.
            let new_folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
            let copy = new_folder.path().join(name);
            fs::copy(program, &copy).unwrap();
            program = copy;
            folder = Some(new_folder);
        }
        let name = program.file_name().unwrap().to_string_lossy().into_owned();

        let variables = [
            format!("SERVER_SOCKETS={}", options.sockets.join(",")),
            format!("SERVER_BEHAVIOR={}", options.behavior),
        ];
        let mut command = match options.with {
            [] => Command::new(&program),
            [with, arguments @ ..] => {
                // sudo doesn't pass on the variables of its own environment.
                let mut command = Command::new(with);
                command.args(arguments).arg("env").args(&variables);
                command.arg(&program);
                command
            }
        };
        #[cfg(unix)]
        if let Some(title) = options.title {
            std::os::unix::process::CommandExt::arg0(&mut command, title);
        }
        command
            .args(["common::server", "--exact", "--ignored", "--nocapture"])
            .envs(
                variables
                    .iter()
                    .filter_map(|variable| variable.split_once('=')),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // It gets its own console like this, which is another process.
        #[cfg(windows)]
        if options.behavior == "shares its socket" {
            let flags = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
            std::os::windows::process::CommandExt::creation_flags(&mut command, flags);
        }
        let mut child = spawn(&mut command);
        wait_until_ready(&mut child);
        Self {
            child,
            name,
            folder,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns what killport calls it.
    pub fn service(&self) -> String {
        format!("process '{}' (PID {})", self.name, self.pid())
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Deletes the program. This needs one that has got a name.
    pub fn delete_program(&self) {
        let folder = self.folder.as_ref().unwrap();
        fs::remove_file(folder.path().join(&self.name)).unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // It ends when this closes, which matters if it runs as another user.
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_until_ready(child: &mut Child) {
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let mut lines = stdout.lines().map(Result::unwrap);
    // The rest is what tests usually print.
    assert!(
        lines.any(|line| line.ends_with(READY)),
        "The server didn't start"
    );
}

const READY: &str = "The server is ready";

/// The program that [`Server`] starts.
#[test]
#[ignore = "this isn't a test, but a program that the tests start"]
fn server() {
    let Ok(sockets) = std::env::var("SERVER_SOCKETS") else {
        return;
    };
    thread::spawn(|| {
        // The test has ended.
        let _ = io::stdin().read_to_end(&mut vec![]);
        std::process::exit(0);
    });

    let behavior = std::env::var("SERVER_BEHAVIOR").unwrap();
    prepare(&behavior);
    let mut open: Vec<_> = match behavior.as_str() {
        "has got a socket" => vec![],
        _ => sockets.split(',').map(open_socket).collect(),
    };
    #[cfg(windows)]
    if behavior == "shares its socket" {
        share(open[0].downcast_ref().unwrap());
    }
    #[cfg(unix)]
    if behavior == "opens its ports as another user" {
        change_user(0);
    }
    #[cfg(target_os = "linux")]
    if behavior == "ends its main thread" {
        thread::spawn(end_main_thread);
        loop {
            thread::sleep(Duration::from_secs(1));
        }
    }
    println!("{READY}");

    while !GOT_SIGNAL.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(5));
    }
    match behavior.as_str() {
        "exits a second after SIGTERM" => thread::sleep(Duration::from_secs(1)),
        "only closes its ports on SIGTERM" => {
            open.clear();
            loop {
                thread::sleep(Duration::from_secs(1));
            }
        }
        "starts another one on SIGTERM" => {
            open.clear();
            start_another("");
        }
        "reloads on SIGHUP" => loop {
            thread::sleep(Duration::from_secs(1));
        },
        _ => {}
    }
    std::process::exit(0);
}

/// Starts this program again. It ends together with this one's test.
fn start_another(behavior: &str) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(std::env::args_os().skip(1));
    command.env("SERVER_BEHAVIOR", behavior);
    wait_until_ready(&mut spawn(command.stdout(Stdio::piped())));
}

/// Starts a program that gets the socket, too, as the development server of Flask does.
#[cfg(windows)]
fn share(socket: &TcpListener) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Foundation::{FALSE, HANDLE_FLAG_INHERIT, SetHandleInformation};

    let handle = socket.as_raw_socket() as windows_sys::Win32::Foundation::HANDLE;
    // SAFETY: the socket is open.
    let result = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    assert_ne!(result, FALSE);
    start_another("has got a socket");
}

static GOT_SIGNAL: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
fn prepare(behavior: &str) {
    use nix::libc::{SIG_DFL, SIG_IGN, SIGHUP, SIGINT, SIGTERM, c_int, signal};

    extern "C" fn on_signal(_: c_int) {
        GOT_SIGNAL.store(true, Ordering::SeqCst);
    }
    let handler = on_signal as extern "C" fn(c_int) as usize;
    // SAFETY: the handler only does what is allowed in one.
    unsafe {
        // Programs that a shell runs in the background, or with nohup, ignore some of them.
        for number in [SIGHUP, SIGINT, SIGTERM] {
            signal(number, SIG_DFL);
        }
        match behavior {
            "ignores SIGTERM" => signal(SIGTERM, SIG_IGN),
            "reloads on SIGHUP" => signal(SIGHUP, handler),
            _ if behavior.ends_with(" SIGTERM") => signal(SIGTERM, handler),
            _ => SIG_DFL,
        };
    }

    if behavior == "opens its ports as another user" {
        change_user(1_000_000);
    }
    if behavior == "has an ssh.sock" {
        // It has the same name as the one that controls an SSH connection of Lima. Its path
        // can't be long.
        let program = std::env::current_exe().unwrap();
        std::env::set_current_dir(program.parent().unwrap()).unwrap();
        let path = "./ssh.sock.1234567890123456";
        std::mem::forget(std::os::unix::net::UnixListener::bind(path).unwrap());
    }
    #[cfg(target_os = "linux")]
    if behavior == "hides its sockets" {
        // Only root can see them after this.
        // SAFETY: it only changes this setting.
        unsafe { nix::libc::prctl(nix::libc::PR_SET_DUMPABLE, 0) };
    }
}

/// Makes this program do things as another user. Only root can do this.
#[cfg(unix)]
fn change_user(uid: u32) {
    // SAFETY: it only changes this setting.
    assert_eq!(unsafe { nix::libc::seteuid(uid) }, 0);
}

#[cfg(windows)]
fn prepare(_behavior: &str) {}

/// Ends the main thread, but not the others. Programs can do that with `pthread_exit`.
#[cfg(target_os = "linux")]
fn end_main_thread() {
    use nix::libc::{SIGUSR1, SYS_exit, SYS_tgkill, c_int, getpid, signal, syscall};

    extern "C" fn end_thread(_: c_int) {
        // SAFETY: this only ends the thread that got the signal.
        unsafe { syscall(SYS_exit, 0) };
    }
    // SAFETY: the main thread has the ID of the process.
    unsafe {
        signal(SIGUSR1, end_thread as extern "C" fn(c_int) as usize);
        syscall(SYS_tgkill, getpid(), getpid(), SIGUSR1);
    }
    while !fs::read_to_string("/proc/self/stat")
        .unwrap()
        .contains(") Z ")
    {
        thread::sleep(Duration::from_millis(5));
    }
    println!("{READY}");
}

/// Opens a socket such as "tcp 127.0.0.1:3000". It's closed when the result is dropped.
fn open_socket(description: &str) -> Box<dyn std::any::Any> {
    match description.split_once(' ').unwrap() {
        ("tcp", address) => Box::new(TcpListener::bind(address).unwrap()),
        ("udp", address) => Box::new(UdpSocket::bind(address).unwrap()),
        _ => panic!("Unknown kind of socket: {description}"),
    }
}
