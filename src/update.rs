//! Brings in a new version, and the old one back when it does not work.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::app::{App, Container, Image, Place};
use crate::back;
use crate::change::{LONGEST_START, Moment, Session, down_for, versions};
use crate::choice::{Selection, Wishes, absolute, cannot_read, select};
use crate::compose::{self, Compose, Model};
use crate::health::{self, Expected, Patience, Verdict};
use crate::helper::Helper;
use crate::previous::{Previous, call, prove};
use crate::problem::{Outcome, Problem, refused};
use crate::state::{Phase, Point, Reason};
use crate::talk::Talk;
use crate::text::{count, duration, list, moment, quote, size};

/// Where the new images come from.
#[derive(Debug, Clone, Copy)]
pub struct Images {
    /// Use what is on this machine.
    pub is_offline: bool,
    /// Build the services that are built.
    pub builds: bool,
}

/// What the user asked for.
#[derive(Debug, Clone)]
pub struct Request {
    pub files: Vec<String>,
    pub previous: Option<String>,
    pub wishes: Wishes,
    pub patience: Patience,
    pub images: Images,
    pub allows_major: bool,
    pub is_dry: bool,
}

/// What is needed before anything is touched.
#[derive(Debug)]
pub struct Plan {
    pub app: App,
    pub target: Compose,
    pub model: Model,
    pub previous: Previous,
}

/// Reads the application and both configurations, and changes nothing.
pub fn plan(session: &Session, files: &[String], previous: Option<&str>) -> Outcome<Plan> {
    let docker = session.docker;
    let current = compose::version(docker)?;
    let app = App::existing(docker, &session.app)?;
    let mut all = app.containers.iter().chain(&app.one_offs);
    if let Some(paused) = all.find(|container| container.state.status == "paused") {
        return Err(refused!(
            "{} is paused. docker unpause it first",
            paused.short_name()
        ));
    }
    let files: Vec<_> = files.iter().map(|file| absolute(file)).collect();
    let files = if files.is_empty() {
        back::files_of(session, &app)?
    } else {
        files
    };
    let target = call(&app, &files, &session.store.prefix())?;
    let model = target.resolve(docker)?;
    model
        .values()
        .into_iter()
        .for_each(|value| docker.talk.keep_secret(value));
    let old = match previous {
        None => target.clone(),
        Some(file) => Compose {
            files: vec![absolute(file)],
            ..target.clone()
        },
    };
    let previous = prove(docker, &app, &old, &current)?;
    if !previous.inexact.is_empty() {
        Talk::note(&format!(
            "another version of Compose started {}, so the old settings were compared by environment, command, volumes and ports only",
            list(&previous.inexact)
        ));
    }
    Ok(Plan {
        app,
        target,
        model,
        previous,
    })
}

/// The services to start with the new version, as docker compose up would: those
/// that run or did their work, those that have no container yet, and all that
/// these need.
pub fn wanted_services(app: &App, new: &Model) -> Vec<String> {
    let of = |name: &str| -> Vec<&Container> {
        app.containers
            .iter()
            .filter(|container| container.service() == name)
            .collect()
    };
    let services = new.services().map(|(name, _)| name);
    let wanted = services
        .filter(|name| {
            let containers = of(name);
            let is_new =
                containers.is_empty() && !new.has_profile(name) && !new.is_scaled_away(name);
            is_new
                || containers
                    .iter()
                    .any(|container| container.is_live() || container.is_done())
        })
        .map(str::to_owned)
        .collect();
    new.with_dependencies(wanted)
}

/// Every place that these services can write to in the new version.
pub fn writes_of(model: &Model, services: &[String]) -> Outcome<Vec<Place>> {
    let mut places = Vec::new();
    for service in services {
        let lent = model
            .service(service)
            .and_then(|service| service.get("volumes_from"));
        let lent = lent
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten();
        for lender in lent.filter_map(serde_json::Value::as_str) {
            if lender.starts_with("container:") {
                return Err(refused!(
                    "{service} takes the volumes of {}, which is not part of the application, so its data could not be brought back",
                    lender.trim_start_matches("container:")
                ));
            }
            let lender = lender.split(':').next().unwrap_or(lender);
            places.extend(model.places(lender));
        }
        places.extend(model.places(service));
    }
    Ok(places
        .into_iter()
        .filter(|(_, writes)| *writes)
        .map(|(place, _)| place)
        .collect())
}

