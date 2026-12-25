use crate::unix::{finish_search, UnixProcess};

use libproc::libproc::bsd_info::BSDInfo;
use libproc::libproc::file_info::pidfdinfo;
use libproc::libproc::file_info::{ListFDs, ProcFDType};
use libproc::libproc::net_info::{SocketFDInfo, SocketInfoKind, TcpSIState};
use libproc::libproc::proc_pid::{listpidinfo, name, pidinfo};
use libproc::processes::{pids_by_type, ProcFilter};
use log::debug;
use nix::libc::sysctlbyname;
use nix::unistd::Pid;
use std::collections::HashSet;
use std::ffi::CStr;
use std::io;
use std::ptr::null_mut;

/// Returns the local port `socket` listens on, or `None` for a client socket.
///
/// A client's local port is just a number the OS picked for its outgoing
/// connection, so matching it would kill an unrelated program. UDP has no
/// listening state; its sockets count as clients once connected to a peer.
fn listening_port(socket: &SocketFDInfo) -> Option<u16> {
    // SAFETY: `soi_kind` tells which member of the `soi_proto` union is set.
    let info = unsafe {
        match SocketInfoKind::from(socket.psi.soi_kind) {
            SocketInfoKind::Tcp => {
                let tcp = socket.psi.soi_proto.pri_tcp;
                match TcpSIState::from(tcp.tcpsi_state) {
                    TcpSIState::Listen => tcp.tcpsi_ini,
                    _ => return None,
                }
            }
            SocketInfoKind::In => {
                let udp = socket.psi.soi_proto.pri_in;
                if udp.insi_fport != 0 {
                    return None;
                }
                udp
            }
            _ => return None,
        }
    };

    Some(u16::from_be(info.insi_lport as u16))
}

