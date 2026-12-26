//! Replaces `docker.rs` if killport is built without support for containers.

use super::{Container, PublishedContainer};
use crate::Signal;
use std::io::{Error, ErrorKind, Result};

pub(super) fn list() -> Result<Vec<PublishedContainer>> {
    Err(no_support())
}

pub(super) fn complete_ports(_: &mut [PublishedContainer]) -> Result<()> {
    Err(no_support())
}

pub(super) fn signal(_: &Container, _: Option<Signal>) -> Result<()> {
    Err(no_support())
}

pub(super) fn is_running(_: &Container) -> Result<bool> {
    Err(no_support())
}

fn no_support() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "This killport was built without support for containers",
    )
}
