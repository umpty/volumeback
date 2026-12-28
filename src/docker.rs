//! Runs the `docker` program and reads its answers.

use std::cell::Cell;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};
use serde::de::DeserializeOwned;

use crate::problem::{Outcome, Problem};
use crate::signals::Signals;
use crate::talk::Talk;

const POLL: Duration = Duration::from_millis(20);
const PING: Duration = Duration::from_secs(20);
const GRACE: Duration = Duration::from_secs(10);
const LONGEST_COMPLAINT: usize = 600;

/// The settings of Compose that would change what a command means.
const REMOVED: [&str; 8] = [
    "COMPOSE_FILE",
    "COMPOSE_PROJECT_NAME",
    "COMPOSE_PROFILES",
    "COMPOSE_REMOVE_ORPHANS",
    "COMPOSE_ENV_FILES",
    "COMPOSE_CONVERT_WINDOWS_PATHS",
    "COMPOSE_PARALLEL_LIMIT",
    "COMPOSE_EXPERIMENTAL",
];
const SET: [(&str, &str); 6] = [
    ("COMPOSE_IGNORE_ORPHANS", "true"),
    ("COMPOSE_REMOVE_ORPHANS", "false"),
    ("COMPOSE_ANSI", "never"),
    ("COMPOSE_PROGRESS", "quiet"),
    ("COMPOSE_MENU", "false"),
    ("DOCKER_CLI_HINTS", "false"),
];

/// The way to Docker.
#[derive(Debug)]
pub struct Docker<'a> {
    pub talk: &'a Talk,
    pub signals: &'a Signals,
    deadline: Cell<Option<Instant>>,
}

impl<'a> Docker<'a> {
    pub fn new(talk: &'a Talk, signals: &'a Signals) -> Self {
        Self {
            talk,
            signals,
            deadline: Cell::new(None),
        }
    }

    /// Runs with a limit of time on every command inside.
    pub fn within<T>(&self, limit: Duration, work: impl FnOnce() -> Outcome<T>) -> Outcome<T> {
        let before = self.deadline.replace(Instant::now().checked_add(limit));
        let outcome = work();
        self.deadline.set(before);
        outcome
    }

    /// The output of a command that has to succeed.
    pub fn run<S: AsRef<OsStr>>(&self, arguments: &[S]) -> Outcome<String> {
        let answer = self.ask(arguments)?;
        if answer.is_success {
            return Ok(answer.output);
        }
        Err(self.failure(arguments, &answer.complaint))
    }

    /// Runs a command that may fail, and returns what it said.
    pub fn ask<S: AsRef<OsStr>>(&self, arguments: &[S]) -> Outcome<Answer> {
        let mut command = Command::new("docker");
        command.args(arguments);
        self.wait_for(command, None, &describe(arguments), self.deadline.get())
    }

    /// Like [`Docker::run`], for a command that reads its input.
    pub fn feed<S: AsRef<OsStr>>(&self, arguments: &[S], input: &str) -> Outcome<String> {
        let mut command = Command::new("docker");
        command.args(arguments);
        let what = describe(arguments);
        let answer = self.wait_for(command, Some(input), &what, self.deadline.get())?;
        if answer.is_success {
            return Ok(answer.output);
        }
        Err(self.failure(arguments, &answer.complaint))
    }

    /// Runs a command and reads every line of its output as a value.
    pub fn read_lines<T: DeserializeOwned>(&self, arguments: &[&str]) -> Outcome<Vec<T>> {
        let output = self.run(arguments)?;
        output
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| parse(arguments, line))
            .collect()
    }

    /// Runs a command and reads its whole output as one value.
    pub fn read<T: DeserializeOwned, S: AsRef<OsStr>>(&self, arguments: &[S]) -> Outcome<T> {
        parse(arguments, &self.run(arguments)?)
    }

    /// Runs the check of the user in a shell.
    pub fn shell(&self, script: &str) -> Outcome<bool> {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let answer = self.wait_for(command, None, "check", self.deadline.get())?;
        Ok(answer.is_success)
    }

    /// The problem behind a complaint: this command, or Docker itself.
    pub fn failure<S: AsRef<OsStr>>(&self, arguments: &[S], complaint: &str) -> Problem {
        let mut ping = Command::new("docker");
        ping.args(["version", "--format", "{{.Server.Version}}"]);
        let answer = self.wait_for(ping, None, "version", Instant::now().checked_add(PING));
        let is_alive = answer.is_ok_and(|answer| answer.is_success);
        let detail = self.talk.hide(&shorten(complaint));
        if is_alive {
            Problem::Docker {
                what: describe(arguments),
                detail,
            }
        } else {
            Problem::NoDocker(detail)
        }
    }

    fn wait_for(
        &self,
        mut command: Command,
        input: Option<&str>,
        what: &str,
        deadline: Option<Instant>,
    ) -> Outcome<Answer> {
        for name in REMOVED {
            command.env_remove(name);
        }
        let mut child = command
            .envs(SET)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| not_started(&error))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            let input = input.to_owned();
            // A command that ends early says why itself.
            thread::spawn(move || drop(stdin.write_all(input.as_bytes())));
        }
        let output = drain(child.stdout.take());
        let complaint = drain(child.stderr.take());
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => return Err(not_started(&error)),
            }
            if let Err(problem) = self.signals.check() {
                end(&mut child);
                return Err(problem);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                end(&mut child);
                return Err(Problem::Late(what.to_owned()));
            }
            thread::sleep(POLL);
        };
        Ok(Answer {
            is_success: status.success(),
            output: output.join().unwrap_or_default(),
            complaint: complaint.join().unwrap_or_default(),
        })
    }
}

