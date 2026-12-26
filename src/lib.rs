//! Finds and kills the processes and containers that listen on a port.
//!
//! This is the library behind the `killport` command.
//!
//! ```no_run
//! use killport::{KillOptions, Killport, Mode};
//!
//! # fn main() -> std::io::Result<()> {
//! let killport = Killport::new();
//! for listener in killport.find([3000], Mode::Auto)? {
//!     println!("{} uses port {}", listener.service, listener.port);
//! }
//! for result in killport.kill([3000], Mode::Auto, &KillOptions::default())? {
//!     if let Err(error) = result.result {
//!         println!("{} wasn't killed: {error}", result.listener.service);
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! All functions block until they are done. Async programs have to call them on a thread where
//! that is allowed, for example with `tokio::task::spawn_blocking`.
//!
//! # Features
//!
//! - `containers` finds and kills containers with Docker's API, which Podman and others have,
//!   too.
//! - `cli` is only for the `killport` command.
//!
//! Both are on by default, so libraries should turn off the default features.

mod find;
mod kill;
mod mode;
mod ports;
mod signal;
mod system;

pub use find::{Listener, Refusal, Service};
pub use kill::{KillError, KillOptions, KillResult, Method, Outcome};
pub use mode::{Mode, ParseModeError};
pub use ports::{ParsePortError, PortRange};
pub use signal::{ParseSignalError, Signal};
pub use system::{Container, Process, Protocol};

use find::{Found, Search};
use log::{Level, debug, log_enabled, warn};
use std::collections::BTreeSet;
use std::io::{Error, ErrorKind, Result};
use system::RealSystem;

/// Finds and kills what uses a port.
#[derive(Debug, Clone, Default)]
pub struct Killport {
    system: RealSystem,
}

impl Killport {
    /// Creates one for this computer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Finds the processes and containers that listen on `ports`.
    ///
    /// This includes some that killport refuses to kill. See [`Listener::refusal`]. The process
    /// that calls this is left out.
    ///
    /// # Errors
    ///
    /// It's an error if the system doesn't tell which ports are in use, or if one of `ports`
    /// can't exist. With [`Mode::Container`], it's also an error if there is a container runtime
    /// that can't be used.
    pub fn find<P: Into<PortRange>>(
        &self,
        ports: impl IntoIterator<Item = P>,
        mode: Mode,
    ) -> Result<Vec<Listener>> {
        Ok(self.look(&mut self.search(ports, mode)?)?.listeners)
    }

    /// Kills everything that listens on `ports`, and checks whether they are free
    /// afterwards.
    ///
    /// Returns what was found on the ports, and what happened to it. If something else has
    /// started to use one of the ports, that's in there too, as an error.
    ///
    /// # Errors
    ///
    /// These are the same as for [`find`](Self::find). Nothing was killed then.
    pub fn kill<P: Into<PortRange>>(
        &self,
        ports: impl IntoIterator<Item = P>,
        mode: Mode,
        options: &KillOptions,
    ) -> Result<Vec<KillResult>> {
        let mut search = self.search(ports, mode)?;
        let found = self.look(&mut search)?;
        Ok(kill::kill(&mut search, &found, options))
    }

    /// Kills only these listeners. They come from [`find`](Self::find). Processes that have
    /// closed their port since then are left alone.
    ///
    /// Returns one result for each of them, in the same order. This doesn't check whether
    /// something else uses the ports afterwards.
    pub fn kill_listeners(&self, listeners: &[Listener], options: &KillOptions) -> Vec<KillResult> {
        kill::kill_earlier_ones(&self.system, listeners, options)
    }

    fn search<P: Into<PortRange>>(
        &self,
        ports: impl IntoIterator<Item = P>,
        mode: Mode,
    ) -> Result<Search<'_, RealSystem>> {
        let ports = ports.into_iter().map(|ports| ports.into().check());
        let ports = ports.collect::<std::result::Result<_, _>>();
        let ports = ports.map_err(|e| Error::new(ErrorKind::InvalidInput, e))?;
        Ok(Search::new(&self.system, ports, mode))
    }

    fn look(&self, search: &mut Search<RealSystem>) -> Result<Found> {
        let found = search.look()?;
        if !search.ignored.is_empty() {
            warn!(
                "Ignoring containers of the host, because they don't seem to use the ports of this \
                 container: '{}'. The mode 'container' includes them",
                search.ignored.join("', '")
            );
        }
        // These can contain passwords, and programs that use the library often keep the messages
        // of the level "info" in a file.
        if log_enabled!(Level::Debug) {
            let pid = |listener: &Listener| match &listener.service {
                Service::Process(process) => Some(process.pid),
                _ => None,
            };
            let pids: BTreeSet<u32> = found.listeners.iter().filter_map(pid).collect();
            for pid in pids {
                if let Some(command) = system::command_line(pid) {
                    debug!("PID {pid} is '{command}'");
                }
            }
        }
        Ok(found)
    }
}

/// This makes sure that the example in the README compiles. It has to be a `no_run` one,
/// because it would kill something.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_can_be_used_from_several_threads() {
        fn check<T: Send + Sync>() {}
        check::<Killport>();
    }
}
