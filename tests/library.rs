//! Uses killport as a library.

mod common;

use common::{OTHER_ADDRESS, Server, ServerOptions, free_port, open};
use killport::{
    KillOptions, Killport, Listener, Method, Mode, Outcome, PortRange, Protocol, Service,
};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::ops::RangeInclusive;

#[test]
fn listeners_can_be_picked() {
    let port = free_port();
    let mut wanted = Server::start([port]);
    let mut other = Server::with_options(ServerOptions {
        sockets: &[format!("tcp {OTHER_ADDRESS}:{port}")],
        ..Default::default()
    });

    let killport = Killport::new();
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
    let killport = Killport::new();
    let mut options = KillOptions::default();
    options.method = Method::Graceful;
    for expected in [&[Ok(Outcome::Killed)][..], &[]] {
        let results = killport.kill([PortRange::from(port..=port)], Mode::Process, &options);
        let results: Vec<_> = results.unwrap().into_iter().map(|r| r.result).collect();
        assert_eq!(results, expected);
    }
}

#[test]
fn ports_have_to_exist() {
    let killport = Killport::new();
    for ports in [0..=0, 0..=3000, RangeInclusive::new(3010, 3000)] {
        let error = killport.find([ports.clone()], Mode::Auto).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{ports:?}: {error}");
        let options = KillOptions::default();
        let results = killport.kill([ports.clone()], Mode::Auto, &options);
        assert!(results.is_err(), "{ports:?}");
    }
}

#[test]
fn the_program_itself_is_left_out() {
    let server = open(|| TcpListener::bind("127.0.0.1:0").unwrap());
    let port = server.local_addr().unwrap().port();
    let listeners = Killport::new().find([port], Mode::Process).unwrap();
    let is_own = |listener: &Listener| match &listener.service {
        Service::Process(process) => process.pid == std::process::id(),
        _ => false,
    };
    assert!(!listeners.iter().any(is_own), "{listeners:?}");
}

#[cfg(feature = "containers")]
#[test]
fn async_programs_can_use_it() {
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    runtime.unwrap().block_on(async {
        let port = free_port();
        let find = move || Killport::new().find([port], Mode::Auto).unwrap();
        assert_eq!(tokio::task::spawn_blocking(find).await.unwrap(), []);
    });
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
    let results = Killport::new().kill([port], Mode::Auto, &options);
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