fn expected(app: &App, services: &[String]) -> Vec<Expected> {
    services
        .iter()
        .map(|service| Expected {
            service: service.clone(),
            is_lenient: false,
            may_end: !app
                .containers
                .iter()
                .any(|c| c.service() == service && c.is_live()),
        })
        .collect()
}

/// Builds and fetches the new images. The names move with them.
pub fn fetch(
    session: &Session,
    plan: &Plan,
    services: &[String],
    request: &Request,
) -> Outcome<()> {
    let model = &plan.model;
    let built: Vec<_> = services
        .iter()
        .filter(|name| model.is_built(name))
        .map(String::as_str)
        .collect();
    if request.images.builds && !built.is_empty() {
        session
            .docker
            .talk
            .step(&format!("building {}", list(&built)));
        let mut arguments = vec!["build", "--quiet"];
        arguments.extend(&built);
        plan.target.run(session.docker, &arguments)?;
    }
    if request.images.is_offline {
        return Ok(());
    }
    let from_registry = services
        .iter()
        .filter(|name| model.names_image(name) && !model.is_built(name));
    let names: Vec<_> = from_registry.map(String::as_str).collect();
    if names.is_empty() {
        return Ok(());
    }
    session.docker.talk.step("fetching the new images");
    let mut arguments = vec!["pull", "--quiet"];
    arguments.extend(&names);
    plan.target.run(session.docker, &arguments)?;
    Ok(())
}

/// The images that the new version runs on, by service.
pub fn new_images(
    session: &Session,
    plan: &Plan,
    services: &[String],
) -> Outcome<BTreeMap<String, Image>> {
    let mut images = BTreeMap::new();
    for service in services {
        let Some(name) = plan.model.image(service) else {
            continue;
        };
        let image = Image::find(session.docker, &name)?.ok_or_else(|| {
            let hint = if plan.model.is_built(service) {
                ". Say --build to build it"
            } else {
                ""
            };
            refused!("the image {name} of {service} is not on this machine{hint}")
        })?;
        images.insert(service.clone(), image);
    }
    Ok(images)
}

/// Refuses an image that certainly cannot read the data that is there.
pub fn check_databases(
    session: &Session,
    app: &App,
    images: &BTreeMap<String, Image>,
) -> Outcome<()> {
    for container in &app.containers {
        let Some(new) = images.get(container.service()) else {
            continue;
        };
        let Some(old) = Image::find(session.docker, &container.image)? else {
            continue;
        };
        if let Some(reason) = cannot_read(&old, new) {
            return Err(refused!(
                "{}: {reason}. Move its data over first, or say --allow-major when the image does that itself",
                container.service()
            ));
        }
    }
    Ok(())
}

/// What the new version differs in, one line per service.
fn changes(plan: &Plan, images: &BTreeMap<String, Image>) -> Vec<String> {
    let mut lines = Vec::new();
    for (service, image) in images {
        let containers: Vec<_> = plan
            .app
            .containers
            .iter()
            .filter(|container| container.service() == service)
            .collect();
        let name = plan.model.image(service).unwrap_or_default();
        let is_other = containers
            .iter()
            .any(|container| container.image != image.id);
        let is_changed = plan.previous.model.service(service) != plan.model.service(service);
        if containers.is_empty() {
            lines.push(format!("{service} is new"));
        } else if is_other || is_changed {
            let version = image
                .version()
                .map_or_default(|version| format!(" ({version})"));
            lines.push(format!("{service} on {name}{version}"));
        }
    }
    let gone = plan
        .app
        .services()
        .into_iter()
        .filter(|name| plan.model.service(name).is_none());
    lines.extend(gone.map(|service| format!("{service} is gone")));
    lines
}

