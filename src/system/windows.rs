//! Finds sockets in the tables of the IP Helper, which also say who they belong to.

use super::{Owner, Process, Protocol, Role, Socket, not_supported, role_of_program};
use crate::Signal;
use log::info;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{Error, ErrorKind, Result};
use std::mem::offset_of;
use std::ptr::null_mut;
use windows_sys::Wdk::System::SystemServices::SE_DEBUG_PRIVILEGE;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, NtTerminateProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_TOKEN, FALSE, FILETIME, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, LUID, NO_ERROR, STATUS_PROCESS_IS_TERMINATING, STATUS_SUCCESS, TRUE,
    UNICODE_STRING, WAIT_TIMEOUT,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_MODULE, MIB_TCP6TABLE_OWNER_MODULE,
    MIB_TCPROW_OWNER_MODULE, MIB_TCPTABLE_OWNER_MODULE, MIB_UDP6ROW_OWNER_MODULE,
    MIB_UDP6TABLE_OWNER_MODULE, MIB_UDPROW_OWNER_MODULE, MIB_UDPTABLE_OWNER_MODULE,
    TCP_TABLE_OWNER_MODULE_LISTENER, UDP_TABLE_OWNER_MODULE,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, ImpersonateSelf, LUID_AND_ATTRIBUTES, RevertToSelf,
    SE_PRIVILEGE_ENABLED, SecurityImpersonation, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetProcessTimes, IsProcessCritical, OpenProcess, OpenThreadToken,
    PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

/// The process called System. It has the sockets of drivers, and of programs that use the web
/// server that is part of Windows (HTTP.sys), such as IIS.
const SYSTEM_PID: u32 = 4;

/// The exit code of processes that killport ends. It's the same as with `taskkill /F`.
const EXIT_CODE: u32 = 1;

/// Windows gives the times of processes and sockets in units of 100 nanoseconds.
const SECOND: u64 = 10_000_000;

/// Finds the sockets that listen on the wanted ports.
pub(super) fn find_sockets(is_wanted: &dyn Fn(u16) -> bool) -> Result<Vec<Socket>> {
    let mut entries = list_sockets()?;
    entries.retain(|entry| is_wanted(entry.port));
    if entries.is_empty() {
        return Ok(vec![]);
    }

    let listed = list_processes()?;
    let mut described = HashMap::new();
    let mut find_process = |pid| -> Option<Process> {
        let process = described.entry(pid).or_insert_with(|| {
            let process = listed.get(&pid)?;
            Some(describe(pid, process.name.clone()))
        });
        process.clone()
    };
    let mut sockets = vec![];
    for entry in entries {
        let socket = Socket {
            port: entry.port,
            protocol: entry.protocol,
            owner: find_owner(&entry, &listed, &mut find_process),
        };
        // Many programs have a socket for IPv4 and another one for IPv6.
        if !sockets.contains(&socket) {
            sockets.push(socket);
        }
    }
    Ok(sockets)
}

/// Finds out who has a socket.
fn find_owner(
    entry: &Entry,
    listed: &HashMap<u32, ListedProcess>,
    find_process: &mut impl FnMut(u32) -> Option<Process>,
) -> Owner {
    let process = find_process(entry.pid);
    match process.filter(|process| entry.can_belong_to(process, now())) {
        Some(process) => Owner::Process(process),
        // The process has ended, but the socket is still there. That's normal for a moment, or
        // if a program that it started has got the socket, too.
        None => Owner::Hidden {
            user: None,
            needs_permission: false,
            candidates: find_heirs(entry, listed, find_process),
            is_foreign: false,
        },
    }
}

/// Finds the processes that can have got a socket from the one that opened it. Development
/// servers that restart themselves after a change work like that, such as Flask.
fn find_heirs(
    entry: &Entry,
    listed: &HashMap<u32, ListedProcess>,
    find_process: &mut impl FnMut(u32) -> Option<Process>,
) -> Vec<Process> {
    // If another process has got the ID, what it has started is newer than itself.
    let successor = find_process(entry.pid).map_or(u64::MAX, |process| process.started);
    // The console of a program is a process that it has started, too, but gets no sockets.
    let is_console = |name: &str| name.eq_ignore_ascii_case("conhost.exe");
    let children = listed
        .iter()
        .filter(|(_, child)| child.parent == entry.pid && !is_console(&child.name))
        .filter_map(|(pid, _)| find_process(*pid));
    // A child only gets the sockets that are already open.
    let was_open = |child: &Process| child.started + SECOND >= entry.opened;
    let mut heirs: Vec<Process> = children
        .filter(|child| was_open(child) && child.started < successor)
        .collect();
    heirs.sort_by_key(|child| child.pid);
    heirs
}

