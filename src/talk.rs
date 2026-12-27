//! The one place that writes to the terminal.

use std::cell::RefCell;
use std::io::{self, Write};

use crate::text::{Secrets, escape};

/// Writes results to stdout and everything else to stderr.
///
/// Every line passes through here, where control characters are escaped and the
/// values of the environment of the application are hidden.
#[derive(Debug, Default)]
pub struct Talk {
    is_quiet: bool,
    secrets: RefCell<Secrets>,
}

impl Talk {
    pub fn new(is_quiet: bool) -> Self {
        Self {
            is_quiet,
            secrets: RefCell::default(),
        }
    }

    pub fn keep_secret(&self, value: &str) {
        self.secrets.borrow_mut().add(value);
    }

    /// Hides secrets in text that another program wrote.
    pub fn hide(&self, text: &str) -> String {
        self.secrets.borrow().hide(text)
    }

    /// A line of the answer.
    pub fn result(line: &str) -> io::Result<()> {
        writeln!(io::stdout().lock(), "{}", escape(line))
    }

    /// The answer after the work is done. A closed pipe does not undo it.
    pub fn done(line: &str) {
        let _ = Self::result(line);
    }

    /// What is happening now.
    pub fn step(&self, line: &str) {
        if !self.is_quiet {
            Self::complain(line);
        }
    }

    /// Something the user has to know, also with `--quiet`.
    pub fn note(line: &str) {
        Self::complain(&format!("note: {line}"));
    }

    pub fn error(line: &str) {
        Self::complain(&format!("volumeback: {line}"));
    }

    fn complain(line: &str) {
        // Without a working stderr there is nowhere left to say it.
        let _ = writeln!(io::stderr().lock(), "{}", escape(line));
    }
}