pub fn run(session: &Session, request: &Request) -> Outcome<()> {
    let docker = session.docker;
    let _lock = session.store.lock(docker, &session.app)?;
    if back::finish_open(session, &request.patience)? {
        return Ok(());
    }
    let plan = plan(session, &request.files, request.previous.as_deref())?;
    if !plan.app.containers.iter().any(Container::is_live) {
        return Err(refused!(
            "{} does not run. Start it first, so that it is known to work",
            session.app
        ));
    }
    if let Some(busy) = plan
        .app
        .one_offs
        .iter()
        .find(|container| container.is_live())
    {
        return Err(refused!(
            "{} of docker compose run is still at work",
            busy.short_name()
        ));
    }
    let id = session.store.new_id(&session.app)?;
    let helper = Helper::prepare(docker, &session.app, &id, None)?;
    let command = format!("volumeback update {}", session.app);
    let more = writes_of(&plan.model, &wanted_services(&plan.app, &plan.model))?;
    let selection = select(docker, &helper, &plan.app, &more, &request.wishes, &command)?;
    warn_about_layers(session, &plan)?;
    if request.is_dry {
        return describe(session, &plan, &selection);
    }
    selection.check_room()?;
    session.claim(&helper)?;
    let moment = Moment {
        reason: Reason::Update,
        id,
        app: &plan.app,
        previous: Some(&plan.previous),
        selection: &selection,
    };
    let mut point = match session.remember(&moment, &helper) {
        Ok(point) => point,
        Err(problem) => {
            session.release();
            return Err(problem);
        }
    };
    let since = Instant::now();
    let mut downtime = None;
    let outcome = work(session, request, &plan, &helper, &mut point, &mut downtime);
    let result = match outcome {
        Ok(Done::Nothing) => {
            abandon(session, &point)?;
            Talk::done(&format!(
                "{} is up to date. Nothing was changed.",
                session.app
            ));
            Ok(())
        }
        Ok(Done::Updated { lines, unchecked }) => {
            report(
                session,
                &point,
                &lines,
                &unchecked,
                downtime.unwrap_or(since),
            );
            Ok(())
        }
        Err(problem) => Err(undo(session, &point, &helper, request, problem, downtime)),
    };
    if !matches!(result, Err(Problem::Attention(_))) {
        session.release();
    }
    result
}

enum Done {
    Nothing,
    Updated {
        lines: Vec<String>,
        unchecked: Vec<String>,
    },
}

fn work(
    session: &Session,
    request: &Request,
    plan: &Plan,
    helper: &Helper,
    point: &mut Point,
    downtime: &mut Option<Instant>,
) -> Outcome<Done> {
    let docker = session.docker;
    session.keep_images(point)?;
    let services = wanted_services(&plan.app, &plan.model);
    fetch(session, plan, &services, request)?;
    let images = new_images(session, plan, &services)?;
    let lines = changes(plan, &images);
    if lines.is_empty() {
        return Ok(Done::Nothing);
    }
    if !request.allows_major {
        check_databases(session, &plan.app, &images)?;
    }
    session.rehearse(point, helper)?;
    check_room_again(session, helper, point)?;

    docker.talk.step(&format!("stopping {}", session.app));
    point.enter(Phase::Copying)?;
    *downtime = Some(Instant::now());
    let stopped = session.stop()?;
    session.copy(point, &stopped, helper)?;

    docker
        .talk
        .step(&format!("starting the new version: {}", list(&lines)));
    docker.signals.check()?;
    point.enter(Phase::Starting)?;
    start(session, request, plan, &services)?;
    point.enter(Phase::Started)?;
    docker.talk.step("waiting until the new version runs");
    match health::wait(
        docker,
        &session.app,
        &expected(&plan.app, &services),
        &request.patience,
    )? {
        Verdict::Good(unchecked) => {
            // From here on there is nothing left to stop.
            docker.signals.be_firm();
            point.enter(Phase::Updated)?;
            // It is only room, and clean gives it back as well.
            if let Err(problem) = session.free_room(point) {
                Talk::note(&format!("64 MB could not be given back: {problem}"));
            }
            Ok(Done::Updated { lines, unchecked })
        }
        Verdict::Bad(reason) | Verdict::Changed(reason) => Err(refused!("{reason}")),
    }
}

fn check_room_again(session: &Session, helper: &Helper, point: &Point) -> Outcome<()> {
    // The new images took room, and the application went on writing.
    let places: Vec<_> = point.record.copies.iter().map(|copy| &copy.place).collect();
    let (sizes, room) = helper.measure(&places)?;
    let wanted = point
        .record
        .copies
        .iter()
        .zip(sizes)
        .map(|(copy, size)| crate::choice::Wanted {
            place: copy.place.clone(),
            size,
            spots: Vec::new(),
        });
    let selection = Selection {
        wanted: wanted.collect(),
        skipped: Vec::new(),
        room,
    };
    session.docker.talk.step(&format!(
        "{} to copy, {} free",
        size(selection.bytes()),
        size(selection.room.bytes)
    ));
    selection.check_room()
}

