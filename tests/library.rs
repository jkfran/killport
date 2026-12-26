//! Uses killport as a library.

mod common;

use common::{OTHER_ADDRESS, Server, ServerOptions, free_port};
use killport::{KillOptions, Killport, Method, Mode, Outcome, PortRange, Protocol, Service};

#[test]
fn listeners_can_be_picked() {
    let port = free_port();
    let mut wanted = Server::start([port]);
    let mut other = Server::with_options(ServerOptions {
        sockets: &[format!("tcp {OTHER_ADDRESS}:{port}")],
        ..Default::default()
    });

    let killport = Killport::new().unwrap();
    let mut listeners = killport.find([port], Mode::Auto).unwrap();
    assert_eq!(listeners.len(), 2, "{listeners:?}");
    listeners.retain(|listener| match &listener.service {
        Service::Process(process) => process.pid == wanted.pid(),
        _ => false,
    });
    assert_eq!(listeners.len(), 1);
    assert_eq!(listeners[0].port, port);
    assert_eq!(listeners[0].protocols, [Protocol::Tcp]);
    assert_eq!(listeners[0].service.to_string(), wanted.service());
    assert_eq!(listeners[0].refusal, None);

    let results = killport.kill_listeners(&listeners, &KillOptions::default());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].listener, listeners[0]);
    assert_eq!(results[0].result, Ok(Outcome::Killed));
    assert!(!wanted.is_running());
    assert!(other.is_running());
}

#[test]
fn ranges_can_be_killed() {
    let port = free_port();
    let _server = Server::start([port]);
    let killport = Killport::new().unwrap();
    let mut options = KillOptions::default();
    options.method = Method::Graceful;
    for expected in [&[Ok(Outcome::Killed)][..], &[]] {
        let results = killport.kill([PortRange::from(port..=port)], Mode::Process, &options);
        let results: Vec<_> = results.unwrap().into_iter().map(|r| r.result).collect();
        assert_eq!(results, expected);
    }
}

#[cfg(unix)]
#[test]
fn failures_have_a_reason() {
    use killport::{KillError, KillResult, Signal};
    use std::time::Duration;

    let port = free_port();
    let _server = Server::with_behavior("ignores SIGTERM", [port]);
    let mut options = KillOptions::default();
    options.method = Method::Signal(Signal::TERM);
    options.timeout = Some(Duration::from_millis(100));
    let results = Killport::new().unwrap().kill([port], Mode::Auto, &options);
    let [KillResult { result, .. }] = &results.unwrap()[..] else {
        panic!("There should be one result");
    };
    let error = KillError::StillRunning {
        signal: Signal::TERM,
        waited: Duration::from_millis(100),
    };
    assert_eq!(*result, Err(error.clone()));
    assert_eq!(
        error.to_string(),
        "it's still running 0.1 seconds after it got a SIGTERM"
    );
}