/// Reads a list from the kernel, or returns `None` if that isn't possible.
fn read_sysctl(name: &CStr) -> Option<Vec<u8>> {
    let mut size = 0;
    // SAFETY: without a buffer, this only sets `size`.
    if unsafe { sysctlbyname(name.as_ptr(), null_mut(), &mut size, null_mut(), 0) } != 0 {
        return None;
    }

    // Leave some room, because the list can grow in the meantime.
    let mut buffer = vec![0u8; size + size / 4];
    size = buffer.len();
    // SAFETY: the buffer is as large as `size` says.
    let result = unsafe {
        sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    buffer.truncate(size);
    Some(buffer)
}

/// Returns the IDs of all sockets that listen on `port`, no matter who owns them.
///
/// libproc only shows the sockets of the user's own processes. This list, which
/// `netstat` uses too, has everyone's, but not which process they belong to.
fn find_listening_sockets(port: u16) -> HashSet<u64> {
    // The entries are a `struct xtcpcb64` (netinet/tcp_var.h), which contains a
    // `struct xinpcb64` (netinet/in_pcb.h), or just the latter for UDP. Both
    // start with their size. These are the offsets of the fields used here.
    const TCP_XINPCB: usize = 4;
    const TCP_STATE: usize = 292;
    const PEER_PORT: usize = 16;
    const LOCAL_PORT: usize = 18;
    const SOCKET_ID: usize = 148;
    const TCP_LISTEN: u32 = 1;

    fn read<const N: usize>(entry: &[u8], offset: usize) -> Option<[u8; N]> {
        entry.get(offset..offset + N)?.try_into().ok()
    }

    /// Returns the ID of the socket if it listens on `port`.
    fn listening_socket(entry: &[u8], is_tcp: bool, port: u16) -> Option<u64> {
        let xinpcb = if is_tcp {
            if u32::from_ne_bytes(read(entry, TCP_STATE)?) != TCP_LISTEN {
                return None;
            }
            &entry[TCP_XINPCB..]
        } else {
            entry
        };
        let is_client = read(xinpcb, PEER_PORT)? != [0, 0];
        if is_client || u16::from_be_bytes(read(xinpcb, LOCAL_PORT)?) != port {
            return None;
        }
        read(xinpcb, SOCKET_ID).map(u64::from_ne_bytes)
    }

    let mut sockets = HashSet::new();
    for (name, is_tcp) in [
        (c"net.inet.tcp.pcblist64", true),
        (c"net.inet.udp.pcblist64", false),
    ] {
        let list = read_sysctl(name).unwrap_or_default();
        let mut rest = list.as_slice();
        while let Some(size @ 1..) = read(rest, 0).map(u32::from_ne_bytes) {
            let Some((entry, others)) = rest.split_at_checked(size as usize) else {
                break;
            };
            // The first and the last entry are too short to match.
            sockets.extend(listening_socket(entry, is_tcp, port));
            rest = others;
        }
    }
    sockets
}

/// Whether the process is still running.
///
/// This stops being the case when it exits. Its parent may take longer to collect
/// it, but its files and sockets are closed by then.
pub(crate) fn is_running(pid: Pid) -> bool {
    pidinfo::<BSDInfo>(pid.as_raw(), 0).is_ok()
}

/// Finds the processes listening on the specified `port`.
///
/// Returns a `Vec` of native processes. It's an error if the port is in use, but
/// only by processes that can't be seen, such as those of other users.
///
/// # Arguments
///
/// * `port` - Target port number
pub fn find_target_processes(port: u16) -> Result<Vec<UnixProcess>, io::Error> {
    let mut target_pids: Vec<UnixProcess> = vec![];
    let mut unseen_sockets = find_listening_sockets(port);
    let mut seen_pids: HashSet<i32> = HashSet::new();

    if let Ok(procs) = pids_by_type(ProcFilter::All) {
        for p in procs {
            let pid = p as i32;
            if seen_pids.contains(&pid) {
                continue;
            }
            // Size the fd list to the process's actual fd count — a fixed cap
            // silently misses sockets in fd-heavy processes. Small headroom
            // covers fds opened between the two calls; fall back to a generous
            // default when the count is unavailable.
            let max_fds = pidinfo::<BSDInfo>(pid, 0)
                .map(|info| info.pbi_nfiles as usize + 32)
                .unwrap_or(4096);
            // Go through all of its sockets, because several can match (dup'd
            // sockets, multiple protocols on one port).
            let mut is_listening = false;
            let fds = listpidinfo::<ListFDs>(pid, max_fds);
            if let Ok(fds) = fds {
                for fd in fds {
                    if let ProcFDType::Socket = fd.proc_fdtype.into() {
                        if let Ok(socket) = pidfdinfo::<SocketFDInfo>(pid, fd.proc_fd) {
                            if listening_port(&socket) == Some(port) {
                                unseen_sockets.remove(&socket.psi.soi_so);
                                is_listening = true;
                            }
                        }
                    }
                }
            }

            if is_listening {
                // The process can exit between socket enumeration and the name
                // lookup; a vanished process must not fail the scan.
                match name(pid) {
                    Ok(process_name) => {
                        debug!(
                            "Found process '{}' with PID {} listening on port {}",
                            process_name, pid, port
                        );
                        seen_pids.insert(pid);
                        target_pids.push(UnixProcess::new(Pid::from_raw(pid), process_name));
                    }
                    Err(e) => debug!("Skipping PID {}: name lookup failed ({})", pid, e),
                }
            }
        }
    }

    finish_search(target_pids, port, &unseen_sockets, find_listening_sockets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::killable::Killable;
    use std::net::{TcpListener, UdpSocket};

    #[test]
    fn test_find_target_processes_no_listeners() {
        // Use a port that is very unlikely to be in use
        let result = find_target_processes(19876);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    #[test]
    fn test_find_target_processes_tcp_listener() {
        // Bind a TCP listener in the current process
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let result = find_target_processes(port);
        assert!(result.is_ok());

        let processes = result.unwrap();
        assert!(
            !processes.is_empty(),
            "Expected to find at least one process on port {}",
            port
        );

        // The found process should have a name
        for process in &processes {
            assert!(!process.get_name().is_empty());
        }

        drop(listener);
    }

    #[test]
    fn test_find_target_processes_correct_type() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let processes = find_target_processes(port).unwrap();
        for process in &processes {
            assert_eq!(process.get_type(), crate::killable::KillableType::Process);
        }

        drop(listener);
    }

    #[test]
    fn test_find_target_processes_ipv4() {
        let listener = TcpListener::bind("0.0.0.0:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let processes = find_target_processes(port).unwrap();
        assert!(
            !processes.is_empty(),
            "Expected to find process on 0.0.0.0:{}",
            port
        );

        drop(listener);
    }

    #[test]
    fn test_find_target_processes_after_close() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        // After closing the listener, the process should no longer be found on that port
        // (though there might be a TIME_WAIT state)
        let processes = find_target_processes(port).unwrap();
        // We just verify it doesn't crash; the result depends on OS timing
        let _ = processes;
    }

    #[test]
    fn test_find_target_processes_multiple_on_different_ports() {
        let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port1 = listener1.local_addr().unwrap().port();

        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port2 = listener2.local_addr().unwrap().port();

        let processes1 = find_target_processes(port1).unwrap();
        let processes2 = find_target_processes(port2).unwrap();

        assert!(!processes1.is_empty());
        assert!(!processes2.is_empty());

        drop(listener1);
        drop(listener2);
    }

    #[test]
    fn test_find_target_processes_udp_listener() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();

        let processes = find_target_processes(port).unwrap();
        assert!(
            !processes.is_empty(),
            "Expected to find process with UDP socket on port {}",
            port
        );

        drop(socket);
    }

    #[test]
    fn test_find_target_processes_ipv6_tcp_listener() {
        let listener = TcpListener::bind("[::1]:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let processes = find_target_processes(port).unwrap();
        assert!(
            !processes.is_empty(),
            "Expected to find process with IPv6 TCP on port {}",
            port
        );

        drop(listener);
    }

    #[test]
    fn test_find_target_processes_dedup() {
        // Bind both IPv4 and IPv6 on the same port — should return only one process entry
        let listener4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener4.local_addr().unwrap().port();
        // Bind IPv6 on the same port
        let listener6 = TcpListener::bind(format!("[::1]:{}", port)).unwrap();

        let processes = find_target_processes(port).unwrap();
        assert_eq!(
            processes.len(),
            1,
            "Expected exactly 1 deduplicated process entry, got {}",
            processes.len()
        );

        drop(listener4);
        drop(listener6);
    }

    #[test]
    fn test_find_target_processes_udp6_listener() {
        let socket = UdpSocket::bind("[::1]:0").unwrap();
        let port = socket.local_addr().unwrap().port();

        let processes = find_target_processes(port).unwrap();
        assert!(
            !processes.is_empty(),
            "Expected to find process with IPv6 UDP on port {}",
            port
        );

        drop(socket);
    }

    #[test]
    fn test_find_listening_sockets() {
        // Both lists have to use the same IDs, or killport would think that the
        // user's own sockets belong to someone else.
        fn id(fd: i32) -> u64 {
            let pid = std::process::id() as i32;
            pidfdinfo::<SocketFDInfo>(pid, fd).unwrap().psi.soi_so
        }
        use std::os::fd::AsRawFd;

        for address in ["127.0.0.1:0", "[::1]:0"] {
            let tcp = TcpListener::bind(address).unwrap();
            let port = tcp.local_addr().unwrap().port();
            assert!(find_listening_sockets(port).contains(&id(tcp.as_raw_fd())));

            let udp = UdpSocket::bind(address).unwrap();
            let port = udp.local_addr().unwrap().port();
            assert!(find_listening_sockets(port).contains(&id(udp.as_raw_fd())));

            // Sockets that are connected to a peer don't count.
            let client = std::net::TcpStream::connect(tcp.local_addr().unwrap()).unwrap();
            let port = client.local_addr().unwrap().port();
            assert!(!find_listening_sockets(port).contains(&id(client.as_raw_fd())));

            let client = UdpSocket::bind(address).unwrap();
            client.connect(udp.local_addr().unwrap()).unwrap();
            let port = client.local_addr().unwrap().port();
            assert!(!find_listening_sockets(port).contains(&id(client.as_raw_fd())));
        }
    }

    #[test]
    fn test_find_target_processes_beyond_1024_fds() {
        // Regression test: the fd list used to be capped at 1024 entries, so a
        // socket whose fd index landed past that was silently missed.
        const TARGET_FDS: libc::rlim_t = 2200;

        unsafe {
            let mut lim = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 {
                eprintln!("skipping: getrlimit failed");
                return;
            }
            if lim.rlim_cur < TARGET_FDS {
                let raised = libc::rlimit {
                    rlim_cur: TARGET_FDS.min(lim.rlim_max),
                    rlim_max: lim.rlim_max,
                };
                if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) != 0
                    || raised.rlim_cur < TARGET_FDS
                {
                    eprintln!("skipping: cannot raise RLIMIT_NOFILE to {}", TARGET_FDS);
                    return;
                }
            }
        }

        // Hold enough fds open that the listener bound afterwards gets an fd
        // index well past the old 1024 cap.
        let mut hoard = Vec::new();
        for _ in 0..1500 {
            match std::fs::File::open("/dev/null") {
                Ok(f) => hoard.push(f),
                Err(_) => break,
            }
        }
        if hoard.len() < 1200 {
            eprintln!("skipping: could only open {} fds", hoard.len());
            return;
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let processes = find_target_processes(port).unwrap();
        assert!(
            !processes.is_empty(),
            "Expected to find listener on port {} even with fd index > 1024",
            port
        );

        drop(listener);
        drop(hoard);
    }
}
