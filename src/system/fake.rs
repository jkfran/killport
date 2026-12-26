//! A simulated computer for tests. Its clock only moves when killport waits.

use super::{
    Container, Owner, Process, Protocol, PublishedContainer, PublishedPort, Role, Socket, System,
    role_of_program,
};
use crate::Signal;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::rc::Rc;
use std::time::{Duration, Instant};

type Endpoint = (u16, Protocol);
type Reaction = Rc<dyn Fn(&mut State, Signal)>;
type Event = Box<dyn FnOnce(&mut State)>;

pub(crate) fn tcp(port: u16) -> Endpoint {
    (port, Protocol::Tcp)
}

pub(crate) fn udp(port: u16) -> Endpoint {
    (port, Protocol::Udp)
}

pub(crate) struct Computer {
    state: RefCell<State>,
    start: Instant,
}

/// What is running on the computer at the moment.
#[derive(Default)]
pub(crate) struct State {
    clock: Duration,
    processes: Vec<Process>,
    containers: Vec<PublishedContainer>,
    sockets: Vec<Socket>,
    /// What the processes and containers do when they get a signal. Those that aren't here
    /// end if the signal is meant for that.
    reactions: HashMap<String, Reaction>,
    /// What is going to happen, and when.
    events: Vec<(Duration, Event)>,
    signals: Vec<String>,
    questions_to_docker: usize,
    is_podman: bool,
    docker_error: Option<ErrorKind>,
    details_error: Option<ErrorKind>,
    socket_error: Option<ErrorKind>,
}

impl State {
    /// Starts a process that listens on some ports.
    pub fn start<const N: usize>(&mut self, pid: u32, name: &str, ports: [Endpoint; N]) {
        let process = Process {
            pid,
            name: name.to_string(),
            started: self.clock.as_millis() as u64,
            role: role_of_program(name),
        };
        self.processes.push(process);
        for port in ports {
            self.listen(pid, port);
        }
    }

    /// Makes a process listen on another port.
    pub fn listen(&mut self, pid: u32, (port, protocol): Endpoint) {
        let mut processes = self.processes.iter();
        let process = processes.find(|process| process.pid == pid).unwrap();
        self.sockets.push(Socket {
            port,
            protocol,
            owner: Owner::Process(process.clone()),
        });
    }

    /// Adds a socket of a process that the system doesn't show. killport runs as the user "me".
    pub fn hide(&mut self, user: &str, (port, protocol): Endpoint) {
        self.sockets.push(Socket {
            port,
            protocol,
            owner: Owner::Hidden {
                user: Some(user.to_string()),
                needs_permission: true,
                candidates: vec![],
                is_foreign: user != "root" && user != "me",
            },
        });
    }

    /// Adds a socket of a process that nobody can find, not even with more permissions. It can
    /// be one of `candidates`.
    pub fn lose<const N: usize>(&mut self, (port, protocol): Endpoint, candidates: [u32; N]) {
        let processes = self.processes.iter();
        let candidates = processes.filter(|process| candidates.contains(&process.pid));
        self.sockets.push(Socket {
            port,
            protocol,
            owner: Owner::Hidden {
                user: None,
                needs_permission: false,
                candidates: candidates.cloned().collect(),
                is_foreign: false,
            },
        });
    }

    /// Makes a process one that the user isn't allowed to end.
    pub fn put_out_of_reach(&mut self, pid: u32) {
        self.set_role(pid, Role::OutOfReach);
    }

    /// Makes a process one that got its sockets from another user.
    pub fn make_stranger(&mut self, pid: u32) {
        self.set_role(pid, Role::Stranger);
    }

    fn set_role(&mut self, pid: u32, role: Role) {
        for socket in &mut self.sockets {
            if let Owner::Process(process) = &mut socket.owner
                && process.pid == pid
            {
                process.role = role;
            }
        }
    }

    /// Starts a container that publishes some ports.
    pub fn publish<const N: usize>(&mut self, name: &str, ports: [Endpoint; N]) {
        self.publish_on("0.0.0.0", name, ports);
    }

    /// Starts a container that publishes some ports, but in another network than the one that
    /// killport uses.
    pub fn publish_elsewhere<const N: usize>(&mut self, name: &str, ports: [Endpoint; N]) {
        self.publish_on("0.0.0.0", name, ports);
        self.containers.last_mut().unwrap().is_elsewhere = true;
    }

    /// Starts a container that publishes some ports of an address.
    pub fn publish_on<const N: usize>(&mut self, address: &str, name: &str, ports: [Endpoint; N]) {
        self.containers.push(PublishedContainer {
            container: Container {
                id: format!("id of {name}"),
                name: name.to_string(),
            },
            ports: ports
                .map(|(port, protocol)| PublishedPort {
                    address: address.to_string(),
                    port,
                    protocol,
                })
                .into(),
            is_elsewhere: false,
        });
    }

    /// Ends a process, or a container.
    pub fn end(&mut self, name_or_pid: impl ToString) {
        let id = name_or_pid.to_string();
        self.processes
            .retain(|process| process.pid.to_string() != id);
        self.containers.retain(|c| c.container.name != id);
        self.sockets.retain(|socket| match &socket.owner {
            Owner::Process(process) => process.pid.to_string() != id,
            Owner::Hidden { .. } => true,
        });
    }

    /// Closes a port, no matter who uses it.
    pub fn close(&mut self, port: u16) {
        self.sockets.retain(|socket| socket.port != port);
    }

