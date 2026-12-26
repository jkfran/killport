//! Finds sockets with sysctl, which lists all of them like `netstat` does, and the processes
//! that they belong to with libproc.

use super::unix::{Search, SystemSocket};
use super::{Process, Protocol, Role, Socket, role_of_program};
use libproc::libproc::bsd_info::BSDInfo;
use libproc::libproc::file_info::{ListFDs, ProcFDInfo, ProcFDType, pidfdinfo};
use libproc::libproc::net_info::{SocketFDInfo, SocketInfoKind, TcpSIState};
use libproc::libproc::proc_pid::{listpidinfo, pidinfo};
use libproc::processes::{ProcFilter, pids_by_type};
use log::warn;
use nix::libc::{CTL_KERN, KERN_PROCARGS2, SZOMB, c_int, sysctl, sysctlnametomib};
use nix::unistd::Uid;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{CStr, c_char};
use std::io::{Error, ErrorKind, Result};
use std::ptr::null_mut;
use std::sync::Once;

pub(super) use super::unix::{check_signal, signal};

/// Finds the sockets that listen on the wanted ports.
pub(super) fn find_sockets(is_wanted: &dyn Fn(u16) -> bool) -> Result<Vec<Socket>> {
    let mut search = Search::new(list_sockets(is_wanted));
    let pids: BTreeSet<u32> = pids_by_type(ProcFilter::All)?.into_iter().collect();
    for pid in pids {
        // This is empty for processes that exit in the meantime, and for those of other
        // users.
        let wanted_sockets = || -> Vec<_> {
            sockets_of(pid as i32, &open_files(pid as i32))
                .filter_map(|socket| listening_port(&socket).map(|port| (socket.psi.soi_so, port)))
                .filter(|(_, (port, _))| is_wanted(*port))
                .collect()
        };
        if !wanted_sockets().is_empty()
            && let Some(process) = find_process(pid)
        {
            // It can have ended before this, and another process can have got its ID. So look
            // again, now that it's clear which one it is.
            for (id, (port, protocol)) in wanted_sockets() {
                search.found(id, port, protocol, &process);
            }
        }
    }
    search.finish(|| Ok(list_sockets(is_wanted)))
}

/// Whether this user can see which sockets the processes of all others have.
pub(super) fn can_see_all_processes() -> bool {
    Uid::effective().is_root()
}

/// Whether a process runs as this user.
pub(super) fn belongs_to(pid: u32, uid: u32) -> bool {
    // Without this, it's gone.
    pidinfo::<BSDInfo>(pid as i32, 1).map_or(true, |info| {
        [info.pbi_uid, info.pbi_ruid, info.pbi_svuid].contains(&uid)
    })
}

/// Lists the sockets that listen on the wanted ports, no matter who they belong to.
///
/// The IDs are the same as in libproc, which only shows the sockets of the user's own
/// processes. That's enough to go on if a sandbox doesn't allow to list them.
fn list_sockets(is_wanted: &dyn Fn(u16) -> bool) -> HashMap<u64, SystemSocket> {
    let mut sockets = HashMap::new();
    for (name, protocol) in [
        (c"net.inet.tcp.pcblist64", Protocol::Tcp),
        (c"net.inet.udp.pcblist64", Protocol::Udp),
    ] {
        let list = find_sysctl(name).and_then(|numbers| read_sysctl(&numbers));
        let list = list.unwrap_or_else(|e| {
            static REPORTED: Once = Once::new();
            REPORTED.call_once(|| warn!("The ports of other users were not checked: {e}"));
            vec![]
        });
        let mut rest = list.as_slice();
        while let Some(size @ 1..) = read(rest, 0).map(u32::from_ne_bytes) {
            let Some((entry, others)) = rest.split_at_checked(size as usize) else {
                break;
            };
            // The first and the last entry are too short to be a socket.
            let socket = parse_socket(entry, protocol);
            sockets.extend(socket.filter(|(_, socket)| is_wanted(socket.port)));
            rest = others;
        }
    }
    sockets
}

