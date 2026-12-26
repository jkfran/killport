//! Finds sockets in `/proc/net`, and the processes that they belong to in `/proc/<pid>/fd`.

use super::unix::{Search, SystemSocket};
use super::{Process, Protocol, Role, Socket, role_of_program};
use nix::unistd::Uid;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Error, ErrorKind, Read, Result};
use std::path::PathBuf;

pub(super) use super::unix::{check_signal, signal};

/// The states of sockets in `/proc/net`.
const ESTABLISHED: u8 = 0x01;
const LISTEN: u8 = 0x0A;

/// Finds the sockets that listen on the wanted ports.
pub(super) fn find_sockets(is_wanted: &dyn Fn(u16) -> bool) -> Result<Vec<Socket>> {
    let sockets = list_sockets(is_wanted)?;
    if sockets.is_empty() {
        return Ok(vec![]);
    }
    check_process_ids()?;

    let mut search = Search::new(sockets.clone());
    let mut found = |process: &Process, ids: &[u64]| {
        for id in ids {
            search.found(*id, sockets[id].port, sockets[id].protocol, process);
        }
    };
    // Nothing is found for processes that exit in the meantime, or that this user isn't
    // allowed to look at.
    let wanted_ids = |pid| -> Vec<u64> {
        let ids = socket_ids(pid).filter(|id| sockets.contains_key(id));
        ids.collect()
    };
    let mut owners = HashMap::new();
    for pid in list_processes()? {
        if !wanted_ids(pid).is_empty()
            && let Some(process) = find_process(pid)
        {
            // It can have ended before this, and another process can have got its ID. So look
            // again, now that it's clear which one it is.
            let ids = wanted_ids(pid);
            found(&process, &ids);
            owners.insert(pid, ids);
        }
    }
    // In a container, root normally isn't allowed to look at the processes of other users.
    // Servers such as nginx have workers that run as another user, and use the same sockets.
    if Uid::effective().is_root() && !can_see_all_processes() {
        for pid in list_processes()? {
            if let Some(status) = Status::read(pid)
                && let Some(ids) = status.forked_from().and_then(|parent| owners.get(&parent))
                && is_out_of_sight(pid)
                && let Some(process) = find_process(pid)
                && process.started == status.started
            {
                found(&process, ids);
            }
        }
    }
    search.finish(|| list_sockets(is_wanted))
}

/// Lists the IDs of all processes.
fn list_processes() -> Result<impl Iterator<Item = u32>> {
    let entries = fs::read_dir("/proc")?.flatten();
    Ok(entries.filter_map(|entry| entry.file_name().to_str()?.parse().ok()))
}

/// Lists the sockets that listen on the wanted ports, with their inodes.
fn list_sockets(is_wanted: &dyn Fn(u16) -> bool) -> Result<HashMap<u64, SystemSocket>> {
    let mut sockets = HashMap::new();
    for (table, protocol) in [
        ("tcp", Protocol::Tcp),
        ("tcp6", Protocol::Tcp),
        ("udp", Protocol::Udp),
        ("udp6", Protocol::Udp),
    ] {
        let table = read_table(&format!("/proc/net/{table}"))?;
        let listening = table
            .lines()
            .filter_map(|line| parse_socket(line, protocol));
        sockets.extend(listening.filter(|(_, socket)| is_wanted(socket.port)));
    }
    Ok(sockets)
}

/// Reads a table in `/proc/net`.
fn read_table(path: &str) -> Result<String> {
    fs::read_to_string(path).or_else(|e| match e.kind() {
        // It doesn't exist if IPv6 is turned off.
        ErrorKind::NotFound if path.ends_with('6') => Ok(String::new()),
        kind => Err(Error::new(
            kind,
            format!("Can't find out which ports are in use, because of {path}: {e}"),
        )),
    })
}

