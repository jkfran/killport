//! Kills what uses a port, and checks whether that worked.

use crate::Signal;
use crate::find::{Found, Listener, Refusal, Search, Service};
use crate::system::{Owner, System};
use log::warn;
use std::fmt;
use std::io::{self, ErrorKind};
use std::time::Duration;

/// How long something gets to stop. Servers often finish open requests first.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// The same for signals that aren't meant to end a program. It's shorter, because most
/// programs just keep running then.
const OTHER_SIGNAL_TIMEOUT: Duration = Duration::from_secs(1);

/// How long the port of a container can stay open after the container is gone. What forwards
/// it can take a few seconds to notice.
const FORWARDER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the system can take to show who has a socket, or to close it.
const HIDDEN_TIMEOUT: Duration = Duration::from_secs(1);

/// How to kill something. The default is to send a `SIGKILL`.
///
/// ```
/// use killport::{KillOptions, Method};
///
/// let mut options = KillOptions::default();
/// options.method = Method::Graceful;
/// ```
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct KillOptions {
    /// What to do.
    pub method: Method,
    /// How long to wait until everything has stopped. The default is 5 seconds, or 1 second
    /// for signals that aren't meant to end a program.
    ///
    /// With 0, killport only sends the signal, and doesn't check whether that had an effect.
    /// That makes no sense for [`Method::Graceful`]: the `SIGKILL` follows immediately then.
    pub timeout: Option<Duration>,
    /// Only find out what would happen, without sending a signal. The results are the ones that
    /// can be expected then.
    pub dry_run: bool,
}

/// A way to kill something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Method {
    /// Send a signal.
    ///
    /// Windows has no signals. A process ends immediately if the signal is meant for that.
    /// It's an error otherwise.
    Signal(Signal),
    /// Ask for it with a `SIGTERM`, or with the signal that a container is set up to stop
    /// with. What is still running after the timeout gets a `SIGKILL`.
    ///
    /// Processes on Windows can't be asked. They end immediately.
    Graceful,
}

impl Default for Method {
    fn default() -> Self {
        Self::Signal(Signal::KILL)
    }
}

impl KillOptions {
    fn timeout(&self) -> Duration {
        self.timeout.unwrap_or(match self.method {
            Method::Signal(signal) if !signal.ends_program() => OTHER_SIGNAL_TIMEOUT,
            _ => DEFAULT_TIMEOUT,
        })
    }

    /// Whether the ports should be free afterwards.
    fn frees_ports(&self) -> bool {
        match self.method {
            Method::Signal(signal) => signal.ends_program() && !self.timeout().is_zero(),
            Method::Graceful => true,
        }
    }
}

/// What happened to a process or container on a port.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct KillResult {
    /// The process or container.
    pub listener: Listener,
    /// What happened to it.
    pub result: Result<Outcome, KillError>,
}

/// What a signal did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Outcome {
    /// It's gone.
    Killed,
    /// It has closed the port, but it's still running. If it's a [`Service::Hidden`], the
    /// system doesn't tell whether it is.
    StoppedListening,
    /// It got the signal, but it's still running. That's fine, because the signal isn't one
    /// that is meant to end a program, or because the timeout is 0.
    Signaled,
}

/// Why something still uses a port.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KillError {
    /// It never got a signal, because there is a reason not to kill it.
    Refused(Refusal),
    /// It wasn't possible to send the signal, or to find out what it did.
    Failed {
        /// What kind of error it was.
        kind: ErrorKind,
        /// What the system or the container runtime says about it.
        message: String,
    },
    /// It got the signal, but it's still running.
    StillRunning {
        /// The signal.
        signal: Signal,
        /// How long ago that was.
        waited: Duration,
    },
    /// It didn't get a signal, because it only showed up afterwards. Maybe something starts it
    /// again whenever it ends.
    InUseAgain,
}

impl fmt::Display for KillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KillError::Refused(refusal) => refusal.fmt(f),
            KillError::Failed { message, .. } => f.write_str(message),
            KillError::StillRunning { signal, waited } => write!(
                f,
                "it's still running {} after it got a {signal}",
                Seconds(*waited)
            ),
            KillError::InUseAgain => f.write_str("it uses the port now"),
        }
    }
}

impl std::error::Error for KillError {}

impl From<io::Error> for KillError {
    fn from(error: io::Error) -> Self {
        KillError::Failed {
            kind: error.kind(),
            message: error.to_string(),
        }
    }
}

/// Displays a duration in seconds.
struct Seconds(Duration);

impl fmt::Display for Seconds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seconds = self.0.as_secs_f64();
        let unit = if seconds == 1.0 { "second" } else { "seconds" };
        write!(f, "{seconds} {unit}")
    }
}

/// Kills everything that was found, and checks whether the ports are free afterwards.
pub(crate) fn kill<S: System>(
    search: &mut Search<S>,
    found: &Found,
    options: &KillOptions,
) -> Vec<KillResult> {
    let mut results = kill_listeners(search.system, &found.listeners, options);
    let is_changed = |result: &KillResult| {
        matches!(
            result.result,
            Ok(Outcome::Killed | Outcome::StoppedListening)
        )
    };
    if options.dry_run || !options.frees_ports() || !results.iter().any(is_changed) {
        return results;
    }

    let now = match look_again(search, found) {
        Ok(now) => now.listeners,
        Err(e) => {
            warn!("Can't check whether the ports are free now: {e}");
            return results;
        }
    };

    for KillResult { listener, result } in &mut results {
        let is_there = now.iter().any(|other| other.is_same(listener));
        if is_there && *result == Ok(Outcome::StoppedListening) {
            *result = Err(KillError::InUseAgain);
        }
        // It isn't there if killport can't look for containers anymore.
        let is_unknown =
            matches!(listener.service, Service::Container(_)) && search.is_runtime_broken;
        // It can have left on its own, for example because the main process of a server did.
        if !is_there && !is_unknown && result.is_err() {
            *result = Ok(outcome_without_port(search.system, &listener.service));
        }
    }
    // Something else can have taken over a port.
    for listener in now {
        let is_known = results
            .iter()
            .any(|known| known.listener.is_same(&listener) && known.result != Ok(Outcome::Killed));
        if !is_known {
            let error = match listener.refusal {
                Some(refusal) => KillError::Refused(refusal),
                None => KillError::InUseAgain,
            };
            results.push(KillResult {
                listener,
                result: Err(error),
            });
        }
    }
    results.sort_by_key(|result| result.listener.port);
    results
}

