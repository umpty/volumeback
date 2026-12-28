//! The command line: arguments in, output and exit code out.

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::change::Session;
use crate::choice::Wishes;
use crate::docker::Docker;
use crate::health::Patience;
use crate::problem::{Outcome, Problem};
use crate::signals::Signals;
use crate::state::Store;
use crate::talk::Talk;
use crate::text::{list, parse_duration};
use crate::{back, clean, list as listing, trial, update};

const WRONG_USAGE: u8 = 2;
const NEEDS_ATTENTION: u8 = 3;
const KILLED_BY_SIGNAL: i32 = 128;

const HELP: &str = "\
Examples:
  volumeback list
  volumeback try nextcloud
  volumeback update nextcloud

Environment:
  VOLUMEBACK_IMAGE  the image that copies the volumes, instead of Debian 13. It
                    needs bash, perl and the GNU versions of tar, cp, du, df and find
  XDG_STATE_HOME    where the record of every update is kept
  DOCKER_HOST and the other variables of docker work as always

Exit codes:
  0    done, or already up to date
  1    refused or failed. The application runs on the version it had, with its
       data
  2    wrong usage
  3    the application is not as it was. The message says what to do
  129, 130, 143  stopped by a closed terminal, by Ctrl-C or by a termination
       signal. The application runs on the version it had, with its data";

const UPDATE_HELP: &str = "\
What happens:
  1. The new images are fetched while the application runs.
  2. The application is stopped. Every volume it can write to is copied, and
     both sides are read and compared.
  3. The new version is started. It has to become healthy, or stay up where
     there is no health check.
  4. If it does not, the old version and its data come back.

Change the version in the Compose file first, or use a tag that moves, such as
latest. The old version is recognized by its containers. For services that are
built say --build instead of docker compose build, which can make Docker drop the
old image. A service of the file that has no container yet is started too, as
docker compose up does.

Folders of the machine that the old or the new version can write to are not
copied by themselves: --copy or --skip has to be said for each. A volume can be
skipped as well. What is skipped keeps what the new version did to it. Before the
application stops, everything but the content of a folder is put beside it for a
moment, to see that its file system can take it back.

The images and the copies stay until volumeback clean removes them.

--dry-run may fetch the image that measures the volumes, and changes nothing
else. It does not know yet whether the new images exist, and does not try whether
folders can be put back.

Examples:
  volumeback update nextcloud
  volumeback update shop --copy ./data --skip /srv/photos
  volumeback update shop --check 'curl -fsS http://localhost:8080/status'";

const TRY_HELP: &str = "\
The application is frozen while its data is copied, and then goes on. The new
version is started on the copy, in networks without a way out, without published
ports, and without the labels that proxies and schedulers look at. Afterwards
the copy is removed. What is not copied is mounted read-only.

An application is refused when a copy of it could reach anything else: through
the network, processes or rights of the machine or of another container, or
through a socket, pipe or device in what is mounted and not copied. So is one
with a setting that volumeback does not know.

Example:
  volumeback try nextcloud";

const BACK_HELP: &str = "\
Goes back to the version and the data of before the last update. What was
written since is copied first, so that this can be undone too: --to with the
name that is shown at the end. The copy is compared with its digest before
anything is replaced. When the Compose file no longer shows what runs now, only
the data of now is kept and not its settings.

After an interrupted run this command finishes or undoes that run. volumeback
close ends it without changing anything.

Examples:
  volumeback back nextcloud --yes
  volumeback back nextcloud --to 20261228-140211 --yes";

const LIST_HELP: &str = "\
With --json every line is one application:
  application  its name, which is that of the Compose project
  state        running, partly running or stopped
  interrupted  whether a run was interrupted. volumeback back goes on with it
  services     service, container, image, image_id, version, state and health of
               every container. version is what the maker of the image calls it
  places       kind (volume or folder), name, writable, services and size of
               everything that is mounted. size is as Docker rounds it
  copies       id, reason (update or back), phase, taken (seconds since 1970),
               bytes, images, volumes and skipped of every copy
version, health and size are left out when they are not known. version and size
are only read when one application is named.

Examples:
  volumeback list
  volumeback list nextcloud
  volumeback list --json";

const CLOSE_HELP: &str = "\
For when volumeback back cannot finish an interrupted run. It starts, stops and
writes nothing. Copies that are complete are kept, and volumeback back --to goes
back to them later.

Example:
  volumeback close nextcloud --yes";

const CLEAN_HELP: &str = "\
Removes the copies that volumeback made, and the names that kept their images.
The copy that volumeback back would use stays, and so does what going back put
aside and the copy of a run that close ended, unless --all is said.

Example:
  volumeback clean nextcloud --yes";