fn start(session: &Session, request: &Request, plan: &Plan, services: &[String]) -> Outcome<()> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for container in &plan.app.containers {
        *counts.entry(container.service()).or_default() += 1;
    }
    let several = counts
        .iter()
        .filter(|(service, count)| **count > 1 && plan.model.service(service).is_some());
    let scales: Vec<_> = several
        .map(|(service, count)| format!("{service}={count}"))
        .collect();
    let mut arguments = vec!["up", "--detach", "--no-build", "--pull", "never"];
    for scale in &scales {
        arguments.extend(["--scale", scale]);
    }
    arguments.extend(services.iter().map(String::as_str));
    // Compose waits here for services that others depend on.
    let limit = request.patience.limit.unwrap_or(LONGEST_START);
    session
        .docker
        .within(limit, || plan.target.run(session.docker, &arguments))?;
    let gone = plan
        .app
        .containers
        .iter()
        .filter(|c| plan.model.service(c.service()).is_none());
    let names: BTreeSet<_> = gone.map(Container::service).collect();
    if !names.is_empty() {
        let names: Vec<_> = names.into_iter().collect();
        Talk::note(&format!(
            "{} not in the Compose file any more. The containers are stopped and stay until docker compose up --remove-orphans",
            if names.len() == 1 {
                format!("{} is", names[0])
            } else {
                format!("{} are", list(&names))
            }
        ));
    }
    Ok(())
}

fn report(
    session: &Session,
    point: &Point,
    lines: &[String],
    unchecked: &[String],
    since: Instant,
) {
    let copied: u64 = point.record.copies.iter().map(|copy| copy.bytes).sum();
    Talk::done(&format!(
        "{} is updated: {}. {}",
        session.app,
        list(lines),
        down_for(since)
    ));
    if !unchecked.is_empty() {
        Talk::done(&format!(
            "Started, not checked, because there is no health check: {}.",
            list(unchecked)
        ));
    }
    say_skipped(&point.record.skipped);
    Talk::done(&format!(
        "The version and the data of {} are kept ({}): volumeback back {}",
        moment(point.record.taken),
        size(copied),
        session.app
    ));
}

pub fn say_skipped(skipped: &[String]) {
    if !skipped.is_empty() {
        let names: Vec<_> = skipped.iter().map(|name| quote(name)).collect();
        Talk::note(&format!("not copied: {}", list(&names)));
    }
}

/// Removes every trace of a moment that was not needed.
pub fn abandon(session: &Session, point: &Point) -> Outcome<()> {
    session.docker.signals.be_firm();
    session.restore_names(point)?;
    if point.record.reason != Reason::Trial {
        session.tidy_folders(point)?;
    }
    point.enter(Phase::Abandoned)?;
    session.forget(point)
}

/// Brings the old version back after a failure, and says how that went.
fn undo(
    session: &Session,
    point: &Point,
    helper: &Helper,
    request: &Request,
    problem: Problem,
    since: Option<Instant>,
) -> Problem {
    let talk = session.docker.talk;
    session.docker.signals.be_firm();
    let phase = match point.phase() {
        Ok(phase) => phase,
        Err(problem) => return session.stranded(point, &problem),
    };
    match phase {
        Phase::Preparing => match abandon(session, point) {
            Ok(()) => problem,
            Err(second) => session.stranded(point, &second),
        },
        Phase::Copying | Phase::Copied => {
            talk.step(&format!("starting {} again: {problem}", session.app));
            let outcome = back::start_again(session, point, helper, &request.patience);
            match outcome {
                Ok(verdict) => match verdict.trouble(&session.app) {
                    None => again(session, problem, since),
                    Some(reason) => Problem::Attention(format!(
                        "the update stopped before the new version started: {problem}. The old version was started again and its data was not touched, but {reason}"
                    )),
                },
                Err(second) => session.stranded(point, &second),
            }
        }
        _ => {
            let log = back::save_logs(session, point);
            talk.step(&format!("the new version does not work: {problem}"));
            talk.step(&format!(
                "going back to the version and the data of {}",
                moment(point.record.taken)
            ));
            let ran = point.time_of(Phase::Starting).ok().flatten();
            let ran = ran.map(|start| {
                duration(Duration::from_secs(
                    u64::try_from(crate::state::now() - start).unwrap_or(0),
                ))
            });
            let patience = request.patience.of_old_version();
            let ended = session
                .read_copies(point, helper)
                .and_then(|()| session.put_back(point, helper, true, &patience));
            let verdict = match ended {
                Ok(verdict) => verdict,
                Err(second) => return session.stranded(point, &second),
            };
            if let Err(second) = point.enter(Phase::Returned) {
                return session.stranded(point, &second);
            }
            back::warn_about_files(session, point);
            let returned = format!(
                "{} is back on {} with the data of {}",
                session.app,
                versions(point),
                moment(point.record.taken)
            );
            if let Some(reason) = verdict.trouble(&session.app) {
                return Problem::Attention(format!(
                    "the new version did not work: {problem}. {returned}, but {reason}"
                ));
            }
            Talk::done(&format!("{returned}. {}", since.map_or_default(down_for)));
            if let Some(ran) = ran {
                Talk::done(&format!(
                    "What was written in the {ran} since the new version was started is gone."
                ));
            }
            Talk::done(&log);
            let bytes = point.record.copies.iter().map(|copy| copy.bytes).sum();
            Talk::done(&format!(
                "The copy is still there ({}): volumeback clean {}",
                size(bytes),
                session.app
            ));
            say_skipped(&point.record.skipped);
            match problem {
                Problem::Signal(_) => problem,
                problem => refused!("the new version did not work: {problem}"),
            }
        }
    }
}