/// An entry of a table that Windows returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    port: u16,
    protocol: Protocol,
    /// The process that opened the socket. It's possible that this one has ended, and that
    /// another process has got the same ID.
    pid: u32,
    /// When it did.
    opened: u64,
}

impl Entry {
    /// Whether the process with this ID can be the one that opened the socket. It can't if it
    /// was started later.
    fn can_belong_to(&self, process: &Process, now: u64) -> bool {
        // Windows doesn't tell all times. The system itself always has the same ID.
        if process.pid == SYSTEM_PID || self.opened == 0 || process.started == 0 {
            return true;
        }
        // A time in the future is from before the clock was set back, which is normal after the
        // start of a computer that has Linux, too. It says nothing about the order then, unless
        // both times are from before.
        let is_old = |time| time > now + SECOND;
        is_old(process.started) != is_old(self.opened) || process.started <= self.opened + SECOND
    }
}

/// Returns the current time.
fn now() -> u64 {
    let mut time = FILETIME::default();
    // SAFETY: the pointer is valid.
    unsafe { GetSystemTimeAsFileTime(&mut time) };
    to_number(time)
}

fn to_number(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// Lists all sockets that listen, with the IDs of the processes that they belong to.
fn list_sockets() -> Result<Vec<Entry>> {
    let mut entries = vec![];
    for family in [AF_INET, AF_INET6] {
        let table = read_table(|buffer, size| {
            // SAFETY: `size` is the size of the buffer.
            unsafe {
                GetExtendedTcpTable(
                    buffer,
                    size,
                    FALSE,
                    family.into(),
                    TCP_TABLE_OWNER_MODULE_LISTENER,
                    0,
                )
            }
        })?;
        entries.extend(if family == AF_INET {
            parse_table(&table, Protocol::Tcp, Layout::TCP4)
        } else {
            parse_table(&table, Protocol::Tcp, Layout::TCP6)
        });

        let table = read_table(|buffer, size| {
            // SAFETY: `size` is the size of the buffer.
            unsafe {
                GetExtendedUdpTable(
                    buffer,
                    size,
                    FALSE,
                    family.into(),
                    UDP_TABLE_OWNER_MODULE,
                    0,
                )
            }
        })?;
        entries.extend(if family == AF_INET {
            parse_table(&table, Protocol::Udp, Layout::UDP4)
        } else {
            parse_table(&table, Protocol::Udp, Layout::UDP6)
        });
    }
    Ok(entries)
}

/// Reads a table. `get_table` gets a buffer and its size. If that's too small, it has to set
/// the size that it needs.
fn read_table(get_table: impl Fn(*mut c_void, &mut u32) -> u32) -> Result<Vec<u8>> {
    // The table can grow in the meantime, so the size isn't always enough the second time.
    let mut size = 16 * 1024;
    loop {
        // Windows expects memory that is aligned for the numbers in the table.
        let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        match get_table(buffer.as_mut_ptr().cast(), &mut size) {
            NO_ERROR => return Ok(buffer.into_iter().flat_map(u64::to_ne_bytes).collect()),
            ERROR_INSUFFICIENT_BUFFER => {}
            error => {
                let error = Error::from_raw_os_error(error as i32);
                return Err(Error::new(
                    error.kind(),
                    format!("Can't find out which ports are in use: {error}"),
                ));
            }
        }
    }
}

/// Where the rows are in a table, and where the fields are in a row.
#[derive(Debug, Clone, Copy)]
struct Layout {
    rows: usize,
    row_size: usize,
    port: usize,
    pid: usize,
    opened: usize,
    /// Only UDP has flags.
    flags: Option<usize>,
}

impl Layout {
    const TCP4: Self = Self {
        rows: offset_of!(MIB_TCPTABLE_OWNER_MODULE, table),
        row_size: size_of::<MIB_TCPROW_OWNER_MODULE>(),
        port: offset_of!(MIB_TCPROW_OWNER_MODULE, dwLocalPort),
        pid: offset_of!(MIB_TCPROW_OWNER_MODULE, dwOwningPid),
        opened: offset_of!(MIB_TCPROW_OWNER_MODULE, liCreateTimestamp),
        flags: None,
    };
    const TCP6: Self = Self {
        rows: offset_of!(MIB_TCP6TABLE_OWNER_MODULE, table),
        row_size: size_of::<MIB_TCP6ROW_OWNER_MODULE>(),
        port: offset_of!(MIB_TCP6ROW_OWNER_MODULE, dwLocalPort),
        pid: offset_of!(MIB_TCP6ROW_OWNER_MODULE, dwOwningPid),
        opened: offset_of!(MIB_TCP6ROW_OWNER_MODULE, liCreateTimestamp),
        flags: None,
    };
    const UDP4: Self = Self {
        rows: offset_of!(MIB_UDPTABLE_OWNER_MODULE, table),
        row_size: size_of::<MIB_UDPROW_OWNER_MODULE>(),
        port: offset_of!(MIB_UDPROW_OWNER_MODULE, dwLocalPort),
        pid: offset_of!(MIB_UDPROW_OWNER_MODULE, dwOwningPid),
        opened: offset_of!(MIB_UDPROW_OWNER_MODULE, liCreateTimestamp),
        flags: Some(offset_of!(MIB_UDPROW_OWNER_MODULE, Anonymous)),
    };
    const UDP6: Self = Self {
        rows: offset_of!(MIB_UDP6TABLE_OWNER_MODULE, table),
        row_size: size_of::<MIB_UDP6ROW_OWNER_MODULE>(),
        port: offset_of!(MIB_UDP6ROW_OWNER_MODULE, dwLocalPort),
        pid: offset_of!(MIB_UDP6ROW_OWNER_MODULE, dwOwningPid),
        opened: offset_of!(MIB_UDP6ROW_OWNER_MODULE, liCreateTimestamp),
        flags: Some(offset_of!(MIB_UDP6ROW_OWNER_MODULE, Anonymous)),
    };
}

/// Reads the rows of a table. It starts with the number of rows, and the rest of the buffer
/// can be unused.
fn parse_table(table: &[u8], protocol: Protocol, layout: Layout) -> Vec<Entry> {
    let number = |bytes: &[u8], offset: usize| {
        let bytes = bytes.get(offset..offset + size_of::<u32>())?;
        bytes.try_into().ok().map(u32::from_ne_bytes)
    };
    let time = |bytes: &[u8], offset: usize| {
        let bytes = bytes.get(offset..offset + size_of::<u64>())?;
        bytes.try_into().ok().map(u64::from_ne_bytes)
    };
    let count = number(table, 0).unwrap_or_default() as usize;
    let rows = table.get(layout.rows..).unwrap_or_default();
    let entries = rows.chunks_exact(layout.row_size).take(count);
    // Windows doesn't tell which UDP sockets are connected to a peer. But it does tell whether a
    // program has asked for this port, which clients don't do.
    const SPECIFIC_PORT_BIND: u32 = 1;
    let is_client = |row: &[u8]| {
        let flags = layout.flags.and_then(|offset| number(row, offset));
        flags.is_some_and(|flags| flags & SPECIFIC_PORT_BIND == 0)
    };
    entries
        .filter(|row| !is_client(row))
        .filter_map(|row| {
            Some(Entry {
                // The first two bytes are the port, in the order that networks use.
                port: u16::from_be(number(row, layout.port)? as u16),
                protocol,
                pid: number(row, layout.pid)?,
                opened: time(row, layout.opened)?,
            })
        })
        // PID 0 isn't a real process. It gets the sockets whose process is gone.
        .filter(|entry| entry.pid != 0)
        .collect()
}

/// A handle that is closed when it's no longer needed.
struct Handle(HANDLE);

impl Handle {
    /// Returns the last error if the handle isn't valid.
    fn new(handle: HANDLE) -> Result<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(Error::last_os_error());
        }
        Ok(Self(handle))
    }

    /// Opens a process, with all permissions that the user has. It would be dangerous to only
    /// use them to end one, because killport could miss before that it's a part of Windows.
    fn open_process(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<Self> {
        let privilege = DebugPrivilege::turn_on();
        // SAFETY: this has no requirements.
        match Self::new(unsafe { OpenProcess(access, FALSE, pid) }) {
            Err(e) if is_denied(&e) && privilege.is_some() => Err(Error::other(
                "Windows doesn't allow it, not even for Administrators",
            )),
            result => result,
        }
    }
}