/// Reads a line of a table in `/proc/net`. Returns the inode and the socket if it listens.
fn parse_socket(line: &str, protocol: Protocol) -> Option<(u64, SystemSocket)> {
    //   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid ...
    //    0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000 ...
    let fields: Vec<&str> = line.split_whitespace().collect();
    let [_, local, _, state, _, _, _, uid, _, inode, ..] = fields[..] else {
        return None;
    };
    let state = u8::from_str_radix(state, 16).ok()?;
    let is_listening = match protocol {
        Protocol::Tcp => state == LISTEN,
        // UDP has no state for that. Its sockets count as clients once they are connected.
        _ => state != ESTABLISHED,
    };
    let (_, port) = local.rsplit_once(':')?;
    let socket = SystemSocket {
        port: u16::from_str_radix(port, 16).ok()?,
        protocol,
        uid: uid.parse().ok()?,
    };
    is_listening.then_some((inode.parse().ok()?, socket))
}

/// Makes sure that a signal reaches the process that has an ID in `/proc`. Some sandboxes have
/// process IDs of their own, but show the `/proc` of the system around them.
fn check_process_ids() -> Result<()> {
    let own_id = fs::read_link("/proc/self")?;
    if own_id.to_str() != Some(&std::process::id().to_string()) {
        return Err(Error::other(
            "Can't find out which processes use the ports, because /proc has the process IDs of \
             another PID namespace",
        ));
    }
    Ok(())
}

/// Returns the inodes of the sockets that a process has open.
fn socket_ids(pid: u32) -> impl Iterator<Item = u64> {
    let list = |folder: String| -> Vec<PathBuf> {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect()
    };
    let mut files = list(format!("/proc/{pid}/fd"));
    if files.is_empty() {
        // That's normal for processes of other users. But it's also possible that the main
        // thread has exited, while others are still running.
        let threads = list(format!("/proc/{pid}/task")).into_iter();
        let mut files_of_threads = threads.map(|thread| list(format!("{}/fd", thread.display())));
        files = files_of_threads
            .find(|files| !files.is_empty())
            .unwrap_or_default();
    }
    files.into_iter().filter_map(|file| {
        // The links of sockets look like "socket:[12345]".
        let link = fs::read_link(file).ok()?;
        let id = link.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?;
        id.parse().ok()
    })
}

/// Whether this user isn't allowed to see which sockets the process has.
fn is_out_of_sight(pid: u32) -> bool {
    // The system asks for the same permission for all links in this folder.
    let link = fs::read_link(format!("/proc/{pid}/cwd"));
    link.is_err_and(|e| e.kind() == ErrorKind::PermissionDenied)
}

/// Whether this user can see which sockets the processes of all others have.
///
/// In a container, not even root can, unless the container has this capability.
pub(super) fn can_see_all_processes() -> bool {
    const CAP_SYS_PTRACE: u32 = 19;
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mask = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok());
    mask.is_some_and(|mask| mask & (1 << CAP_SYS_PTRACE) != 0)
}

/// Whether a process runs as this user, or in a container of this user.
pub(super) fn belongs_to(pid: u32, uid: u32) -> bool {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let mut lines = status.lines();
    let Some(users) = lines.find_map(|line| line.strip_prefix("Uid:")) else {
        // It's gone.
        return true;
    };
    // Rootless containers have a user namespace. There, the user is root, and all others stand
    // for numbers that nobody else uses.
    let map = |pid: &str| fs::read_to_string(format!("/proc/{pid}/uid_map")).unwrap_or_default();
    let namespace = map(&pid.to_string());
    users.split_whitespace().any(|user| user.parse() == Ok(uid))
        || (namespace != map("self") && is_mapped(&namespace, uid))
}

/// Whether a user is somebody else in a user namespace. `map` has one line for each range of
/// users: the first one inside of the namespace, the same one outside, and the number of users.
fn is_mapped(map: &str, uid: u32) -> bool {
    map.lines().any(|line| {
        let numbers = line.split_whitespace().map(str::parse);
        let numbers: Vec<u32> = numbers.map_while(|number| number.ok()).collect();
        let [inside, outside, count] = numbers[..] else {
            return false;
        };
        inside != outside && uid >= outside && uid - outside < count
    })
}