fn again(session: &Session, problem: Problem, since: Option<Instant>) -> Problem {
    Talk::done(&format!(
        "{} runs on its old version again, and its data was not touched. {}",
        session.app,
        since.map_or_default(down_for)
    ));
    problem
}

fn describe(session: &Session, plan: &Plan, selection: &Selection) -> Outcome<()> {
    let said = |line: String| {
        Talk::result(&line).map_err(|source| Problem::State {
            path: "stdout".into(),
            source,
        })
    };
    said(format!(
        "would fetch the images of {} and stop when none is new",
        session.app
    ))?;
    for service in wanted_services(&plan.app, &plan.model) {
        said(format!(
            "  {service}: {}",
            plan.model.image(&service).unwrap_or_default()
        ))?;
    }
    said(format!(
        "would stop {} and copy {}, {} in total, {} free",
        count(plan.app.containers.len(), "container"),
        count(selection.wanted.len(), "place"),
        size(selection.bytes()),
        size(selection.room.bytes)
    ))?;
    for one in &selection.wanted {
        said(format!(
            "  {} ({})",
            quote(one.place.name()),
            size(one.size.bytes)
        ))?;
    }
    say_skipped(&selection.skipped);
    said("would start the new version, and go back to this one when it does not run".to_owned())?;
    selection.check_room()
}

/// Files that a container wrote outside every volume are lost with it.
fn warn_about_layers(session: &Session, plan: &Plan) -> Outcome<()> {
    const PASSING: [&str; 9] = [
        "/tmp",
        "/run",
        "/var/run",
        "/var/tmp",
        "/var/cache",
        "/var/log",
        "/etc",
        "/dev",
        "/root",
    ];
    let live = plan
        .app
        .containers
        .iter()
        .filter(|container| container.is_live());
    for container in live {
        // Compose writes these into the container itself.
        let given = plan.previous.model.service(container.service());
        let given: Vec<_> = given
            .and_then(|service| service.get("configs")?.as_array())
            .into_iter()
            .flatten()
            .map(|config| {
                let target = config.get("target").and_then(serde_json::Value::as_str);
                target.map_or_else(
                    || {
                        format!(
                            "/{}",
                            config
                                .get("source")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                        )
                    },
                    str::to_owned,
                )
            })
            .collect();
        let output = session.docker.run(&["container", "diff", &container.id])?;
        let added: Vec<_> = output
            .lines()
            .filter_map(|line| line.trim().strip_prefix("A "))
            .collect();
        let is_parent = |path: &str| {
            added.iter().any(|other| {
                other
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.starts_with('/'))
            })
        };
        let is_mounted = |path: &str| {
            let mut mounts = container.mounts.iter();
            mounts.any(|mount| {
                mount.destination == path
                    || std::path::Path::new(&mount.destination).starts_with(path)
            })
        };
        // Docker itself puts this one there.
        let is_of_docker = |path: &str| path == "/sbin/docker-init";
        let files: Vec<_> = added
            .iter()
            .filter(|path| {
                !PASSING
                    .iter()
                    .any(|folder| std::path::Path::new(path).starts_with(folder))
            })
            .filter(|path| {
                std::path::Path::new(path)
                    .extension()
                    .is_none_or(|kind| kind != "pyc")
                    && !is_parent(path)
                    && !is_mounted(path)
                    && !is_of_docker(path)
                    && !given.iter().any(|one| one == *path)
            })
            .collect();
        if let Some(first) = files.first() {
            Talk::note(&format!(
                "{} wrote {} outside every volume, such as {}. No update keeps those, and going back does not bring them back",
                container.short_name(),
                count(files.len(), "file"),
                quote(first)
            ));
        }
    }
    Ok(())
}