/// Updates a Docker Compose application and brings back the old version with its data when the new one fails
#[derive(Debug, Parser)]
#[command(name = "volumeback", version, after_help = HELP)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show the applications, their data and their copies
    #[command(after_help = LIST_HELP)]
    List(List),
    /// Try the new version on a copy of the data
    #[command(after_help = TRY_HELP)]
    Try(Change),
    /// Bring in the new version, and the old one back when it does not work
    #[command(after_help = UPDATE_HELP)]
    Update(Update),
    /// Go back to the version and the data of before an update
    #[command(after_help = BACK_HELP)]
    Back(Back),
    /// Remove copies that are no longer needed
    #[command(after_help = CLEAN_HELP)]
    Clean(Clean),
    /// End an interrupted run and leave the application as it is
    #[command(after_help = CLOSE_HELP)]
    Close(Close),
    /// Print the completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Print the manual page of the program or of one command
    Man { command: Option<Page> },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Page {
    List,
    Try,
    Update,
    Back,
    Clean,
    Close,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Try => "try",
            Self::Update => "update",
            Self::Back => "back",
            Self::Clean => "clean",
            Self::Close => "close",
        }
    }
}

#[derive(Debug, Args)]
struct List {
    /// Show everything about this application
    #[arg(value_name = "APPLICATION", value_parser = application)]
    application: Option<String>,
    /// Print one line of JSON for every application
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct Waiting {
    /// How long the application may take to run, such as 90s or 10m. Without
    /// it two minutes, or as long as its slowest health check needs
    #[arg(long, value_name = "TIME", value_parser = parse_duration)]
    timeout: Option<Duration>,
    /// How long a service without a health check has to stay up
    #[arg(long, value_name = "TIME", default_value = "10s", value_parser = parse_duration)]
    settle: Duration,
    /// Print only results, notes and errors
    #[arg(long, short)]
    quiet: bool,
}

#[derive(Debug, Args)]
struct Change {
    /// The name of the Compose project
    #[arg(value_name = "APPLICATION", value_parser = application)]
    application: String,
    /// A folder that the application writes to and that is copied too
    #[arg(long, value_name = "FOLDER")]
    copy: Vec<String>,
    /// A folder or volume that is not copied
    #[arg(long, value_name = "FOLDER|VOLUME")]
    skip: Vec<String>,
    /// The Compose file, when it is not where the containers say it is
    #[arg(long, value_name = "FILE")]
    file: Vec<String>,
    /// The Compose file as it was, when more than the images has changed
    #[arg(long, value_name = "FILE")]
    previous: Option<String>,
    /// Use the images that are on this machine and fetch none
    #[arg(long)]
    no_pull: bool,
    /// Build the services that are built, instead of docker compose build
    #[arg(long)]
    build: bool,
    /// Accept a database that does not start on the data of the old one
    #[arg(long)]
    allow_major: bool,
    #[command(flatten)]
    waiting: Waiting,
}

#[derive(Debug, Args)]
struct Update {
    #[command(flatten)]
    change: Change,
    /// A command that has to succeed before the new version counts as running
    #[arg(long, value_name = "COMMAND")]
    check: Option<String>,
    /// Show what would be stopped and copied
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Args)]
struct Back {
    /// The name of the Compose project
    #[arg(value_name = "APPLICATION", value_parser = application)]
    application: String,
    /// Go back to this copy. volumeback list <application> shows the names
    #[arg(long, value_name = "COPY")]
    to: Option<String>,
    /// Do not keep what was written since
    #[arg(long)]
    discard: bool,
    /// Go back without asking
    #[arg(long, short)]
    yes: bool,
    /// Show what would come back
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    waiting: Waiting,
}

#[derive(Debug, Args)]
struct Close {
    /// The name of the Compose project
    #[arg(value_name = "APPLICATION", value_parser = application)]
    application: String,
    /// Close without asking
    #[arg(long, short)]
    yes: bool,
}

#[derive(Debug, Args)]
struct Clean {
    /// The name of the Compose project
    #[arg(value_name = "APPLICATION", value_parser = application)]
    application: String,
    /// Also remove what volumeback back would use or has put aside
    #[arg(long)]
    all: bool,
    /// Remove without asking
    #[arg(long, short)]
    yes: bool,
    /// Show what would be removed
    #[arg(long)]
    dry_run: bool,
}

/// Compose allows no other names, and the name becomes part of a path.
fn application(text: &str) -> Result<String, String> {
    let is_start = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let is_name =
        text.starts_with(is_start) && text.chars().all(|c| is_start(c) || c == '-' || c == '_');
    if is_name && text.len() <= 200 {
        Ok(text.to_owned())
    } else {
        Err("a Compose project has a name of small letters, digits, - and _".to_owned())
    }
}

impl Waiting {
    fn patience(&self, check: Option<String>) -> Patience {
        Patience {
            limit: self.timeout,
            settle: self.settle,
            check,
        }
    }
}