/// Returns what happened to something that doesn't use the port anymore.
fn outcome_without_port(system: &impl System, service: &Service) -> Outcome {
    match service {
        Service::Process(process) if system.is_process_running(process) => {
            Outcome::StoppedListening
        }
        Service::Hidden { .. } => Outcome::StoppedListening,
        Service::Process(_) | Service::Container(_) => Outcome::Killed,
    }
}

/// Looks at the ports again, once everything that is about to leave them had time for that.
fn look_again<S: System>(search: &mut Search<S>, before: &Found) -> io::Result<Found> {
    let mut pauses = Pauses::start(search.system);
    loop {
        let now = search.look()?;
        // The container is gone, but what forwards its port isn't yet.
        let mut forwarders = before.forwarders.iter();
        let is_forwarder_left = forwarders
            .any(|socket| now.sockets.contains(socket) && !now.forwarders.contains(socket));
        // While a process ends, the system can stop showing it before it closes the socket.
        let is_newly_hidden = now.listeners.iter().any(|listener| {
            matches!(listener.service, Service::Hidden { .. })
                && !before.listeners.iter().any(|other| other.is_same(listener))
        });
        let limit = if is_forwarder_left {
            FORWARDER_TIMEOUT
        } else if is_newly_hidden {
            HIDDEN_TIMEOUT
        } else {
            return Ok(now);
        };
        if !pauses.next(limit) {
            return Ok(now);
        }
    }
}

/// Kills listeners that were found some time ago. Those that have closed their port since then
/// are left alone.
pub(crate) fn kill_earlier_ones<S: System>(
    system: &S,
    listeners: &[Listener],
    options: &KillOptions,
) -> Vec<KillResult> {
    let is_listening = still_listening(system, listeners);
    let (current, others): (Vec<_>, Vec<_>) = listeners.iter().cloned().partition(is_listening);
    let mut results = kill_listeners(system, &current, options);
    results.extend(others.into_iter().map(|listener| KillResult {
        result: Ok(outcome_without_port(system, &listener.service)),
        listener,
    }));
    results.sort_by_key(|result| listeners.iter().position(|l| *l == result.listener));
    results
}

/// Kills some listeners, and waits until they are gone.
fn kill_listeners<S: System>(
    system: &S,
    listeners: &[Listener],
    options: &KillOptions,
) -> Vec<KillResult> {
    if options.dry_run {
        return rehearse(system, listeners, options);
    }

    // A program can use several ports, but it should only get one signal.
    let mut targets: Vec<Target> = vec![];
    for Listener { service, .. } in listeners.iter().filter(|l| l.refusal.is_none()) {
        if !targets.iter().any(|target| target.service.is_same(service)) {
            targets.push(Target {
                service,
                state: State::Running,
            });
        }
    }
    // Docker takes its time to answer, so the containers come last.
    targets.sort_by_key(|target| matches!(target.service, Service::Container(_)));

    let mut waited = options.timeout();
    let signal = match options.method {
        Method::Signal(signal) => {
            send(system, &mut targets, Some(signal));
            wait(system, &mut targets, waited);
            signal
        }
        Method::Graceful => {
            send(system, &mut targets, None);
            wait(system, &mut targets, waited);
            send(system, &mut targets, Some(Signal::KILL));
            waited = waited.max(DEFAULT_TIMEOUT);
            wait(system, &mut targets, waited);
            Signal::KILL
        }
    };

    let is_running = targets.iter().any(Target::is_running);
    let is_listening = is_running.then(|| still_listening(system, listeners));
    let result_of = |listener: &Listener| {
        let mut targets = targets.iter();
        let target = targets.find(|target| target.service.is_same(&listener.service));
        // It's a target if any of its ports is a reason to kill it.
        if let (None, Some(refusal)) = (target, listener.refusal) {
            return Err(KillError::Refused(refusal));
        }
        match target.map(|target| &target.state) {
            Some(State::Failed(error)) => Err(error.clone()),
            Some(State::Running) if !options.frees_ports() => Ok(Outcome::Signaled),
            Some(State::Running) => match &is_listening {
                Some(is_listening) if !is_listening(listener) => Ok(Outcome::StoppedListening),
                _ => Err(KillError::StillRunning { signal, waited }),
            },
            Some(State::Gone) | None => Ok(Outcome::Killed),
        }
    };
    let results = listeners.iter().map(|listener| KillResult {
        listener: listener.clone(),
        result: result_of(listener),
    });
    results.collect()
}

/// Finds out what would happen to some listeners.
fn rehearse(
    system: &impl System,
    listeners: &[Listener],
    options: &KillOptions,
) -> Vec<KillResult> {
    let signal = match options.method {
        Method::Signal(signal) => signal,
        Method::Graceful => Signal::TERM,
    };
    let result_of = |listener: &Listener| {
        let mut others = listeners.iter().filter(|other| other.refusal.is_none());
        let is_target = others.any(|other| other.service.is_same(&listener.service));
        if let (false, Some(refusal)) = (is_target, listener.refusal) {
            return Err(KillError::Refused(refusal));
        }
        match &listener.service {
            Service::Process(process) => system.check_signal(process, signal),
            Service::Container(_) => Ok(()),
            Service::Hidden { .. } => Err(ErrorKind::PermissionDenied.into()),
        }?;
        Ok(if options.frees_ports() {
            Outcome::Killed
        } else {
            Outcome::Signaled
        })
    };
    let results = listeners.iter().map(|listener| KillResult {
        listener: listener.clone(),
        result: result_of(listener),
    });
    results.collect()
}

