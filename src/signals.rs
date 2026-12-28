//! Requests to stop, and how firmly the present work resists them.

use std::cell::Cell;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator;

use crate::problem::{Outcome, Problem};

const ASKED_TWICE: usize = 2;

/// Counts the requests to stop.
#[derive(Debug, Default)]
pub struct Signals {
    shared: Arc<Shared>,
    seen: Cell<usize>,
    is_firm: Cell<bool>,
}

#[derive(Debug, Default)]
struct Shared {
    received: AtomicUsize,
    last: AtomicI32,
}

impl Signals {
    pub fn listen() -> io::Result<Self> {
        let mut wanted = vec![SIGINT, SIGTERM];
        // Under nohup a closed terminal is no reason to stop.
        if !is_ignored(SIGHUP) {
            wanted.push(SIGHUP);
        }
        let signals = Self::default();
        let shared = Arc::clone(&signals.shared);
        let mut incoming = iterator::Signals::new(wanted)?;
        std::thread::Builder::new().spawn(move || {
            for signal in incoming.forever() {
                shared.last.store(signal, Ordering::SeqCst);
                shared.received.fetch_add(1, Ordering::SeqCst);
            }
        })?;
        Ok(signals)
    }

    /// From here on one request is not enough, because stopping would leave the
    /// application half restored.
    pub fn be_firm(&self) {
        self.is_firm.set(true);
        self.seen.set(self.shared.received.load(Ordering::SeqCst));
    }

    /// Fails once the user asked to stop, often enough for the present work.
    pub fn check(&self) -> Outcome<()> {
        let needed = if self.is_firm.get() { ASKED_TWICE } else { 1 };
        let since = self.shared.received.load(Ordering::SeqCst) - self.seen.get();
        if since >= needed {
            return Err(Problem::Signal(self.shared.last.load(Ordering::SeqCst)));
        }
        Ok(())
    }
}

fn is_ignored(signal: i32) -> bool {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let ignored = status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok());
    ignored.is_some_and(|mask| mask >> (signal - 1) & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firm_work_asks_twice() {
        let signals = Signals::default();
        assert!(signals.check().is_ok());
        signals.shared.received.fetch_add(1, Ordering::SeqCst);
        assert!(signals.check().is_err());
        signals.be_firm();
        assert!(signals.check().is_ok());
        signals.shared.received.fetch_add(1, Ordering::SeqCst);
        assert!(signals.check().is_ok());
        signals.shared.received.fetch_add(1, Ordering::SeqCst);
        assert!(signals.check().is_err());
    }
}