fn is_denied(error: &Error) -> bool {
    error.kind() == ErrorKind::PermissionDenied
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: nobody else uses the handle.
        unsafe { CloseHandle(self.0) };
    }
}

/// The permission to access the processes of all users. Administrators have it, but it's off
/// until a program asks for it.
struct DebugPrivilege;

impl DebugPrivilege {
    /// Turns it on for this thread, until the result is dropped. Returns nothing if the user
    /// isn't an administrator.
    fn turn_on() -> Option<Self> {
        // A program that uses the library can let its thread act as another user. That has to
        // stay as it is.
        let error = thread_token().err()?;
        if error.raw_os_error() != Some(ERROR_NO_TOKEN as i32) {
            return None;
        }
        // This gives the thread its own copy of the permissions of the process.
        // SAFETY: this has no requirements.
        if unsafe { ImpersonateSelf(SecurityImpersonation) } == FALSE {
            return None;
        }
        let privilege = Self;

        let token = thread_token().ok()?;
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: LUID {
                    LowPart: SE_DEBUG_PRIVILEGE as u32,
                    HighPart: 0,
                },
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: the token and the pointer are valid.
        unsafe {
            AdjustTokenPrivileges(token.0, FALSE, &privileges, 0, null_mut(), null_mut());
            // This function returns a success even if the user doesn't have the privilege.
            (GetLastError() == NO_ERROR).then_some(privilege)
        }
    }
}