/// Something that gets a signal.
struct Target<'a> {
    service: &'a Service,
    state: State,
}

enum State {
    Running,
    Gone,
    Failed(KillError),
}

impl Target<'_> {
    fn is_running(&self) -> bool {
        matches!(self.state, State::Running)
    }
}

/// Sends `signal` to all targets that are still running, or else the one that asks them to
/// stop.
///
/// They all get it before killport waits for any of them, because they can belong together,
/// like a server and its workers.
fn send(system: &impl System, targets: &mut [Target], signal: Option<Signal>) {
    for target in targets.iter_mut().filter(|target| target.is_running()) {
        let result = match target.service {
            Service::Process(process) => {
                system.signal_process(process, signal.unwrap_or(Signal::TERM))
            }
            Service::Container(container) => system.signal_container(container, signal),
            Service::Hidden { .. } => Err(ErrorKind::PermissionDenied.into()),
        };
        if let Err(e) = result {
            target.state = State::Failed(e.into());
        }
    }
}

/// Waits until all targets are gone, or until the time is up.
fn wait(system: &impl System, targets: &mut [Target], limit: Duration) {
    let mut pauses = Pauses::start(system);
    loop {
        for target in targets.iter_mut().filter(|target| target.is_running()) {
            let is_running = match target.service {
                Service::Process(process) => Ok(system.is_process_running(process)),
                Service::Container(container) => system.is_container_running(container),
                Service::Hidden { .. } => Ok(true),
            };
            target.state = match is_running {
                Ok(true) => State::Running,
                Ok(false) => State::Gone,
                Err(e) => State::Failed(e.into()),
            };
        }
        if !targets.iter().any(Target::is_running) || !pauses.next(limit) {
            return;
        }
    }
}

/// Finds out which listeners still have their port open. Servers often close it before they
/// finish open requests.
fn still_listening<S: System>(
    system: &S,
    listeners: &[Listener],
) -> impl Fn(&Listener) -> bool + use<S> {
    let is_wanted = |port| listeners.iter().any(|listener| listener.port == port);
    let sockets = system.find_sockets(&is_wanted).ok();
    move |listener| {
        let Service::Process(process) = &listener.service else {
            // The ports of a container are open for as long as it runs.
            return true;
        };
        sockets.as_ref().is_none_or(|sockets| {
            sockets.iter().any(|socket| {
                socket.port == listener.port
                    && match &socket.owner {
                        Owner::Process(owner) => owner.is_same(process),
                        // It can be the same process.
                        Owner::Hidden { .. } => true,
                    }
            })
        })
    }
}

/// Waits for something, with pauses that get longer.
struct Pauses<'a, S> {
    system: &'a S,
    started: std::time::Instant,
    pause: Duration,
}

impl<'a, S: System> Pauses<'a, S> {
    fn start(system: &'a S) -> Self {
        Self {
            system,
            started: system.now(),
            pause: Duration::from_millis(5),
        }
    }

