//! Replaces `docker.rs` if killport is built without support for containers.

use super::{Container, PublishedContainer};
use crate::Signal;
use std::io::{Error, ErrorKind, Result};

pub(super) struct Docker;

impl Docker {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }

    pub fn list(&self) -> Result<Vec<PublishedContainer>> {
        Err(no_support())
    }

    pub fn signal(&self, _: &Container, _: Option<Signal>) -> Result<()> {
        Err(no_support())
    }

    pub fn is_running(&self, _: &Container) -> Result<bool> {
        Err(no_support())
    }
}

fn no_support() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "This killport was built without support for containers",
    )
}