/// Returns details about a process, or `None` if it's gone.
pub(super) fn find_process(pid: u32) -> Option<Process> {
    let status = Status::read(pid)?;
    let program = fs::read_link(format!("/proc/{pid}/exe")).ok();
    let program = program.as_ref().and_then(|path| path.file_name());
    let name = match program.map(|name| name.to_string_lossy()) {
        // An update can replace the file of a program that is running.
        Some(name) => name.strip_suffix(" (deleted)").unwrap_or(&name).to_string(),
        None => status.name,
    };

    let title = || command_line(pid).unwrap_or_default();
    let is_forwarder = match name.as_str() {
        // Lima can forward all ports of a virtual machine with a single SSH connection. Its
        // title is "ssh: /home/me/.lima/default/ssh.sock [mux]".
        "ssh" => title().starts_with("ssh: ") && title().contains("/ssh.sock"),
        // Later versions of Podman have a program for that.
        "podman" => title().starts_with("containers-rootlessport"),
        _ => false,
    };
    let role = if is_forwarder {
        Role::ContainerRuntime
    } else {
        role_of_program(&name)
    };
    Some(Process {
        pid,
        name,
        started: status.started,
        role,
    })
}

/// Returns the command that a process was started with.
pub(crate) fn command_line(pid: u32) -> Option<String> {
    // A program can replace it with something that is larger than the memory.
    const LIMIT: u64 = 64 * 1024;
    let file = File::open(format!("/proc/{pid}/cmdline")).ok()?;
    let mut arguments = vec![];
    file.take(LIMIT).read_to_end(&mut arguments).ok()?;
    let arguments = String::from_utf8_lossy(&arguments);
    Some(arguments.trim_end_matches('\0').replace('\0', " "))
}

/// Whether the process is still running.
///
/// A process that has exited stays around as a zombie until its parent collects it, but its
/// files and sockets are closed. If it has other threads that are still running, they
/// aren't.
pub(super) fn is_running(process: &Process) -> bool {
    Status::read(process.pid).is_some_and(|status| {
        let has_exited = matches!(status.state, 'Z' | 'X') && status.threads <= 1;
        status.started == process.started && !has_exited
    })
}

/// The parts of `/proc/<pid>/stat` that killport needs.
#[derive(Debug, PartialEq, Eq)]
struct Status {
    /// The name of the main thread, which can be different from the one of the program.
    name: String,
    state: char,
    parent: u32,
    flags: u64,
    threads: u64,
    /// In clock ticks after the system was started.
    started: u64,
}

impl Status {
    fn read(pid: u32) -> Option<Self> {
        let text = fs::read(format!("/proc/{pid}/stat")).ok()?;
        Self::parse(&String::from_utf8_lossy(&text))
    }

    fn parse(text: &str) -> Option<Self> {
        // The name can contain anything, even spaces and parentheses.
        let (start, rest) = text.rsplit_once(')')?;
        let (_, name) = start.split_once('(')?;
        // The manual, proc_pid_stat(5), counts the PID and the name as fields 1 and 2.
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let field = |number: usize| fields.get(number - 3);
        Some(Self {
            name: name.to_string(),
            state: field(3)?.chars().next()?,
            parent: field(4)?.parse().ok()?,
            flags: field(9)?.parse().ok()?,
            threads: field(20)?.parse().ok()?,
            started: field(22)?.parse().ok()?,
        })
    }