    /// Sets what a process or container does when it gets a signal.
    pub fn react(
        &mut self,
        name_or_pid: impl ToString,
        reaction: impl Fn(&mut Self, Signal) + 'static,
    ) {
        self.reactions
            .insert(name_or_pid.to_string(), Rc::new(reaction));
    }

    /// Makes something happen later.
    pub fn later(&mut self, milliseconds: u64, event: impl FnOnce(&mut Self) + 'static) {
        let time = self.clock + Duration::from_millis(milliseconds);
        self.events.push((time, Box::new(event)));
    }

    /// Makes the list of containers only have the first one of several neighbouring ports.
    pub fn use_podman(&mut self) {
        self.is_podman = true;
    }

    pub fn break_docker(&mut self, error: ErrorKind) {
        self.docker_error = Some(error);
    }

    /// Makes Docker fail when it's asked for the details of containers.
    pub fn break_details(&mut self, error: ErrorKind) {
        self.details_error = Some(error);
    }

    pub fn break_sockets(&mut self, error: ErrorKind) {
        self.socket_error = Some(error);
    }

    fn signal(&mut self, name_or_pid: String, signal: Signal) {
        self.signals.push(format!("{name_or_pid} {signal}"));
        match self.reactions.get(&name_or_pid) {
            Some(reaction) => reaction.clone()(self, signal),
            None if signal.ends_program() => self.end(name_or_pid),
            None => {}
        }
    }
}

impl Computer {
    pub fn new(set_up: impl FnOnce(&mut State)) -> Self {
        let mut state = State::default();
        set_up(&mut state);
        Self {
            state: RefCell::new(state),
            start: Instant::now(),
        }
    }

    pub fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.borrow_mut());
    }

    /// Returns all signals that were sent, in the form "42 SIGKILL".
    pub fn signals(&self) -> Vec<String> {
        self.state.borrow().signals.clone()
    }

    /// Returns for how long killport has waited, in milliseconds.
    pub fn clock(&self) -> u128 {
        self.state.borrow().clock.as_millis()
    }

    pub fn questions_to_docker(&self) -> usize {
        self.state.borrow().questions_to_docker
    }

    fn ask_docker(&self) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.questions_to_docker += 1;
        state.docker_error.map_or(Ok(()), |error| Err(error.into()))
    }
}

impl System for Computer {
    fn find_sockets(&self, is_wanted: &dyn Fn(u16) -> bool) -> Result<Vec<Socket>> {
        let state = self.state.borrow();
        if let Some(error) = state.socket_error {
            return Err(error.into());
        }
        let wanted = state.sockets.iter().filter(|socket| is_wanted(socket.port));
        Ok(wanted.cloned().collect())
    }

    fn list_containers(&self) -> Result<Vec<PublishedContainer>> {
        self.ask_docker()?;
        let state = self.state.borrow();
        let mut containers = state.containers.clone();
        if state.is_podman {
            for PublishedContainer { ports, .. } in &mut containers {
                let all = ports.clone();
                ports.retain(|port| {
                    let mut others = all.iter();
                    !others.any(|p| (p.port + 1, p.protocol) == (port.port, port.protocol))
                });
            }
        }
        Ok(containers)
    }

    fn complete_ports(&self, containers: &mut [PublishedContainer]) -> Result<()> {
        self.ask_docker()?;
        let state = self.state.borrow();
        if let Some(error) = state.details_error {
            return Err(error.into());
        }
        for published in containers {
            let mut known = state.containers.iter();
            let known = known.find(|known| known.container == published.container);
            published.ports = known.unwrap().ports.clone();
        }
        Ok(())
    }

    fn check_signal(&self, process: &Process, _: Signal) -> Result<()> {
        if process.name == "protected" {
            return Err(Error::from(ErrorKind::PermissionDenied));
        }
        Ok(())
    }

    fn signal_process(&self, process: &Process, signal: Signal) -> Result<()> {
        if self.is_process_running(process) {
            self.check_signal(process, signal)?;
            let mut state = self.state.borrow_mut();
            state.signal(process.pid.to_string(), signal);
        }
        Ok(())
    }

    fn signal_container(&self, container: &Container, signal: Option<Signal>) -> Result<()> {
        self.ask_docker()?;
        if self.is_container_running(container)? {
            // All containers here are set up to stop with this signal.
            let signal = signal.unwrap_or(Signal::QUIT);
            let mut state = self.state.borrow_mut();
            state.signal(container.name.clone(), signal);
        }
        Ok(())
    }

    fn is_process_running(&self, process: &Process) -> bool {
        let state = self.state.borrow();
        state.processes.iter().any(|known| known.is_same(process))
    }

    fn is_container_running(&self, container: &Container) -> Result<bool> {
        self.ask_docker()?;
        let state = self.state.borrow();
        Ok(state
            .containers
            .iter()
            .any(|c| c.container.id == container.id))
    }

    fn now(&self) -> Instant {
        self.start + self.state.borrow().clock
    }

    fn sleep(&self, duration: Duration) {
        let mut state = self.state.borrow_mut();
        let end = state.clock + duration;
        while let Some(next) = (0..state.events.len())
            .filter(|i| state.events[*i].0 <= end)
            .min_by_key(|i| state.events[*i].0)
        {
            let (time, event) = state.events.remove(next);
            state.clock = time;
            event(&mut state);
        }
        state.clock = end;
    }
}