/// What a command said.
#[derive(Debug)]
pub struct Answer {
    pub is_success: bool,
    pub output: String,
    pub complaint: String,
}

fn drain(stream: Option<impl Read + Send + 'static>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stream) = stream {
            // What was read before an error is still worth showing.
            let _ = stream.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

fn end(child: &mut Child) {
    let group = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
    for signal in [Signal::TERM, Signal::KILL] {
        if let Some(group) = group {
            // It may have ended by itself in the meantime.
            let _ = kill_process_group(group, signal);
        }
        let until = Instant::now() + GRACE;
        while Instant::now() < until {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            thread::sleep(POLL);
        }
    }
}

fn not_started(error: &io::Error) -> Problem {
    let hint = match error.kind() {
        io::ErrorKind::NotFound => "the docker program is not on the PATH".to_owned(),
        _ => format!("cannot run the docker program: {error}"),
    };
    Problem::NoDocker(hint)
}

pub fn parse<T: DeserializeOwned, S: AsRef<OsStr>>(arguments: &[S], text: &str) -> Outcome<T> {
    serde_json::from_str(text).map_err(|error| Problem::Docker {
        what: describe(arguments),
        detail: format!("its answer cannot be read: {error}"),
    })
}

/// The words of a command up to its first option, which may hold a value that
/// is not for the screen.
fn describe<S: AsRef<OsStr>>(arguments: &[S]) -> String {
    let words: Vec<_> = arguments
        .iter()
        .map(|word| word.as_ref().to_string_lossy())
        .collect();
    if words.first().is_some_and(|word| word == "compose") {
        let verbs = ["config", "pull", "up", "stop", "start", "down", "version"];
        let verb = words.iter().find(|word| verbs.contains(&word.as_ref()));
        return format!("compose {}", verb.map_or("", |verb| verb));
    }
    let end = words.iter().position(|word| word.starts_with('-'));
    let mut shown = words[..end.unwrap_or(words.len())].to_vec();
    shown.truncate(2);
    shown.join(" ")
}

/// The end of a complaint on one line. Docker puts the reason last.
fn shorten(complaint: &str) -> String {
    let lines: Vec<_> = complaint.lines().map(str::trim).collect();
    let text = lines
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    let excess = text.chars().count().saturating_sub(LONGEST_COMPLAINT);
    if excess == 0 {
        return text;
    }
    let rest: String = text.chars().skip(excess).collect();
    format!("... {rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_command_without_its_values() {
        assert_eq!(
            describe(&["compose", "-p", "shop", "-f", "x", "up", "-d"]),
            "compose up"
        );
        assert_eq!(describe(&["volume", "rm", "one", "two"]), "volume rm");
        assert_eq!(describe(&["run", "--rm", "x"]), "run");
    }

    #[test]
    fn keeps_the_end_of_a_long_complaint() {
        assert_eq!(shorten(" one\n\n two \n"), "one; two");
        let long = shorten(&format!("{}\nreason", "é".repeat(2000)));
        assert!(long.starts_with("... é") && long.ends_with("; reason"));
        assert_eq!(long.chars().count(), LONGEST_COMPLAINT + 4);
    }

    #[test]
    fn stops_what_takes_too_long() {
        let (talk, signals) = (Talk::new(true), Signals::default());
        let docker = Docker::new(&talk, &signals);
        let started = Instant::now();
        let outcome = docker.within(Duration::from_millis(100), || docker.shell("sleep 60"));
        assert!(matches!(outcome, Err(Problem::Late(_))));
        assert!(started.elapsed() < Duration::from_secs(50));
        assert!(docker.shell("exit 0").unwrap());
        assert!(!docker.shell("exit 3").unwrap());
    }
}