    /// Waits for a moment. Returns `false` if the time is up.
    fn next(&mut self, limit: Duration) -> bool {
        let left = limit.saturating_sub(self.system.now() - self.started);
        self.system.sleep(self.pause.min(left));
        self.pause = (self.pause * 2).min(Duration::from_millis(100));
        !left.is_zero()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::{Computer, tcp, udp};
    use crate::{Mode, PortRange, Protocol};

    fn with_signal(signal: Signal) -> KillOptions {
        KillOptions {
            method: Method::Signal(signal),
            ..Default::default()
        }
    }

    fn graceful() -> KillOptions {
        KillOptions {
            method: Method::Graceful,
            ..Default::default()
        }
    }

    /// Kills everything on all ports. Returns one line for each result.
    fn kill_all(computer: &Computer, mode: Mode, options: &KillOptions) -> Vec<String> {
        let mut search = Search::new(computer, vec![PortRange::ALL], mode);
        let found = search.look().unwrap();
        describe(&kill(&mut search, &found, options))
    }

    fn describe(results: &[KillResult]) -> Vec<String> {
        let line = |KillResult { listener, result }: &KillResult| {
            let result = match result {
                Ok(outcome) => format!("{outcome:?}"),
                Err(e) => format!("{e:?}"),
            };
            format!("{} {}: {result}", listener.port, listener.service)
        };
        results.iter().map(line).collect()
    }

    #[test]
    fn everything_is_killed_once() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000), udp(3000), tcp(3001)]);
            now.start(43, "node", [tcp(3000)]);
            now.publish("db", [tcp(5432), tcp(5433)]);
            now.start(7, "docker-proxy", [tcp(5432), tcp(5433)]);
            now.react("db", |now, _| {
                now.end("db");
                now.end(7);
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &KillOptions::default()),
            [
                "3000 process 'node' (PID 42): Killed",
                "3000 process 'node' (PID 43): Killed",
                "3001 process 'node' (PID 42): Killed",
                "5432 container 'db': Killed",
                "5433 container 'db': Killed",
            ]
        );
        let signals = ["42 SIGKILL", "43 SIGKILL", "db SIGKILL"];
        assert_eq!(computer.signals(), signals);
        assert_eq!(computer.clock(), 0);
    }

    #[test]
    fn nothing_happens_if_nothing_is_found() {
        let computer = Computer::new(|now| now.start(42, "node", [tcp(3000)]));
        let mode = Mode::Container;
        assert_eq!(kill_all(&computer, mode, &KillOptions::default()), [""; 0]);
        assert_eq!(computer.signals(), [""; 0]);
    }

    #[test]
    fn all_get_the_signal_before_the_waiting() {
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(80)]);
            for pid in [42, 43] {
                now.start(pid, "node", [tcp(3000)]);
                now.react(pid, move |now, _| now.later(2000, move |now| now.end(pid)));
            }
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &with_signal(Signal::TERM)),
            [
                "80 container 'web': Killed",
                "3000 process 'node' (PID 42): Killed",
                "3000 process 'node' (PID 43): Killed",
            ]
        );
        // Docker takes its time to answer, so the processes don't wait for it.
        assert_eq!(
            computer.signals(),
            ["42 SIGTERM", "43 SIGTERM", "web SIGTERM"]
        );
        assert!((2000..2100).contains(&computer.clock()));
    }

    #[test]
    fn a_failure_does_not_stop_the_rest() {
        let computer = Computer::new(|now| {
            now.start(41, "protected", [tcp(80)]);
            now.start(42, "node", [tcp(3000)]);
        });
        let results = kill_all(&computer, Mode::Auto, &KillOptions::default());
        assert!(results[0].starts_with("80 process 'protected' (PID 41): Failed"));
        assert!(results[0].contains("PermissionDenied"));
        assert_eq!(results[1..], ["3000 process 'node' (PID 42): Killed"]);
    }

    #[test]
    fn it_can_be_unknown_whether_a_port_is_open() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            now.react(42, |now, _| now.break_sockets(ErrorKind::Other));
        });
        // So it's no success if the process has only got a signal.
        assert_eq!(
            kill_all(&computer, Mode::Process, &with_signal(Signal::TERM)),
            ["3000 process 'node' (PID 42): StillRunning { signal: SIGTERM, waited: 5s }"]
        );
    }

    #[test]
    fn it_can_be_rehearsed() {
        let without_waiting = KillOptions {
            timeout: Some(Duration::ZERO),
            ..Default::default()
        };
        for (mut options, expected) in [
            (KillOptions::default(), "Killed"),
            (graceful(), "Killed"),
            (with_signal(Signal::HUP), "Signaled"),
            (without_waiting, "Signaled"),
        ] {
            let computer = Computer::new(|now| {
                now.start(1, "systemd", [tcp(22)]);
                now.start(41, "protected", [tcp(80)]);
                now.start(42, "node", [tcp(3000), tcp(3001)]);
                now.publish("db", [tcp(5432)]);
            });
            options.dry_run = true;
            let results = kill_all(&computer, Mode::Auto, &options);
            assert_eq!(results[0], "22 process 'systemd' (PID 1): Refused(System)");
            assert!(results[1].starts_with("80 process 'protected' (PID 41): Failed"));
            assert_eq!(
                results[2..],
                [
                    format!("3000 process 'node' (PID 42): {expected}"),
                    format!("3001 process 'node' (PID 42): {expected}"),
                    format!("5432 container 'db': {expected}"),
                ]
            );
            assert_eq!(computer.signals(), [""; 0]);
            assert_eq!(computer.clock(), 0);
        }
    }

    #[test]
    fn slow_programs_need_a_longer_timeout() {
        let computer = || {
            Computer::new(|now| {
                now.start(42, "node", [tcp(3000)]);
                now.react(42, |now, _| now.later(8000, |now| now.end(42)));
            })
        };
        let mut options = with_signal(Signal::TERM);
        let impatient = computer();
        assert_eq!(
            kill_all(&impatient, Mode::Auto, &options),
            ["3000 process 'node' (PID 42): StillRunning { signal: SIGTERM, waited: 5s }"]
        );
        assert_eq!(impatient.clock(), 5000);

        options.timeout = Some(Duration::from_secs(10));
        let patient = computer();
        assert_eq!(
            kill_all(&patient, Mode::Auto, &options),
            ["3000 process 'node' (PID 42): Killed"]
        );
        assert!((8000..8100).contains(&patient.clock()));

        options.timeout = Some(Duration::ZERO);
        let hasty = computer();
        assert_eq!(
            kill_all(&hasty, Mode::Auto, &options),
            ["3000 process 'node' (PID 42): Signaled"]
        );
        assert_eq!(hasty.clock(), 0);
    }

    #[test]
    fn graceful_means_first_asking() {
        let computer = Computer::new(|now| {
            now.start(42, "fast", [tcp(1000)]);
            now.react(42, |now, _| now.later(300, |now| now.end(42)));
            for (pid, name, port) in [(43, "slow", 2000), (44, "closes its port", 3000)] {
                now.start(pid, name, [tcp(port)]);
                now.react(pid, move |now, signal| match signal {
                    Signal::KILL => now.end(pid),
                    _ => now.close(3000),
                });
            }
            now.publish("db", [tcp(5432)]);
            now.react("db", |now, signal| {
                if signal == Signal::KILL {
                    now.end("db");
                }
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &graceful()),
            [
                "1000 process 'fast' (PID 42): Killed",
                "2000 process 'slow' (PID 43): Killed",
                "3000 process 'closes its port' (PID 44): Killed",
                "5432 container 'db': Killed",
            ]
        );
        // The container is set up to stop with a SIGQUIT.
        assert_eq!(
            computer.signals(),
            [
                "42 SIGTERM",
                "43 SIGTERM",
                "44 SIGTERM",
                "db SIGQUIT",
                "43 SIGKILL",
                "44 SIGKILL",
                "db SIGKILL",
            ]
        );
        assert_eq!(computer.clock(), 5000);
    }

    #[test]
    fn graceful_can_fail_too() {
        // The SIGKILL gets as much time as the other signal, but at least 5 seconds.
        for (timeout, waited) in [(0, 5), (1, 5), (10, 10)] {
            let computer = Computer::new(|now| {
                now.start(42, "stuck", [tcp(3000)]);
                now.react(42, |_, _| {});
            });
            let mut options = graceful();
            options.timeout = Some(Duration::from_secs(timeout));
            let expected = format!("StillRunning {{ signal: SIGKILL, waited: {waited}s }}");
            assert_eq!(
                kill_all(&computer, Mode::Auto, &options),
                [format!("3000 process 'stuck' (PID 42): {expected}")]
            );
            assert_eq!(computer.clock(), u128::from(timeout + waited) * 1000);
        }
    }

    #[test]
    fn closing_the_port_is_enough() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000), tcp(3001)]);
            now.react(42, |now, _| now.close(3000));
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &with_signal(Signal::TERM)),
            [
                "3000 process 'node' (PID 42): StoppedListening",
                "3001 process 'node' (PID 42): StillRunning { signal: SIGTERM, waited: 5s }",
            ]
        );
    }

    #[test]
    fn a_running_container_uses_its_port() {
        let computer = Computer::new(|now| {
            now.publish("db", [tcp(5432)]);
            now.react("db", |_, _| {});
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &with_signal(Signal::TERM)),
            ["5432 container 'db': StillRunning { signal: SIGTERM, waited: 5s }"]
        );
    }

    #[test]
    fn other_signals_do_not_have_to_end_anything() {
        let computer = Computer::new(|now| {
            now.start(42, "reloads", [tcp(3000)]);
            now.start(43, "ends", [tcp(3001)]);
            now.react(43, |now, _| {
                now.end(43);
                now.start(44, "is new", [tcp(3001)]);
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &with_signal(Signal::HUP)),
            [
                "3000 process 'reloads' (PID 42): Signaled",
                "3001 process 'ends' (PID 43): Killed",
            ]
        );
        assert_eq!(computer.clock(), 1000);
    }

    #[test]
    fn programs_that_come_back_are_reported() {
        let computer = Computer::new(|now| {
            // Even the process ID can be the same.
            for (pid, new_pid) in [(42, 142), (43, 43)] {
                now.start(pid, "node", [tcp(3000)]);
                now.react(pid, move |now, _| {
                    now.later(100, move |now| {
                        now.end(pid);
                        now.start(new_pid, "node", [tcp(3000)]);
                    });
                });
            }
            now.publish("db", [tcp(5432)]);
            now.react("db", |now, _| {
                now.end("db");
                now.later(50, |now| now.publish("db", [tcp(5432)]));
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &graceful()),
            [
                "3000 process 'node' (PID 42): Killed",
                "3000 process 'node' (PID 43): Killed",
                "3000 process 'node' (PID 43): InUseAgain",
                "3000 process 'node' (PID 142): InUseAgain",
                "5432 container 'db': Killed",
                "5432 container 'db': InUseAgain",
            ]
        );
        // The new ones are left alone.
        assert_eq!(computer.signals().len(), 3);
    }

    #[test]
    fn all_ports_have_to_be_free_at_the_end() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            now.react(42, |now, _| {
                now.end(42);
                // Many development servers take the next port if theirs is in use.
                now.start(43, "node", [tcp(3001)]);
                now.start(44, "other", [tcp(4000)]);
            });
        });
        let ports = vec![(3000..=3010).into()];
        let mut search = Search::new(&computer, ports, Mode::Auto);
        let found = search.look().unwrap();
        assert_eq!(
            describe(&kill(&mut search, &found, &KillOptions::default())),
            [
                "3000 process 'node' (PID 42): Killed",
                "3001 process 'node' (PID 43): InUseAgain",
            ]
        );
    }

    #[test]
    fn programs_can_look_like_forwarders() {
        // killport doesn't know this program. If it forwards the port to the container, it closes
        // the port soon after that is gone.
        let computer = |is_forwarder| {
            Computer::new(move |now| {
                now.publish("web", [tcp(8080)]);
                now.start(42, "node", [tcp(8080)]);
                now.react("web", move |now, _| {
                    now.end("web");
                    if is_forwarder {
                        now.later(1000, |now| now.close(8080));
                    }
                });
            })
        };
        let options = KillOptions::default();
        let forwarder = computer(true);
        assert_eq!(
            kill_all(&forwarder, Mode::Auto, &options),
            [
                "8080 container 'web': Killed",
                "8080 process 'node' (PID 42): StoppedListening"
            ]
        );
        assert!((1000..1200).contains(&forwarder.clock()));

        // Otherwise, it was there before the container.
        let program = computer(false);
        assert_eq!(
            kill_all(&program, Mode::Auto, &options),
            [
                "8080 container 'web': Killed",
                "8080 process 'node' (PID 42): Refused(PossibleForwarder)"
            ]
        );
        assert_eq!(program.clock(), 5000);
        assert_eq!(program.signals(), ["web SIGKILL"]);
        // That's clear now, because the container is gone.
        let killed = ["8080 process 'node' (PID 42): Killed"];
        assert_eq!(kill_all(&program, Mode::Auto, &options), killed);

        // The user can also say it.
        let program = computer(false);
        assert_eq!(kill_all(&program, Mode::Process, &options), killed);
        assert_eq!(program.signals(), ["42 SIGKILL"]);
    }

    #[test]
    fn one_port_can_be_enough() {
        // The program had one of these ports before the container. It's clear who uses the
        // other one.
        let next_to_a_container = || {
            Computer::new(|now| {
                now.start(42, "node", [tcp(3000), tcp(8080)]);
                now.publish("web", [tcp(8080)]);
            })
        };
        // Another user has only passed on one of the ports.
        let with_a_foreign_port = || {
            Computer::new(|now| {
                now.start(42, "node", [tcp(8080)]);
                now.make_stranger(42);
                now.listen(42, tcp(3000));
            })
        };
        let dry_run = |method| KillOptions {
            method,
            dry_run: true,
            ..Default::default()
        };
        let no_timeout = KillOptions {
            timeout: Some(Duration::ZERO),
            ..with_signal(Signal::TERM)
        };
        for (start, refusal) in [
            (
                next_to_a_container as fn() -> Computer,
                Refusal::PossibleForwarder,
            ),
            (with_a_foreign_port, Refusal::ForeignPort),
        ] {
            for (options, expected, signals) in [
                (KillOptions::default(), "Killed", vec!["42 SIGKILL"]),
                (graceful(), "Killed", vec!["42 SIGTERM"]),
                (no_timeout.clone(), "Killed", vec!["42 SIGTERM"]),
                (with_signal(Signal::HUP), "Signaled", vec!["42 SIGHUP"]),
                (dry_run(Method::Graceful), "Killed", vec![]),
                (dry_run(Method::Signal(Signal::HUP)), "Signaled", vec![]),
            ] {
                let computer = start();
                let mut results = kill_all(&computer, Mode::Auto, &options);
                results.retain(|result| !result.contains("container"));
                let node = |port| format!("{port} process 'node' (PID 42): {expected}");
                assert_eq!(results, [node(3000), node(8080)]);
                let mut sent = computer.signals();
                sent.retain(|signal| !signal.starts_with("web"));
                assert_eq!(sent, signals);
            }

            // On its own, the other port isn't.
            let computer = start();
            let mut search = Search::new(&computer, vec![PortRange::ALL], Mode::Auto);
            let mut listeners = search.look().unwrap().listeners;
            listeners.retain(|listener| listener.refusal.is_some());
            let refused = [format!(
                "8080 process 'node' (PID 42): Refused({refusal:?})"
            )];
            for dry_run in [true, false] {
                let options = KillOptions {
                    dry_run,
                    ..Default::default()
                };
                let results = kill_earlier_ones(&computer, &listeners, &options);
                assert_eq!(describe(&results), refused);
            }
            assert_eq!(computer.signals(), [""; 0]);
        }
    }

    #[test]
    fn programs_of_other_users_are_unlikely_forwarders() {
        // The process of root forwards the port to the container. The other one uses another
        // address, and stays.
        let computer = Computer::new(|now| {
            now.publish("web", [tcp(8080)]);
            now.hide("root", tcp(8080));
            now.hide("mail", tcp(8080));
            now.react("web", |now, _| {
                now.end("web");
                now.close(8080);
                now.hide("mail", tcp(8080));
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &KillOptions::default()),
            [
                "8080 container 'web': Killed",
                "8080 a process of user 'mail': Refused(NoPermission)",
            ]
        );
        // So there was nothing to wait for.
        assert_eq!(computer.clock(), 0);
    }

    #[test]
    fn programs_in_another_network_are_no_forwarders() {
        // killport runs in a container, which has its own server on the same port.
        let computer = Computer::new(|now| {
            now.publish_elsewhere("shop", [tcp(80)]);
            now.start(42, "nginx", [tcp(80)]);
        });
        let options = KillOptions::default();
        assert_eq!(
            kill_all(&computer, Mode::Container, &options),
            ["80 container 'shop': Killed"]
        );
        assert_eq!(
            kill_all(&computer, Mode::Auto, &options),
            ["80 process 'nginx' (PID 42): Killed"]
        );
        // There was nothing to wait for.
        assert_eq!(computer.clock(), 0);
    }

    #[test]
    fn forwarders_get_time_to_close_the_port() {
        let computer = |delay| {
            Computer::new(move |now| {
                now.publish("db", [tcp(5432)]);
                now.start(7, "limactl", [tcp(5432), tcp(6000)]);
                now.react("db", move |now, _| {
                    now.end("db");
                    now.later(delay, |now| now.close(5432));
                });
            })
        };
        let killed = "5432 container 'db': Killed";
        let refused = |port| format!("{port} process 'limactl' (PID 7): Refused(ContainerRuntime)");

        let fast = computer(3000);
        assert_eq!(
            kill_all(&fast, Mode::Auto, &KillOptions::default()),
            [killed, &refused(6000)]
        );
        assert!((3000..3200).contains(&fast.clock()));

        let slow = computer(60_000);
        assert_eq!(
            kill_all(&slow, Mode::Auto, &KillOptions::default()),
            [killed, &refused(5432), &refused(6000)]
        );
        assert_eq!(slow.clock(), 5000);

        let slow = computer(60_000);
        let options = KillOptions::default();
        assert_eq!(kill_all(&slow, Mode::Container, &options), [killed]);
        assert_eq!(slow.clock(), 5000);
    }

    #[test]
    fn a_forwarder_can_have_more_containers() {
        // This one is still needed for the other container, so there is nothing to wait for.
        let computer = Computer::new(|now| {
            now.publish("db", [tcp(5432)]);
            now.publish("web", [tcp(80)]);
            now.start(7, "limactl", [tcp(5432), tcp(80)]);
            now.react("db", |now, _| {
                now.end("db");
                now.close(5432);
            });
            now.react("web", |_, _| {});
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &with_signal(Signal::TERM)),
            [
                "80 container 'web': StillRunning { signal: SIGTERM, waited: 5s }",
                "5432 container 'db': Killed",
            ]
        );
        assert_eq!(computer.clock(), 5000);
    }

    #[test]
    fn hidden_processes_can_leave_too() {
        let computer = |is_leaving| {
            Computer::new(move |now| {
                now.start(42, "worker", [tcp(80)]);
                now.hide("root", tcp(80));
                now.hide("root", tcp(443));
                now.react(42, move |now, _| {
                    now.end(42);
                    if is_leaving {
                        now.close(80);
                        now.close(443);
                    }
                });
            })
        };
        assert_eq!(
            kill_all(&computer(true), Mode::Auto, &KillOptions::default()),
            [
                "80 process 'worker' (PID 42): Killed",
                "80 a process of user 'root': StoppedListening",
                "443 a process of user 'root': StoppedListening",
            ]
        );
        let stays = computer(false);
        assert_eq!(
            kill_all(&stays, Mode::Auto, &KillOptions::default()),
            [
                "80 process 'worker' (PID 42): Killed",
                "80 a process of user 'root': Refused(NoPermission)",
                "443 a process of user 'root': Refused(NoPermission)",
            ]
        );
        assert_eq!(stays.clock(), 0);
    }

    #[test]
    fn everything_can_leave_on_its_own() {
        let computer = Computer::new(|now| {
            now.start(1, "main", [tcp(80)]);
            // They never get a signal, or don't react to it.
            now.start(2, "systemd", [tcp(80)]);
            now.start(3, "limactl", [tcp(80)]);
            now.start(4, "protected", [tcp(80)]);
            now.start(5, "slow", [tcp(80)]);
            now.publish("app", [tcp(8080)]);
            now.publish("db", [tcp(8080)]);
            now.react(5, |_, _| {});
            now.react(1, |now, _| {
                now.end(1);
                // This is after killport has stopped waiting for the slow one, but it still
                // waits for the socket.
                now.hide("me", tcp(80));
                now.later(5500, |now| {
                    now.close(80);
                    for pid in [2, 4, 5] {
                        now.end(pid);
                    }
                    now.end("app");
                    now.end("db");
                });
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &KillOptions::default()),
            [
                "80 process 'main' (PID 1): Killed",
                "80 process 'systemd' (PID 2): Killed",
                "80 process 'limactl' (PID 3): StoppedListening",
                "80 process 'protected' (PID 4): Killed",
                "80 process 'slow' (PID 5): Killed",
                "8080 container 'app': Killed",
                "8080 container 'db': Killed",
            ]
        );
    }

    #[test]
    fn containers_are_not_gone_if_docker_is() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            // killport refuses to kill these, because they share a network.
            now.publish("app", [tcp(8080)]);
            now.publish("db", [tcp(8080)]);
            now.react(42, |now, _| {
                now.end(42);
                now.break_docker(ErrorKind::TimedOut);
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &KillOptions::default()),
            [
                "3000 process 'node' (PID 42): Killed",
                "8080 container 'app': Refused(SharedNetwork)",
                "8080 container 'db': Refused(SharedNetwork)",
            ]
        );
    }

    #[test]
    fn ports_can_be_opened_again() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            now.react(42, |now, _| now.close(3000));
            // killport waits for this one for a while.
            now.publish("web", [tcp(8080)]);
            now.start(7, "limactl", [tcp(8080)]);
            now.react("web", |now, _| {
                now.end("web");
                now.later(6000, |now| {
                    now.listen(42, tcp(3000));
                    now.close(8080);
                });
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &with_signal(Signal::TERM)),
            [
                "3000 process 'node' (PID 42): InUseAgain",
                "8080 container 'web': Killed",
            ]
        );
    }

    #[test]
    fn sockets_can_be_hidden_for_a_moment() {
        let computer = |delay| {
            Computer::new(move |now| {
                now.start(42, "node", [tcp(3000)]);
                now.react(42, move |now, _| {
                    now.end(42);
                    now.hide("me", tcp(3000));
                    now.later(delay, |now| now.close(3000));
                });
            })
        };
        let killed = "3000 process 'node' (PID 42): Killed";
        let short = computer(300);
        assert_eq!(
            kill_all(&short, Mode::Auto, &KillOptions::default()),
            [killed]
        );
        assert!((300..400).contains(&short.clock()));

        let long = computer(60_000);
        assert_eq!(
            kill_all(&long, Mode::Auto, &KillOptions::default()),
            [killed, "3000 a process of user 'me': Refused(NoPermission)"]
        );
        assert_eq!(long.clock(), 1000);
    }

    #[test]
    fn the_result_does_not_depend_on_the_last_look() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            now.react(42, |now, _| {
                now.end(42);
                now.break_sockets(ErrorKind::Other);
            });
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &KillOptions::default()),
            ["3000 process 'node' (PID 42): Killed"]
        );
    }

    #[test]
    fn a_broken_docker_is_only_asked_once() {
        let computer = Computer::new(|now| {
            now.start(42, "node", [tcp(3000)]);
            now.break_docker(ErrorKind::TimedOut);
        });
        assert_eq!(
            kill_all(&computer, Mode::Auto, &KillOptions::default()),
            ["3000 process 'node' (PID 42): Killed"]
        );
        assert_eq!(computer.questions_to_docker(), 1);
    }

    #[test]
    fn docker_can_break_in_between() {
        let computer = Computer::new(|now| {
            now.publish("db", [tcp(5432)]);
            now.react("db", |now, _| now.break_docker(ErrorKind::TimedOut));
        });
        let results = kill_all(&computer, Mode::Auto, &KillOptions::default());
        assert_eq!(results.len(), 1);
        assert!(results[0].starts_with("5432 container 'db': Failed { kind: TimedOut"));
    }

    #[test]
    fn listeners_can_be_picked() {
        let computer = Computer::new(|now| {
            now.start(1, "systemd", [tcp(22)]);
            now.start(42, "node", [tcp(3000)]);
            now.start(43, "python", [tcp(3000)]);
            now.start(44, "ruby", [tcp(3000)]);
            now.start(45, "java", [tcp(80), tcp(3001)]);
            now.publish("db", [tcp(5432)]);
        });
        let mut search = Search::new(&computer, vec![PortRange::ALL], Mode::Auto);
        let mut listeners = search.look().unwrap().listeners;
        listeners.retain(|listener| !listener.service.to_string().contains("python"));
        listeners.retain(|listener| listener.port != 80);
        // These end, or close the port that was picked, before they get a signal.
        computer.change(|now| {
            now.end(44);
            now.close(3001);
        });

        let expected = [
            "22 process 'systemd' (PID 1): Refused(System)",
            "3000 process 'node' (PID 42): Killed",
            "3000 process 'ruby' (PID 44): Killed",
            "3001 process 'java' (PID 45): StoppedListening",
            "5432 container 'db': Killed",
        ];
        let mut options = KillOptions::default();
        for dry_run in [true, false] {
            assert_eq!(computer.signals(), [""; 0]);
            options.dry_run = dry_run;
            let results = kill_earlier_ones(&computer, &listeners, &options);
            assert_eq!(describe(&results), expected);
        }
        assert_eq!(computer.signals(), ["42 SIGKILL", "db SIGKILL"]);
    }

    /// Returns numbers below a limit. They look random, but are the same for the same `seed`.
    fn dice(seed: u64) -> impl FnMut(u64) -> u64 {
        let mut state = seed;
        move |limit| {
            state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            (state >> 33) % limit
        }
    }

    /// Sets up a computer on which anything can use two ports.
    fn random_computer(seed: u64) -> Computer {
        let mut roll = dice(seed);
        Computer::new(|now| {
            for (pid, name) in [(1, "systemd"), (7, "limactl"), (42, "node"), (43, "python")] {
                now.start(pid, name, []);
            }
            for _ in 0..roll(5) {
                let port = random_port(&mut roll);
                match roll(9) {
                    0 => now.listen(1, port),
                    1 => now.listen(7, port),
                    2..=4 => now.listen(42, port),
                    5 => now.listen(43, port),
                    // The ones that it gets later are its own.
                    6 => {
                        now.listen(43, port);
                        now.make_stranger(43);
                    }
                    7 => now.hide("root", port),
                    _ => now.lose(port, []),
                }
            }
            for name in ["web", "db"] {
                match roll(3) {
                    0 => now.publish(name, [random_port(&mut roll)]),
                    1 => now.publish(name, [random_port(&mut roll), random_port(&mut roll)]),
                    _ => {}
                }
            }
            for stubborn in ["42", "web"].into_iter().filter(|_| roll(4) == 0) {
                now.react(stubborn, move |now, signal| {
                    if signal == Signal::KILL {
                        now.end(stubborn);
                    }
                });
            }
        })
    }

    fn random_port(roll: &mut impl FnMut(u64) -> u64) -> (u16, Protocol) {
        let port = 80 + roll(2) as u16;
        if roll(3) == 0 { udp(port) } else { tcp(port) }
    }

    #[test]
    fn results_are_true_in_random_situations() {
        let with_timeout = |timeout| KillOptions {
            timeout: Some(timeout),
            ..with_signal(Signal::TERM)
        };
        let methods = [
            KillOptions::default(),
            graceful(),
            with_signal(Signal::HUP),
            with_timeout(Duration::ZERO),
            with_timeout(Duration::from_secs(1)),
        ];
        for seed in 0..1000 {
            for mode in [Mode::Auto, Mode::Process, Mode::Container] {
                for options in &methods {
                    check_results(seed, mode, options);
                }
            }
        }
    }

    /// Kills everything on a random computer, and checks whether the results are true.
    fn check_results(seed: u64, mode: Mode, options: &KillOptions) {
        let run = |dry_run| {
            let computer = random_computer(seed);
            let mut search = Search::new(&computer, vec![PortRange::ALL], mode);
            let found = search.look().unwrap();
            let options = KillOptions {
                dry_run,
                ..options.clone()
            };
            let results = kill(&mut search, &found, &options);
            let left = search.look().unwrap().listeners;
            (results, computer.signals(), left)
        };
        let (expected, no_signals, _) = run(true);
        let (results, signals, left) = run(false);
        let situation =
            format!("{seed}, {mode:?}, {options:?}: {expected:?} {results:?} {signals:?}");
        assert!(no_signals.is_empty(), "{situation}");

        let count_signals = |service: &Service| {
            let id = match service {
                Service::Process(process) => process.pid.to_string(),
                Service::Container(container) => container.name.clone(),
                Service::Hidden { .. } => return 0,
            };
            let is_for_it = |signal: &&String| signal.split(' ').next() == Some(&id);
            signals.iter().filter(is_for_it).count()
        };
        // The dry run knows what gets a signal. One is enough, or two if the first one only
        // asks for the end.
        let limit = 1 + usize::from(options.method == Method::Graceful);
        for KillResult { listener, result } in &expected {
            let count = count_signals(&listener.service);
            assert_eq!(count > 0, result.is_ok(), "{situation}");
            assert!(count <= limit, "{situation}");
        }
        for KillResult { listener, result } in &results {
            let is_left = left.iter().any(|other| other.is_same(listener));
            let is_true = match result {
                Ok(Outcome::Killed) => !is_left,
                Ok(_) => true,
                Err(KillError::Refused(_)) => is_left && count_signals(&listener.service) == 0,
                Err(_) => is_left,
            };
            assert!(is_true, "{situation}");
            let is_same = |other: &&KillResult| other.listener.is_same(listener);
            assert_eq!(results.iter().filter(is_same).count(), 1, "{situation}");
        }
        // Without an error, the ports are free.
        if options.frees_ports() && results.iter().all(|result| result.result.is_ok()) {
            assert!(left.is_empty(), "{situation}");
        }
        // Nothing may end systemd, and only one mode may end a container runtime.
        let is_wrong = |signal: &String| {
            signal.starts_with("1 ") || (signal.starts_with("7 ") && mode != Mode::Process)
        };
        assert!(!signals.iter().any(is_wrong), "{situation}");
    }

    #[test]
    fn durations_are_readable() {
        for (milliseconds, expected) in [
            (0, "0 seconds"),
            (1000, "1 second"),
            (2500, "2.5 seconds"),
            (5000, "5 seconds"),
        ] {
            let duration = Duration::from_millis(milliseconds);
            assert_eq!(Seconds(duration).to_string(), expected);
        }
    }
}