/// Reads an entry of a list. Returns the ID and the socket if it listens.
fn parse_socket(entry: &[u8], protocol: Protocol) -> Option<(u64, SystemSocket)> {
    // It's a `struct xtcpcb64` (netinet/tcp_var.h), which contains a `struct xinpcb64`
    // (netinet/in_pcb.h), or just the latter for UDP. Both start with their size. These are
    // the offsets of the fields that matter here.
    const TCP_XINPCB: usize = 4;
    const TCP_STATE: usize = 292;
    const PEER_PORT: usize = 16;
    const LOCAL_PORT: usize = 18;
    const SOCKET_ID: usize = 148;
    const USER_ID: usize = 248;
    const TCP_LISTEN: u32 = 1;

    let xinpcb = if protocol == Protocol::Tcp {
        if u32::from_ne_bytes(read(entry, TCP_STATE)?) != TCP_LISTEN {
            return None;
        }
        &entry[TCP_XINPCB..]
    } else {
        entry
    };
    let is_client = read(xinpcb, PEER_PORT)? != [0, 0];
    let socket = SystemSocket {
        port: u16::from_be_bytes(read(xinpcb, LOCAL_PORT)?),
        protocol,
        uid: u32::from_ne_bytes(read(xinpcb, USER_ID)?),
    };
    let id = u64::from_ne_bytes(read(xinpcb, SOCKET_ID)?);
    (!is_client).then_some((id, socket))
}

/// Returns the bytes at an offset, or `None` if there aren't that many.
fn read<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..offset + N)?.try_into().ok()
}

/// Returns the numbers that stand for the name of a system setting.
fn find_sysctl(name: &CStr) -> Result<Vec<c_int>> {
    let mut numbers = [0; 8];
    let mut count = numbers.len();
    // SAFETY: `count` is the size of the array, and gets the number of elements in use.
    let result = unsafe { sysctlnametomib(name.as_ptr(), numbers.as_mut_ptr(), &mut count) };
    if result != 0 {
        return Err(Error::last_os_error());
    }
    Ok(numbers[..count].to_vec())
}