/// Returns the permissions of this thread. It's an error if it only has those of the process.
fn thread_token() -> Result<Handle> {
    let mut token = null_mut();
    let access = TOKEN_ADJUST_PRIVILEGES;
    // SAFETY: the pointer is valid.
    match unsafe { OpenThreadToken(GetCurrentThread(), access, TRUE, &mut token) } {
        FALSE => Err(Error::last_os_error()),
        _ => Ok(Handle(token)),
    }
}

impl Drop for DebugPrivilege {
    fn drop(&mut self) {
        // SAFETY: this has no requirements.
        unsafe { RevertToSelf() };
    }
}

/// What Windows tells about all processes.
struct ListedProcess {
    name: String,
    /// The process that started it. If that one has ended, another process can have got its ID.
    parent: u32,
}

/// Lists all processes with their IDs.
fn list_processes() -> Result<HashMap<u32, ListedProcess>> {
    // SAFETY: this has no requirements.
    let list = Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut processes = HashMap::new();
    // SAFETY: the entry says how large it is.
    let mut is_valid = unsafe { Process32FirstW(list.0, &mut entry) } != FALSE;
    while is_valid {
        let name = entry.szExeFile.iter().copied().take_while(|c| *c != 0);
        let name: Vec<u16> = name.collect();
        let process = ListedProcess {
            name: String::from_utf16_lossy(&name),
            parent: entry.th32ParentProcessID,
        };
        processes.insert(entry.th32ProcessID, process);
        // SAFETY: as above.
        is_valid = unsafe { Process32NextW(list.0, &mut entry) } != FALSE;
    }
    Ok(processes)
}

fn describe(pid: u32, name: String) -> Process {
    let mut role = role_of_program(&name);
    let mut handle = None;
    if role == Role::Program {
        // This tells whether the user is allowed to end it.
        let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
        match Handle::open_process(pid, access) {
            Err(e) if is_denied(&e) => role = Role::OutOfReach,
            result => handle = result.ok(),
        }
    }
    // More processes can be opened just to look at them, but not all.
    let handle =
        handle.or_else(|| Handle::open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok());
    if pid == SYSTEM_PID || handle.as_ref().is_some_and(is_critical) {
        role = Role::System;
    }
    Process {
        started: handle.as_ref().map(start_time).unwrap_or_default(),
        role,
        pid,
        name,
    }
}