impl Change {
    fn request(self, check: Option<String>, is_dry: bool) -> (String, update::Request) {
        let request = update::Request {
            patience: self.waiting.patience(check),
            files: self.file,
            previous: self.previous,
            wishes: Wishes {
                copy: self.copy,
                skip: self.skip,
            },
            images: update::Images {
                is_offline: self.no_pull,
                builds: self.build,
            },
            allows_major: self.allow_major,
            is_dry,
        };
        (self.application, request)
    }
}

pub fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // Help that nobody reads is no failure.
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(WRONG_USAGE)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let is_quiet = match &cli.command {
        Command::Try(change) => change.waiting.quiet,
        Command::Update(update) => update.change.waiting.quiet,
        Command::Back(back) => back.waiting.quiet,
        _ => false,
    };
    let talk = Talk::new(is_quiet);
    match dispatch(cli.command, &talk) {
        Ok(()) => ExitCode::SUCCESS,
        // Whoever closed the pipe has seen enough.
        Err(Problem::State { source, .. }) if source.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(problem) => {
            Talk::error(&problem.to_string());
            ExitCode::from(match problem {
                Problem::Usage(_) => WRONG_USAGE,
                Problem::Attention(_) => NEEDS_ATTENTION,
                Problem::Signal(signal) => u8::try_from(KILLED_BY_SIGNAL + signal).unwrap_or(1),
                _ => 1,
            })
        }
    }
}

fn dispatch(command: Command, talk: &Talk) -> Outcome<()> {
    let on_stdout = |source| Problem::State {
        path: "stdout".into(),
        source,
    };
    let command = match command {
        Command::Completions { shell } => {
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "volumeback", &mut script);
            return io::stdout().lock().write_all(&script).map_err(on_stdout);
        }
        Command::Man { command } => return manual(command).map_err(on_stdout),
        command => command,
    };
    let signals = Signals::listen().map_err(|source| Problem::State {
        path: "signals".into(),
        source,
    })?;
    let docker = Docker::new(talk, &signals);
    let store = Store::open(&docker)?;
    let session = |app: String| Session {
        docker: &docker,
        store: &store,
        app,
    };
    match command {
        Command::List(list) => show(&docker, &store, &list),
        Command::Try(change) => {
            let (app, request) = change.request(None, false);
            trial::run(&session(app), &request)
        }
        Command::Update(Update {
            change,
            check,
            dry_run,
        }) => {
            let (app, request) = change.request(check, dry_run);
            update::run(&session(app), &request)
        }
        Command::Back(asked) => {
            let request = back::Request {
                patience: asked.waiting.patience(None),
                to: asked.to,
                is_sure: asked.yes,
                discards: asked.discard,
                is_dry: asked.dry_run,
            };
            back::run(&session(asked.application), &request)
        }
        Command::Clean(asked) => {
            let request = clean::Request {
                removes_newest: asked.all,
                is_sure: asked.yes,
                is_dry: asked.dry_run,
            };
            clean::run(&session(asked.application), request)
        }
        Command::Close(asked) => back::close(&session(asked.application), asked.yes),
        Command::Completions { .. } | Command::Man { .. } => Ok(()),
    }
}

fn show(docker: &Docker, store: &Store, asked: &List) -> Outcome<()> {
    let listed = match &asked.application {
        Some(name) => vec![listing::one(docker, store, name)?],
        None => listing::all(docker, store)?,
    };
    let lines = if asked.json {
        listed
            .iter()
            .map(listing::as_json)
            .collect::<Outcome<Vec<_>>>()?
    } else if let (Some(_), [one]) = (&asked.application, &listed[..]) {
        listing::details(one)
    } else {
        listing::table(&listed)
    };
    for line in &lines {
        Talk::result(line).map_err(|source| Problem::State {
            path: "stdout".into(),
            source,
        })?;
    }
    if listed.is_empty() {
        docker.talk.step("there are no Compose applications here");
    }
    if asked.application.is_none() {
        let strangers = listing::strangers(docker, store)?;
        if !strangers.is_empty() {
            Talk::note(&format!(
                "copies that another user made, or whose record is gone: {}",
                list(&strangers)
            ));
        }
    }
    Ok(())
}

fn manual(page: Option<Page>) -> io::Result<()> {
    let mut program = Cli::command();
    program.build();
    let command = match page {
        None => program,
        Some(page) => match program.find_subcommand(page.name()) {
            Some(command) => command.clone(),
            None => program,
        },
    };
    let mut text = Vec::new();
    clap_mangen::Man::new(command).render(&mut text)?;
    io::stdout().lock().write_all(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_definition_holds() {
        Cli::command().debug_assert();
    }

    #[test]
    fn takes_only_names_that_compose_allows() {
        assert_eq!(application("next-cloud_1"), Ok("next-cloud_1".to_owned()));
        for wrong in [
            "",
            "../x",
            "Shop",
            "-x",
            "a b",
            "a/b",
            "a\n",
            &"a".repeat(201),
        ] {
            assert!(application(wrong).is_err(), "{wrong:?}");
        }
    }
}