/// Reads a setting of the system.
fn read_sysctl(numbers: &[c_int]) -> Result<Vec<u8>> {
    // sysctl reads the first one without checking whether it's there.
    if numbers.is_empty() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let read_into = |buffer: *mut u8, size: &mut usize| {
        // SAFETY: sysctl only writes to the buffer if there is one, and at most `size`
        // bytes. It doesn't change the numbers, although it wants a mutable pointer.
        let result = unsafe {
            sysctl(
                numbers.as_ptr().cast_mut(),
                numbers.len() as u32,
                buffer.cast(),
                size,
                null_mut(),
                0,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(Error::last_os_error())
        }
    };

    // Without a buffer, it returns the size.
    let mut size = 0;
    read_into(null_mut(), &mut size)?;
    // Leave some room, because lists can grow in the meantime.
    let mut buffer = vec![0; size + size / 4];
    size = buffer.len();
    read_into(buffer.as_mut_ptr(), &mut size)?;
    buffer.truncate(size);
    Ok(buffer)
}

/// Lists the files that a process has open. Sockets count as files, too.
fn open_files(pid: i32) -> Vec<ProcFDInfo> {
    // Processes can have thousands of them. Leave some room for new ones, and be generous
    // if the number is unknown.
    let count = pidinfo::<BSDInfo>(pid, 0).map_or(4096, |info| info.pbi_nfiles as usize + 32);
    listpidinfo::<ListFDs>(pid, count).unwrap_or_default()
}

/// Returns details about each socket among the files of a process.
fn sockets_of(pid: i32, files: &[ProcFDInfo]) -> impl Iterator<Item = SocketFDInfo> {
    files
        .iter()
        .filter(|file| matches!(file.proc_fdtype.into(), ProcFDType::Socket))
        .filter_map(move |file| pidfdinfo::<SocketFDInfo>(pid, file.proc_fd).ok())
}

/// Returns the port that a socket listens on, or `None` for client sockets and others.
fn listening_port(socket: &SocketFDInfo) -> Option<(u16, Protocol)> {
    // SAFETY: `soi_kind` tells which member of the `soi_proto` union is set.
    let (address, protocol) = unsafe {
        match SocketInfoKind::from(socket.psi.soi_kind) {
            SocketInfoKind::Tcp => {
                let tcp = socket.psi.soi_proto.pri_tcp;
                if !matches!(TcpSIState::from(tcp.tcpsi_state), TcpSIState::Listen) {
                    return None;
                }
                (tcp.tcpsi_ini, Protocol::Tcp)
            }
            // UDP has no state for that. Its sockets count as clients once they are
            // connected.
            SocketInfoKind::In if socket.psi.soi_proto.pri_in.insi_fport == 0 => {
                (socket.psi.soi_proto.pri_in, Protocol::Udp)
            }
            _ => return None,
        }
    };
    Some((u16::from_be(address.insi_lport as u16), protocol))
}

/// Returns the path that a Unix socket is bound to.
fn unix_socket_path(socket: &SocketFDInfo) -> Option<String> {
    match SocketInfoKind::from(socket.psi.soi_kind) {
        SocketInfoKind::Un => {
            // SAFETY: `soi_kind` tells which member of the `soi_proto` union is set. The
            // address of a Unix socket is always a `sockaddr_un`.
            let address = unsafe { socket.psi.soi_proto.pri_un.unsi_addr.ua_sun };
            Some(to_text(&address.sun_path))
        }
        _ => None,
    }
}

/// Returns details about a process, or `None` if it's gone.
pub(super) fn find_process(pid: u32) -> Option<Process> {
    let info = pidinfo::<BSDInfo>(pid as i32, 1).ok()?;
    let name = match to_text(&info.pbi_name) {
        name if name.is_empty() => to_text(&info.pbi_comm),
        name => name,
    };

    // Lima can forward all ports of a virtual machine with a single SSH connection, which
    // it controls through a socket such as "/Users/me/.lima/default/ssh.sock.Xk2p".
    let is_ssh_of_lima = name == "ssh"
        && sockets_of(pid as i32, &open_files(pid as i32))
            .filter_map(|socket| unix_socket_path(&socket))
            .any(|path| path.contains("/ssh.sock"));
    let role = if is_ssh_of_lima {
        Role::ContainerRuntime
    } else {
        role_of_program(&name)
    };
    Some(Process {
        pid,
        name,
        started: start_time(&info),
        role,
    })
}

/// Returns the command that a process was started with.
pub(crate) fn command_line(pid: u32) -> Option<String> {
    let list = read_sysctl(&[CTL_KERN, KERN_PROCARGS2, pid as c_int]).ok()?;
    parse_arguments(&list)
}

/// Reads the number of arguments, the path of the program, and then the arguments. Each text ends
/// with a zero.
fn parse_arguments(list: &[u8]) -> Option<String> {
    let count = c_int::from_ne_bytes(read(list, 0)?);
    let texts = &list[size_of::<c_int>()..];
    let path = texts.iter().position(|byte| *byte == 0)?;
    // The arguments are aligned for pointers. It would be wrong to look for the first one that
    // isn't empty: the environment comes after them, and it can contain passwords.
    let arguments = texts.get((path + 1).next_multiple_of(size_of::<usize>())..)?;
    let arguments = arguments.split(|byte| *byte == 0);
    let arguments: Vec<_> = arguments
        .take(count.try_into().ok()?)
        .map(String::from_utf8_lossy)
        .collect();
    Some(arguments.join(" "))
}

/// Whether the process is still running.
///
/// This stops being the case when it has exited. Its parent may take longer to collect it,
/// but its files and sockets are closed by then.
pub(super) fn is_running(process: &Process) -> bool {
    // The 1 asks for processes that are exiting, too. That can take a moment if they use a
    // lot of memory, and their ports are still in use until then.
    pidinfo::<BSDInfo>(process.pid as i32, 1)
        .is_ok_and(|info| info.pbi_status != SZOMB && start_time(&info) == process.started)
}

/// Returns when a process was started, in microseconds.
fn start_time(info: &BSDInfo) -> u64 {
    info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
}

/// Converts a text from the system, which cuts long ones, even within a character.
fn to_text(chars: &[c_char]) -> String {
    let bytes = chars.iter().map(|c| *c as u8);
    let bytes: Vec<u8> = bytes.take_while(|byte| *byte != 0).collect();
    let text = String::from_utf8_lossy(&bytes);
    text.trim_end_matches(char::REPLACEMENT_CHARACTER)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::libc::{RLIMIT_NOFILE, getrlimit, rlimit, setrlimit};
    use std::fs::File;
    use std::net::TcpListener;

    #[test]
    fn text_can_be_cut() {
        let text = |bytes: &[u8]| {
            let chars: Vec<c_char> = bytes.iter().map(|byte| *byte as c_char).collect();
            to_text(&chars)
        };
        assert_eq!(text(b"node\0garbage"), "node");
        assert_eq!(text(b"\0"), "");
        // There is no zero at the end if the text is as long as it can be.
        assert_eq!(text(b"node"), "node");
        // The last character of this name has two bytes.
        assert_eq!(text("café".as_bytes()), "café");
        assert_eq!(text(&"café".as_bytes()[..4]), "caf");
    }

    #[test]
    fn a_process_can_have_many_files() {
        let mut limit = rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: the pointer is valid.
        assert_eq!(unsafe { getrlimit(RLIMIT_NOFILE, &mut limit) }, 0);
        limit.rlim_cur = limit.rlim_max.min(10_000);
        // SAFETY: this only changes the limit of this process.
        assert_eq!(unsafe { setrlimit(RLIMIT_NOFILE, &limit) }, 0);

        // This is the last one that the process opens.
        let _files: Vec<File> = (0..5000)
            .map(|_| File::open("/dev/null").unwrap())
            .collect();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let sockets = find_sockets(&|other| other == port).unwrap();
        assert!(sockets.iter().any(|socket| match &socket.owner {
            super::super::Owner::Process(process) => process.pid == std::process::id(),
            super::super::Owner::Hidden { .. } => false,
        }));
    }

    #[test]
    fn broken_lists_do_no_harm() {
        for protocol in [Protocol::Tcp, Protocol::Udp] {
            for size in [0, 4, 24, 151, 256, 300, 472, 1000] {
                // Nothing here is a socket that listens on a port.
                let _ = parse_socket(&vec![0xFF; size], protocol);
            }
        }
        assert!(find_sysctl(c"net.no.such.setting").is_err());
        assert!(read_sysctl(&[]).is_err());
        assert!(read_sysctl(&[-1, -1]).is_err());
        assert_eq!(command_line(u32::MAX), None);
        for list in [
            &b""[..],
            b"\x01\0\0\0",
            b"\x01\0\0\0/bin/app",
            b"\x01\0\0\0/bin/app\0",
        ] {
            assert_eq!(parse_arguments(list), None);
        }
    }

    #[test]
    fn the_environment_stays_private() {
        // The arguments start at a multiple of 8, and the first one can be empty.
        let parse = |rest: &[u8]| parse_arguments(&[&2_i32.to_ne_bytes(), rest].concat());
        let expected = Some("app -x".to_string());
        assert_eq!(parse(b"/bin/a\0\0app\0-x\0SECRET=1\0"), expected);
        assert_eq!(parse(b"/bin/ap\0app\0-x\0SECRET=1\0"), expected);
        assert_eq!(
            parse(b"/bin/app\0\0\0\0\0\0\0\0app\0-x\0SECRET=1\0"),
            expected
        );
        assert_eq!(
            parse(b"/bin/a\0\0\0-x\0SECRET=1\0"),
            Some(" -x".to_string())
        );
    }
}