/// Whether Windows crashes when the process ends.
fn is_critical(process: &Handle) -> bool {
    let mut is_critical = FALSE;
    // SAFETY: the handle is valid.
    let result = unsafe { IsProcessCritical(process.0, &mut is_critical) };
    result != FALSE && is_critical != FALSE
}

/// Returns when a process was started. It's 0 if Windows doesn't tell.
fn start_time(process: &Handle) -> u64 {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the handle is valid.
    unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) };
    to_number(created)
}

/// Whether the handle belongs to `process`, and not to another one that got the same ID
/// later. Windows uses them again very soon.
fn is_handle_of(handle: &Handle, process: &Process) -> bool {
    // It's 0 if the process was already gone when killport looked at it.
    process.started != 0 && process.started == start_time(handle)
}

/// Whether the process is still running.
pub(super) fn is_running(process: &Process) -> bool {
    let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
    match Handle::open_process(process.pid, access) {
        Ok(handle) => {
            // SAFETY: the handle is valid. It's signaled once the process has exited.
            let is_running = unsafe { WaitForSingleObject(handle.0, 0) } == WAIT_TIMEOUT;
            is_running && is_handle_of(&handle, process)
        }
        // This isn't allowed for every process. It's also an error if there is none.
        Err(_) => list_processes().is_ok_and(|listed| {
            let same = listed.get(&process.pid);
            same.is_some_and(|other| other.name == process.name)
        }),
    }
}

/// Finds out whether `signal` could be sent to a process.
pub(super) fn check_signal(process: &Process, signal: Signal) -> Result<()> {
    end(process, signal, true)
}

/// Ends a process, because Windows has no signals. It's fine if the process is already gone.
pub(super) fn signal(process: &Process, signal: Signal) -> Result<()> {
    end(process, signal, false)
}

fn end(process: &Process, signal: Signal, is_dry_run: bool) -> Result<()> {
    if !signal.ends_program() {
        return Err(not_supported(signal));
    }

    if !is_dry_run {
        info!("Ending '{}' (PID {})", process.name, process.pid);
    }
    let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
    let result = Handle::open_process(process.pid, access).and_then(|handle| {
        if !is_handle_of(&handle, process) {
            return Ok(());
        }
        // That was already checked, but it's too important to rely on it.
        if is_critical(&handle) {
            return Err(Error::other("Windows would crash without it"));
        }
        if is_dry_run {
            return Ok(());
        }
        // SAFETY: the handle is valid.
        if unsafe { TerminateProcess(handle.0, EXIT_CODE) } != FALSE {
            return Ok(());
        }
        let error = Error::last_os_error();
        // That's also an error if the process is already ending, for example because the one
        // that started it has just ended. Only this function tells the difference.
        // SAFETY: the handle is valid.
        match unsafe { NtTerminateProcess(handle.0, EXIT_CODE as i32) } {
            STATUS_SUCCESS | STATUS_PROCESS_IS_TERMINATING => Ok(()),
            _ => Err(error),
        }
    });
    match result {
        // It's an error if there is no such process anymore.
        Err(_) if !is_running(process) => Ok(()),
        result => result,
    }
}

