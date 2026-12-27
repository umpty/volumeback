//! What can stop a command.

use std::io;
use std::path::PathBuf;

/// Why something could not be done.
#[derive(Debug, thiserror::Error)]
pub enum Problem {
    /// The request itself is wrong.
    #[error("{0}")]
    Usage(String),
    /// A condition that has to hold does not.
    #[error("{0}")]
    Refused(String),
    /// A docker command answered with an error.
    #[error("docker {what} failed: {detail}")]
    Docker { what: String, detail: String },
    /// Docker itself does not answer.
    #[error("Docker does not answer: {0}")]
    NoDocker(String),
    /// A docker command took longer than it may.
    #[error("docker {0} took too long")]
    Late(String),
    /// The record of an update cannot be read or written.
    #[error("{}: {source}", path.display())]
    State { path: PathBuf, source: io::Error },
    /// The application is not as it was, and somebody has to look.
    #[error("{0}")]
    Attention(String),
    /// A signal asked to stop.
    #[error("stopped by a signal")]
    Signal(i32),
}

pub type Outcome<T> = Result<T, Problem>;

/// A refusal with a formatted reason.
macro_rules! refused {
    ($($part:tt)*) => { $crate::problem::Problem::Refused(format!($($part)*)) };
}
pub(crate) use refused;