    /// Returns the parent if this process is a copy of it, because it hasn't started another
    /// program since then. It has the same files and sockets then, unless it closed them.
    ///
    /// The main process of a container can't be killed from inside, and it would replace its
    /// workers. So they don't count.
    fn forked_from(&self) -> Option<u32> {
        const PF_FORKNOEXEC: u64 = 0x40;
        (self.flags & PF_FORKNOEXEC != 0 && self.parent > 1).then_some(self.parent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::unix::tests::wait_until;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    #[test]
    fn ipv6_can_be_turned_off() {
        assert_eq!(read_table("/proc/net/no-such-table6").unwrap(), "");
        let error = read_table("/proc/net/no-such-table").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        let message = "Can't find out which ports are in use, because of /proc/net/no-such-table";
        assert!(error.to_string().starts_with(message), "{error}");
    }

    #[test]
    fn listening_sockets_are_recognized() {
        let parse = |line: &str, protocol| {
            parse_socket(line, protocol).map(|(id, socket)| (id, socket.port, socket.uid))
        };
        let header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode";
        let listening = "   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345 1 0000000000000000 100 0 0 10 0";
        let client = "   1: 0100007F:1F90 0100007F:0050 01 00000000:00000000 00:00000000 00000000  1000        0 12346 1 0000000000000000 20 4 30 10 -1";
        let ipv6 = "   0: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 777 1 0000000000000000 100 0 0 10 0";
        assert_eq!(parse(header, Protocol::Tcp), None);
        assert_eq!(parse(listening, Protocol::Tcp), Some((12345, 8080, 1000)));
        assert_eq!(parse(client, Protocol::Tcp), None);
        assert_eq!(parse(ipv6, Protocol::Tcp), Some((777, 80, 0)));

        let udp = "  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000   107        0 1300 2 0000000000000000 0";
        let connected = "  101: 0100007F:14E9 0100007F:0035 01 00000000:00000000 00:00000000 00000000   107        0 1301 2 0000000000000000 0";
        assert_eq!(parse(udp, Protocol::Udp), Some((1300, 5353, 107)));
        assert_eq!(parse(connected, Protocol::Udp), None);
    }

    #[test]
    fn status_can_be_parsed() {
        let status = |name: &str| {
            format!("4242 ({name}) S 17 4242 4242 0 -1 4194560 1 0 0 0 7 3 0 0 20 0 11 0 98765 1 2")
        };
        for name in ["node", "a b", "x) R 1 (y", ""] {
            let expected = Status {
                name: name.to_string(),
                state: 'S',
                parent: 17,
                flags: 4194560,
                threads: 11,
                started: 98765,
            };
            assert_eq!(Status::parse(&status(name)), Some(expected));
        }
        assert_eq!(Status::parse(""), None);
        assert_eq!(Status::parse("4242 (node) S 1 4242"), None);
    }

    #[test]
    fn users_of_containers_are_recognized() {
        // This is what Podman sets up for the user with the ID 1000.
        let podman = "         0       1000          1\n         1     100000      65536\n";
        for uid in [1000, 100_000, 165_535] {
            assert!(is_mapped(podman, uid), "{uid}");
        }
        for uid in [0, 1, 999, 1001, 65_534, 99_999, 165_536, u32::MAX] {
            assert!(!is_mapped(podman, uid), "{uid}");
        }
        // The system itself, and services that systemd only lets see some users.
        for map in ["0 0 4294967295", "0 0 1\n107 107 1", "", "0 1000", "a b c"] {
            for uid in [0, 107, 1000] {
                assert!(!is_mapped(map, uid), "{map}: {uid}");
            }
        }

        let (own, pid) = (Uid::effective().as_raw(), std::process::id());
        assert!(belongs_to(pid, own));
        assert!(!belongs_to(pid, 4_000_000));
        // It doesn't exist.
        assert!(belongs_to(1 << 30, 4_000_000));
    }

    #[test]
    fn command_lines_can_be_long() {
        // It ends when the input is closed.
        let mut child = Command::new("sh")
            .args(["-c", "read -r line", &"x".repeat(100_000)])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let title = || command_line(child.id()).unwrap();
        // It takes a moment until the program has started.
        wait_until(|| title().starts_with("sh -c"));
        let length = title().len();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(length, 64 * 1024);
    }

    #[test]
    fn workers_are_recognized() {
        // The brackets start a copy of the shell, and `cat` replaces another one. Both end when
        // the input is closed.
        let script = "exec 3<&0; (read -r line <&3) & echo $!; cat <&3 & echo $!; wait";
        let mut shell = Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(shell.stdout.take().unwrap()).lines();
        let mut next_pid = || lines.next().unwrap().unwrap().parse().unwrap();
        let (copy, cat): (u32, u32) = (next_pid(), next_pid());

        wait_until(|| Status::read(cat).unwrap().name == "cat");
        let parent = |pid| Status::read(pid).unwrap().forked_from();
        assert_eq!(parent(copy), Some(shell.id()));
        assert_eq!(parent(cat), None);
        assert!(!is_out_of_sight(copy));

        drop(shell.stdin.take());
        shell.wait().unwrap();
        // It isn't there anymore, which is something else.
        assert!(!is_out_of_sight(copy));

        let mut status = Status::parse("42 (nginx) S 17 1 1 0 -1 64 0 0 0 0 0 0 0 0 0 0 1 0 5");
        assert_eq!(status.as_ref().unwrap().forked_from(), Some(17));
        status.as_mut().unwrap().parent = 1;
        assert_eq!(status.unwrap().forked_from(), None);
    }
}