/// Returns the command that a process was started with.
pub(crate) fn command_line(pid: u32) -> Option<String> {
    let process = Handle::open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let query = |buffer: *mut c_void, size: usize, needed: &mut u32| {
        // SAFETY: the handle is valid, and `size` is the size of the buffer.
        unsafe {
            NtQueryInformationProcess(
                process.0,
                ProcessCommandLineInformation,
                buffer,
                size as u32,
                needed,
            )
        }
    };

    // Without a buffer, it returns the size.
    let mut size = 0;
    query(null_mut(), 0, &mut size);
    // This is a UNICODE_STRING, followed by the text that it points to.
    let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    if (size as usize) < size_of::<UNICODE_STRING>()
        || query(buffer.as_mut_ptr().cast(), size as usize, &mut size) != STATUS_SUCCESS
    {
        return None;
    }
    // SAFETY: Windows has written it there. The buffer is large enough, and aligned for the
    // pointer that it contains.
    let text = unsafe { buffer.as_ptr().cast::<UNICODE_STRING>().read() };
    if text.Buffer.is_null() {
        return None;
    }
    // SAFETY: the text is in the buffer. Its length is in bytes.
    let text = unsafe {
        std::slice::from_raw_parts(text.Buffer.cast_const(), usize::from(text.Length) / 2)
    };
    Some(String::from_utf16_lossy(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::process::{Child, Command, Stdio};
    use std::thread::sleep;
    use std::time::Duration;

    /// Starts a program that does nothing for a minute.
    fn start() -> (Child, Process) {
        let mut ping = Command::new("ping");
        let child = ping.args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null());
        let child = child.spawn().unwrap();
        let listed = list_processes().unwrap();
        let process = &listed[&child.id()];
        assert_eq!(process.parent, std::process::id());
        let process = describe(child.id(), process.name.clone());
        (child, process)
    }

    #[test]
    fn processes_can_be_ended() {
        let (mut child, process) = start();
        assert_eq!(process.name.to_lowercase(), "ping.exe");
        assert_ne!(process.started, 0);
        assert_eq!(process.role, Role::Program);
        check_signal(&process, Signal::TERM).unwrap();
        sleep(Duration::from_millis(200));
        assert!(is_running(&process));

        signal(&process, Signal::TERM).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(EXIT_CODE as i32));
        assert!(!is_running(&process));
        signal(&process, Signal::KILL).unwrap();
    }

    #[test]
    fn a_process_id_can_belong_to_another_process() {
        let (mut child, process) = start();
        // The time is unknown if the process was already gone.
        for started in [process.started - 1, 0] {
            let former = Process {
                started,
                ..process.clone()
            };
            assert!(!is_running(&former));
            signal(&former, Signal::KILL).unwrap();
        }
        sleep(Duration::from_millis(200));
        assert!(is_running(&process));

        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_process_can_be_ending_already() {
        for _ in 0..20 {
            let (mut child, process) = start();
            child.kill().unwrap();
            signal(&process, Signal::KILL).unwrap();
            child.wait().unwrap();
        }
    }

    #[test]
    fn other_signals_are_an_error() {
        let (mut child, process) = start();
        let error = signal(&process, Signal::HUP).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert!(check_signal(&process, Signal::HUP).is_err());
        check_signal(&process, Signal::TERM).unwrap();
        assert!(is_running(&process));
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn windows_itself_is_recognized() {
        // Windows restarts or crashes without these.
        let is_administrator = DebugPrivilege::turn_on().is_some();
        for (pid, ListedProcess { name, .. }) in list_processes().unwrap() {
            let is_part_of_windows = match name.as_str() {
                "lsass.exe" => true,
                // Windows doesn't tell others that this one is critical. They can't end it.
                "wininit.exe" => is_administrator,
                _ => pid == SYSTEM_PID,
            };
            if is_part_of_windows {
                let process = describe(pid, name);
                assert_eq!(process.role, Role::System, "{process:?}");
                assert!(is_running(&process));
            }
        }
        assert_eq!(command_line(SYSTEM_PID), None);
    }

    #[test]
    fn some_processes_are_out_of_reach() {
        // Windows doesn't let anyone end this one. The test only opens it.
        let mut processes = list_processes().unwrap().into_iter();
        let csrss = processes.find(|(_, process)| process.name == "csrss.exe");
        let (pid, ListedProcess { name, .. }) = csrss.unwrap();
        let handle = Handle::open_process(pid, PROCESS_TERMINATE);
        let error = handle.err().unwrap();
        let process = describe(pid, name);
        let same_error = check_signal(&process, Signal::KILL).unwrap_err();
        assert_eq!(same_error.to_string(), error.to_string());
        // It depends on the user whether it helps to try again as Administrator.
        if DebugPrivilege::turn_on().is_some() {
            assert!(error.to_string().ends_with("not even for Administrators"));
            assert_eq!(process.role, Role::System);
        } else {
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            assert_eq!(process.role, Role::OutOfReach);
        }
    }

    #[test]
    fn a_thread_can_have_other_permissions() {
        // SAFETY: this has no requirements.
        assert_ne!(unsafe { ImpersonateSelf(SecurityImpersonation) }, FALSE);
        assert!(DebugPrivilege::turn_on().is_none());
        assert!(thread_token().is_ok());

        // SAFETY: as above.
        assert_ne!(unsafe { RevertToSelf() }, FALSE);
        drop(DebugPrivilege::turn_on());
        assert!(thread_token().is_err());
    }

    #[test]
    fn sockets_can_have_the_id_of_another_process() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let entries = list_sockets().unwrap();
        let entry = entries.iter().find(|entry| entry.port == port).unwrap();
        let listed = list_processes().unwrap();
        let this = describe(entry.pid, listed[&entry.pid].name.clone());
        assert_eq!(this.pid, std::process::id());
        let now = now();
        assert!(entry.can_belong_to(&this, now), "{entry:?} {this:?}");

        // Another process had this ID, and opened the socket a while ago.
        let former = Entry {
            opened: this.started - 5 * SECOND,
            ..*entry
        };
        assert!(!former.can_belong_to(&this, now));

        // Windows doesn't tell all times, and this ID always belongs to the same process.
        let unknown = Process {
            started: 0,
            ..this.clone()
        };
        assert!(former.can_belong_to(&unknown, now));
        assert!(
            Entry {
                opened: 0,
                ..*entry
            }
            .can_belong_to(&this, now)
        );
        let system = describe(SYSTEM_PID, listed[&SYSTEM_PID].name.clone());
        assert!(
            Entry {
                opened: 1,
                ..*entry
            }
            .can_belong_to(&system, now)
        );
    }

    #[test]
    fn the_opener_of_a_socket_can_be_gone() {
        let entry = Entry {
            port: 5000,
            protocol: Protocol::Tcp,
            pid: 42,
            opened: 100 * SECOND,
        };
        // Each process has an ID, the one of its parent, and the time of its start. This returns
        // the process that has the socket, or those that could have it.
        let name = |pid| match pid {
            55 => "conhost.exe".to_string(),
            _ => "python.exe".to_string(),
        };
        let find_owner_in = |processes: &[(u32, u32, u64)], role: Role| {
            let listed = processes.iter().map(|(pid, parent, _)| {
                let (name, parent) = (name(*pid), *parent);
                (*pid, ListedProcess { name, parent })
            });
            let mut find_process = |pid| {
                let process = processes.iter().find(|process| process.0 == pid)?;
                Some(Process {
                    pid,
                    name: name(pid),
                    started: process.2 * SECOND,
                    role,
                })
            };
            match find_owner(&entry, &listed.collect(), &mut find_process) {
                Owner::Process(process) => Ok(process.pid),
                Owner::Hidden { candidates, .. } => {
                    Err(candidates.into_iter().map(|heir| heir.pid).collect())
                }
            }
        };
        let owner = |processes: &[(u32, u32, u64)]| find_owner_in(processes, Role::Program);
        let children = [(53, 42, 101), (52, 42, 99), (55, 42, 100)];
        assert_eq!(owner(&[&children[..], &[(42, 1, 90)]].concat()), Ok(42));
        assert_eq!(owner(&children), Err(vec![52, 53]));
        // Another process has the ID now, and has started one itself. It can be a part of
        // Windows, such as an svchost.
        let successor = [(42, 1, 200), (54, 42, 201)];
        let processes = [&children[..], &successor].concat();
        for role in [Role::Program, Role::System] {
            assert_eq!(find_owner_in(&processes, role), Err(vec![52, 53]));
        }
        // These were started by another process, or before the socket was opened. The times
        // aren't exact.
        assert_eq!(owner(&[(50, 1, 101), (51, 42, 98)]), Err(vec![]));
    }

    #[test]
    fn the_clock_can_be_set_back() {
        let entry = |opened| Entry {
            port: 3000,
            protocol: Protocol::Tcp,
            pid: 42,
            opened: opened * SECOND,
        };
        let process = |started| Process {
            pid: 42,
            started: started * SECOND,
            name: "node.exe".into(),
            role: Role::Program,
        };
        // It's 1000 now. What's later is from before the clock was set back.
        for (started, opened, expected) in [
            (500, 600, true),
            (600, 500, false),
            // It was set back after both, so the times still tell the order.
            (2000, 2100, true),
            (2100, 2000, false),
            // It was set back in between, or after both. A server that was started at 500 and
            // opened its port at 2000 must not be confused with another process.
            (2000, 500, true),
            (500, 2000, true),
            // The times aren't exact.
            (501, 500, true),
            (502, 500, false),
            (1001, 900, false),
        ] {
            let result = entry(opened).can_belong_to(&process(started), 1000 * SECOND);
            assert_eq!(result, expected, "started {started}, opened {opened}");
        }
    }

    #[test]
    fn tables_can_be_parsed() {
        // Each row is a number for each field, and the port is in the order of networks. The
        // time consists of two numbers. The last 32 numbers, or 33 for UDP, don't matter.
        let table = |rows: &[&[u32]], count: u32, rest: usize| -> Vec<u8> {
            let mut numbers = vec![count, 0];
            for row in rows {
                numbers.extend_from_slice(row);
                numbers.extend(std::iter::repeat_n(9, rest));
            }
            numbers.into_iter().flat_map(u32::to_ne_bytes).collect()
        };
        let port = |port: u16| u32::from(port.to_be());
        let entry = |port, protocol, pid, opened| Entry {
            port,
            protocol,
            pid,
            opened,
        };

        let localhost = u32::from_ne_bytes([127, 0, 0, 1]);
        let tcp4 = table(
            &[
                &[2, localhost, port(8080), 0, 0, 42, 5, 1],
                &[2, 0, port(80), 0, 0, 4, 6, 0],
                // This belongs to nobody, and the last row is unused.
                &[2, 0, port(81), 0, 0, 0, 0, 0],
                &[9, 9, 9, 9, 9, 9, 9, 9],
            ],
            3,
            32,
        );
        assert_eq!(
            parse_table(&tcp4, Protocol::Tcp, Layout::TCP4),
            [
                entry(8080, Protocol::Tcp, 42, (1 << 32) + 5),
                entry(80, Protocol::Tcp, 4, 6)
            ]
        );
        let row = [0, 0, 0, 0, 0, port(443), 0, 0, 0, 0, 0, 0, 2, 7, 5, 0];
        assert_eq!(
            parse_table(&table(&[&row], 1, 32), Protocol::Tcp, Layout::TCP6),
            [entry(443, Protocol::Tcp, 7, 5)]
        );
        // There is a gap in front of the time. The flags are behind it, and the last one says
        // that this isn't a client.
        let udp4 = table(
            &[
                &[0, port(5353), 8, 0, 5, 0, 1],
                &[0, port(50001), 8, 0, 5, 0, 0],
                &[0, port(50002), 8, 0, 5, 0, 2],
                &[0, port(67), 8, 0, 5, 0, 3],
            ],
            4,
            33,
        );
        assert_eq!(
            parse_table(&udp4, Protocol::Udp, Layout::UDP4),
            [5353, 67].map(|port| entry(port, Protocol::Udp, 8, 5))
        );
        let udp6 = table(
            &[
                &[0, 0, 0, 0, 0, port(50001), 9, 0, 5, 0, 0],
                &[0, 0, 0, 0, 0, port(53), 9, 0, 5, 0, 1],
            ],
            2,
            33,
        );
        assert_eq!(
            parse_table(&udp6, Protocol::Udp, Layout::UDP6),
            [entry(53, Protocol::Udp, 9, 5)]
        );

        // The buffer is shorter than it should be.
        assert_eq!(parse_table(&[], Protocol::Tcp, Layout::TCP4), []);
        let cut = &tcp4[..2 * size_of::<MIB_TCPROW_OWNER_MODULE>()];
        assert_eq!(parse_table(cut, Protocol::Tcp, Layout::TCP4).len(), 1);
    }

    #[test]
    fn tables_can_grow() {
        let calls = std::cell::Cell::new(0);
        let table = read_table(|_, size| {
            calls.set(calls.get() + 1);
            if *size < 40_000 {
                *size += 16_000;
                ERROR_INSUFFICIENT_BUFFER
            } else {
                NO_ERROR
            }
        });
        assert!(table.unwrap().len() >= 40_000);
        assert_eq!(calls.get(), 3);

        let error = read_table(|_, _| 5).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }
}
