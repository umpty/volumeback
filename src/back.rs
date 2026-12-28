//! Goes back to an earlier version, and finishes what was interrupted.

use std::io::Write;
use std::time::Instant;

use crate::app::{App, FILES, Place};
use crate::change::{Moment, Session, down_for, versions};
use crate::choice::{self, Wishes, select};
use crate::health::{self, Expected, Patience, Verdict};
use crate::helper::Helper;
use crate::problem::{Outcome, Problem, refused};
use crate::state::{Phase, Point, Reason};
use crate::talk::Talk;
use crate::text::{list, moment, quote, size};
use crate::trial;
use crate::update::{self, abandon, say_skipped};

/// What the user asked for.
#[derive(Debug, Clone)]
pub struct Request {
    /// The name of the moment to go back to.
    pub to: Option<String>,
    pub is_sure: bool,
    /// Do not keep what is there now.
    pub discards: bool,
    pub is_dry: bool,
    pub patience: Patience,
}

/// The Compose files of an application. After a way back with a file of our
/// own the containers only name that one.
pub fn files_of(session: &Session, app: &App) -> Outcome<Vec<String>> {
    let prefix = session.store.prefix();
    let named = app
        .containers
        .first()
        .map_or("", |container| container.label_of(FILES));
    let is_theirs = |file: &&str| !file.is_empty() && !file.starts_with(&prefix);
    let theirs: Vec<_> = named
        .split(',')
        .filter(is_theirs)
        .map(str::to_owned)
        .collect();
    if !theirs.is_empty() {
        return Ok(theirs);
    }
    let points = session.store.points(&session.app)?;
    let known = points
        .iter()
        .rev()
        .find(|point| !point.record.compose.files.is_empty());
    Ok(known.map_or_default(|point| point.record.compose.files.clone()))
}

fn open_points(session: &Session) -> Outcome<Vec<(Point, Phase)>> {
    let mut open = Vec::new();
    for point in session.store.points(&session.app)? {
        let phase = point.phase()?;
        if phase.is_open() {
            open.push((point, phase));
        }
    }
    Ok(open)
}

/// Takes away what a run left that was killed after its last step.
fn tidy(session: &Session) -> Outcome<()> {
    session.remove_own_mark()?;
    for point in session.store.points(&session.app)? {
        session.free_room(&point)?;
    }
    Ok(())
}

fn is_returning(phase: Phase) -> bool {
    matches!(phase, Phase::Returning | Phase::Restoring | Phase::Restored)
}

fn is_started(phase: Phase) -> bool {
    matches!(phase, Phase::Starting | Phase::Started)
}

/// Finishes or undoes what an interrupted run left, as far as that loses
/// nothing. Returns whether the interrupted update turned out to be complete.
pub fn finish_open(session: &Session, patience: &Patience) -> Outcome<bool> {
    let open = open_points(session)?;
    if open.is_empty() {
        tidy(session)?;
        return Ok(false);
    }
    resume(session, &open, false, patience)?;
    let Some((point, _)) = open.iter().find(|(_, phase)| is_started(*phase)) else {
        return Err(refused!(
            "the interrupted run was undone first. Run the command again"
        ));
    };
    let talk = session.docker.talk;
    talk.step("an update was interrupted while the new version was starting. Looking at it");
    let app = App::read(session.docker, &session.app)?;
    if !is_complete(session, point, &app, patience)? {
        return Err(Problem::Attention(format!(
            "an update of {} was interrupted after the new version was started, and it does not run. The version and the data of {} come back with: volumeback back {} --yes",
            session.app,
            moment(point.record.taken),
            session.app
        )));
    }
    point.enter(Phase::Updated)?;
    session.free_room(point)?;
    session.release();
    let line = format!(
        "The interrupted update of {} is complete: the new version runs. The version and the data of {} are kept: volumeback back {}",
        session.app,
        moment(point.record.taken),
        session.app
    );
    Talk::done(&line);
    Ok(true)
}

/// Whether the new version of an interrupted update runs as it should.
fn is_complete(session: &Session, point: &Point, app: &App, patience: &Patience) -> Outcome<bool> {
    let files = files_of(session, app)?;
    let Ok(plan) = update::plan(session, &files, None) else {
        return Ok(false);
    };
    let services = update::wanted_services(app, &plan.model);
    let was_running = |service: &str| {
        point
            .record
            .was
            .iter()
            .any(|was| was.service == service && was.is_running)
    };
    let all_there = point
        .record
        .was
        .iter()
        .filter(|was| was.is_running)
        .all(|was| plan.model.service(&was.service).is_none() || services.contains(&was.service));
    let is_new = app.containers.iter().any(|container| {
        point
            .record
            .was
            .iter()
            .all(|was| was.image_id != container.image || was.service != container.service())
    }) || plan.model != point.model()?;
    if !all_there || !is_new {
        return Ok(false);
    }
    let expected: Vec<_> = services
        .iter()
        .map(|service| Expected {
            service: service.clone(),
            is_lenient: false,
            may_end: !was_running(service),
        })
        .collect();
    Ok(matches!(
        health::wait(session.docker, &session.app, &expected, patience)?,
        Verdict::Good(_)
    ))
}

/// Brings interrupted runs to an end, except one whose new version was started:
/// that may hold data that somebody wrote since.
fn resume(
    session: &Session,
    open: &[(Point, Phase)],
    is_sure: bool,
    patience: &Patience,
) -> Outcome<()> {
    let talk = session.docker.talk;
    for (point, phase) in open.iter().filter(|(_, phase)| is_returning(*phase)) {
        let app = App::read(session.docker, &session.app)?;
        if *phase != Phase::Restored && app.is_live() && !is_sure {
            return Err(Problem::Attention(format!(
                "going back was interrupted before the data was complete, and {} was started since. What it wrote since will be gone with: volumeback back {} --yes",
                session.app, session.app
            )));
        }
        talk.step(&format!(
            "going on with the way back to {}",
            moment(point.record.taken)
        ));
        let helper = helper_of(session, point)?;
        let ended = session
            .read_copies(point, &helper)
            .and_then(|()| session.put_back(point, &helper, *phase != Phase::Restored, patience));
        let verdict = ended.map_err(|problem| session.stranded(point, &problem))?;
        point.enter(Phase::Returned)?;
        warn_about_files(session, point);
        tell_returned(session, point, verdict, None)?;
    }
    let was_returning = open.iter().any(|(_, phase)| is_returning(*phase));
    for (point, phase) in open.iter().rev() {
        if is_returning(*phase) || is_started(*phase) {
            continue;
        }
        if point.record.reason == Reason::Trial {
            trial::clean(session, point)?;
            abandon(session, point)?;
        } else if was_returning && *phase == Phase::Copied {
            point.enter(Phase::Kept)?;
            session.free_room(point)?;
        } else if *phase == Phase::Preparing {
            abandon(session, point)?;
        } else {
            talk.step(&format!("starting {} again", session.app));
            let helper = helper_of(session, point)?;
            let verdict = start_again(session, point, &helper, patience)
                .map_err(|problem| session.stranded(point, &problem))?;
            tell_untouched(session, verdict)?;
        }
    }
    if open.iter().any(|(_, phase)| is_started(*phase)) {
        return Ok(());
    }
    session.release();
    Ok(())
}

fn helper_of<'a>(session: &Session<'a>, point: &Point) -> Outcome<Helper<'a>> {
    let helper = Helper::prepare(
        session.docker,
        &session.app,
        &point.record.id,
        Some(&point.record.helper),
    )?;
    helper.stop()?;
    Ok(helper)
}

/// Starts the version of a moment whose data was never touched, and forgets
/// the moment.
pub fn start_again(
    session: &Session,
    point: &Point,
    helper: &Helper,
    patience: &Patience,
) -> Outcome<Verdict> {
    let patience = patience.of_old_version();
    // A copy that filled the disk would keep Docker from starting anything.
    helper.stop()?;
    session.drop_copies(point)?;
    let verdict = session.put_back(point, helper, false, &patience)?;
    point.enter(Phase::Abandoned)?;
    session.forget(point)?;
    Ok(verdict)
}

fn tell_untouched(session: &Session, verdict: Verdict) -> Outcome<()> {
    if let Some(reason) = verdict.trouble(&session.app) {
        return Err(Problem::Attention(format!(
            "{} was started again on the version it had and its data was not touched, but {reason}",
            session.app
        )));
    }
    Talk::done(&format!(
        "{} runs on the version it had, and its data was not touched.",
        session.app
    ));
    Ok(())
}

fn tell_returned(
    session: &Session,
    point: &Point,
    verdict: Verdict,
    since: Option<Instant>,
) -> Outcome<()> {
    let returned = format!(
        "{} is back on {} with the data of {}",
        session.app,
        versions(point),
        moment(point.record.taken)
    );
    if let Some(reason) = verdict.trouble(&session.app) {
        return Err(Problem::Attention(format!("{returned}, but {reason}")));
    }
    let line = format!("{returned}. {}", since.map_or_default(down_for));
    Talk::done(line.trim_end());
    say_skipped(&point.record.skipped);
    Ok(())
}

/// Says when the files of the user would bring the other version in again.
pub fn warn_about_files(session: &Session, point: &Point) {
    let Ok(saved) = point.model() else { return };
    let compose = &point.record.compose;
    let files: Vec<_> = compose.files.iter().map(|file| quote(file)).collect();
    match compose.resolve(session.docker) {
        Ok(model) if model == saved => {}
        Ok(model) => {
            let differ =
                |was: &&crate::state::Was| model.image(&was.service).as_ref() != Some(&was.image);
            let mut names: Vec<_> = point
                .record
                .was
                .iter()
                .filter(differ)
                .map(|was| was.image.clone())
                .collect();
            names.dedup();
            let what = if names.is_empty() {
                "the old settings".to_owned()
            } else {
                list(&names)
            };
            Talk::note(&format!(
                "the other version is still asked for in {}. Put {what} back there before the next docker compose up",
                list(&files)
            ));
        }
        Err(_) => Talk::note(&format!(
            "{} cannot be read any more, so {} runs on the settings that were saved",
            list(&files),
            session.app
        )),
    }
}

/// Keeps the output of the failed containers in a file. It may hold secrets,
/// so it is never shown.
pub fn save_logs(session: &Session, point: &Point) -> String {
    const LINES: &str = "500";
    let mut text = Vec::new();
    let Ok(app) = App::read(session.docker, &session.app) else {
        return "The output of the new version could not be read.".to_owned();
    };
    for container in &app.containers {
        let Ok(answer) = session
            .docker
            .ask(&["container", "logs", "--tail", LINES, &container.id])
        else {
            continue;
        };
        // Writing to memory does not fail.
        let _ = writeln!(
            text,
            "== {}\n{}{}",
            container.short_name(),
            answer.output,
            answer.complaint
        );
    }
    match point.write_log(&String::from_utf8_lossy(&text)) {
        Ok(path) => format!(
            "The last output of the new version is in {}",
            quote(&path.display().to_string())
        ),
        Err(problem) => format!("The output of the new version could not be saved: {problem}"),
    }
}

pub fn run(session: &Session, request: &Request) -> Outcome<()> {
    let docker = session.docker;
    let _lock = session.store.lock(docker, &session.app)?;
    let open = open_points(session)?;
    if open.is_empty() {
        tidy(session)?;
    } else {
        if request.is_dry {
            return Err(refused!(
                "a run was interrupted. volumeback back {} finishes it",
                session.app
            ));
        }
        resume(session, &open, request.is_sure, &request.patience)?;
    }
    let started = open.iter().find(|(_, phase)| is_started(*phase));
    let target = match started {
        Some((point, _)) => point.clone(),
        None if open.is_empty() => find_target(session, request.to.as_deref())?,
        None => return Ok(()),
    };
    if target.record.is_data_only {
        return Err(refused!(
            "of {} only the data is kept, because its settings were not known. It is in {}",
            target.record.id,
            volumes_of(&target)
        ));
    }
    let app = App::read(docker, &session.app)?;
    let helper = Helper::prepare(
        docker,
        &session.app,
        &target.record.id,
        Some(&target.record.helper),
    )?;
    helper.stop()?;
    session.read_copies(&target, &helper)?;
    if request.is_dry || !request.is_sure {
        return announce(session, &target, request);
    }
    session.claim(&helper)?;
    let outcome = go(session, request, &target, &app, &helper);
    if !matches!(outcome, Err(Problem::Attention(_))) {
        session.release();
    }
    outcome
}

/// Which volume holds which data.
fn volumes_of(point: &Point) -> String {
    let copies = point.record.copies.iter();
    list(
        &copies
            .map(|copy| format!("{} ({})", copy.volume, copy.place.name()))
            .collect::<Vec<_>>(),
    )
}

/// Ends an interrupted run without touching the application or its data. The
/// copies stay.
pub fn close(session: &Session, is_sure: bool) -> Outcome<()> {
    let _lock = session.store.lock(session.docker, &session.app)?;
    let open = open_points(session)?;
    if open.is_empty() {
        tidy(session)?;
        Talk::done(&format!("No run on {} was interrupted.", session.app));
        return Ok(());
    }
    if !is_sure {
        let half = open.iter().any(|(_, phase)| *phase == Phase::Restoring);
        let state = if half {
            "Its data was being written back and may be incomplete"
        } else {
            "Its version and data stay what they are now"
        };
        return Err(refused!(
            "closing leaves {} as it is, running or not. {state}. The copies are kept. Nothing was changed yet. If that is right: volumeback close {} --yes",
            session.app,
            session.app
        ));
    }
    for (point, phase) in &open {
        let is_complete = point.record.copies.iter().all(|copy| copy.digest.is_some());
        if point.record.reason == Reason::Trial {
            trial::clean(session, point)?;
            abandon(session, point)?;
        } else if *phase == Phase::Preparing {
            abandon(session, point)?;
        } else if *phase == Phase::Copying || !is_complete {
            session.restore_names(point)?;
            helper_of(session, point)?;
            session.forget(point)?;
        } else {
            session.free_room(point)?;
            let is_half = *phase == Phase::Restoring;
            point.enter(if is_half { Phase::Halfway } else { Phase::Kept })?;
            Talk::done(&format!(
                "The copy of {} is kept in {}. volumeback back {} --to {} goes back to it.",
                moment(point.record.taken),
                volumes_of(point),
                session.app,
                point.record.id
            ));
        }
    }
    session.release();
    Talk::done(&format!("{} was left as it is.", session.app));
    Ok(())
}

fn find_target(session: &Session, name: Option<&str>) -> Outcome<Point> {
    let mut points = session.store.points(&session.app)?;
    if let Some(name) = name {
        let found = points.into_iter().find(|point| point.record.id == name);
        return found.ok_or_else(|| {
            refused!(
                "{} has no copy {name}. volumeback list {} shows them",
                session.app,
                session.app
            )
        });
    }
    while let Some(point) = points.pop() {
        if point.phase()? == Phase::Updated {
            return Ok(point);
        }
    }
    Err(refused!(
        "there is no update of {} to go back from",
        session.app
    ))
}

fn announce(session: &Session, target: &Point, request: &Request) -> Outcome<()> {
    let bytes: u64 = target.record.copies.iter().map(|copy| copy.bytes).sum();
    let since = moment(target.record.taken);
    let fate = if request.discards {
        format!("Everything that was written since {since} will be gone")
    } else {
        format!("What was written since {since} goes into a copy of its own first")
    };
    let line = format!(
        "{} goes back to {} with the data of {since} ({}). {fate}",
        session.app,
        versions(target),
        size(bytes)
    );
    if request.is_dry {
        return Talk::result(&line).map_err(|source| Problem::State {
            path: "stdout".into(),
            source,
        });
    }
    let mut command = format!("volumeback back {}", session.app);
    if let Some(name) = &request.to {
        command = format!("{command} --to {name}");
    }
    if request.discards {
        command.push_str(" --discard");
    }
    Err(refused!(
        "{line}. Nothing was changed yet. If that is right: {command} --yes"
    ))
}

fn go(
    session: &Session,
    request: &Request,
    target: &Point,
    app: &App,
    helper: &Helper,
) -> Outcome<()> {
    let since = Instant::now();
    let aside = if request.discards {
        None
    } else {
        Some(set_aside(session, target, app, request)?)
    };
    session.docker.talk.step(&format!(
        "going back to the version and the data of {}",
        moment(target.record.taken)
    ));
    let ended = session.put_back(target, helper, true, &request.patience);
    let verdict = ended.map_err(|problem| {
        let is_untouched = target.phase().is_ok_and(|phase| {
            !matches!(phase, Phase::Returning | Phase::Restoring | Phase::Restored)
        });
        match (&aside, is_untouched) {
            (Some((point, helper)), true) => {
                match start_again(session, point, helper, &request.patience) {
                    Ok(verdict) => match verdict.trouble(&session.app) {
                        None => refused!(
                            "{problem}. {} runs as before, and nothing was changed",
                            session.app
                        ),
                        Some(reason) => Problem::Attention(format!(
                            "{problem}. The data was not touched, but {reason}"
                        )),
                    },
                    Err(second) => session.stranded(point, &second),
                }
            }
            _ => session.stranded(target, &problem),
        }
    })?;
    target.enter(Phase::Returned)?;
    if let Some((point, _)) = &aside {
        point.enter(Phase::Kept)?;
        session.free_room(point)?;
    }
    warn_about_files(session, target);
    if let Some((point, _)) = &aside {
        let taken = moment(point.record.taken);
        if point.record.is_data_only {
            Talk::done(&format!(
                "The data that was there until {taken} is kept in {}",
                volumes_of(point)
            ));
        } else {
            Talk::done(&format!(
                "What was there until {taken} is kept: volumeback back {} --to {}",
                session.app, point.record.id
            ));
        }
    }
    tell_returned(session, target, verdict, Some(since))
}

/// Stops the application and copies its present state, so that going back can
/// itself be undone.
fn set_aside<'a>(
    session: &Session<'a>,
    target: &Point,
    app: &App,
    request: &Request,
) -> Outcome<(Point, Helper<'a>)> {
    let hint = |problem: Problem| match problem {
        Problem::Refused(reason) => refused!(
            "the present state cannot be kept: {reason}. Nothing was changed. Without keeping it: volumeback back {} --discard --yes",
            session.app
        ),
        problem => problem,
    };
    // Going back needs only the settings of the old version. Those of the
    // present one are for coming here again, and its data is kept without them.
    let previous = if app.containers.is_empty() {
        None
    } else {
        match update::plan(session, &[], None) {
            Ok(plan) => Some(plan.previous),
            Err(Problem::Refused(_)) => None,
            Err(problem) => return Err(problem),
        }
    };
    if previous.is_none() {
        Talk::note(&format!(
            "the Compose file does not show what {} runs on now, so only its data is kept and not the settings",
            session.app
        ));
    }
    let more: Vec<_> = target
        .record
        .copies
        .iter()
        .map(|copy| copy.place.clone())
        .collect();
    let copied = |place: &Place| more.iter().any(|other| choice::is_same(other, place));
    let left_out = |place: &Place| {
        target
            .record
            .skipped
            .iter()
            .any(|name| name == place.name())
    };
    let mut wishes = Wishes::default();
    let places = app.places().into_keys().chain(more.clone());
    for place in places {
        let name = place.name().to_owned();
        if matches!(place, Place::Path(_)) && copied(&place) {
            wishes.copy.push(name);
        } else if matches!(place, Place::Path(_)) || left_out(&place) {
            wishes.skip.push(name);
        }
    }

    let id = session.store.new_id(&session.app)?;
    let helper = Helper::prepare(
        session.docker,
        &session.app,
        &id,
        Some(&target.record.helper),
    )?;
    let selection = select(
        session.docker,
        &helper,
        app,
        &more,
        &wishes,
        "volumeback back",
    )
    .map_err(hint)?;
    selection.check_room().map_err(hint)?;
    let moment = Moment {
        reason: Reason::Back,
        id,
        app,
        previous: previous.as_ref(),
        selection: &selection,
    };
    let mut point = session.remember(&moment, &helper)?;
    let mut copy = || -> Outcome<()> {
        session.keep_images(&point)?;
        session
            .docker
            .talk
            .step(&format!("stopping {}", session.app));
        point.enter(Phase::Copying)?;
        let stopped = session.stop()?;
        session.copy(&mut point, &stopped, &helper)?;
        session.docker.signals.check()
    };
    if let Err(problem) = copy() {
        session.docker.signals.be_firm();
        let undone = match point.phase()? {
            Phase::Preparing => abandon(session, &point).map(|()| Verdict::Good(Vec::new())),
            _ => start_again(session, &point, &helper, &request.patience),
        };
        return Err(match undone {
            Ok(verdict) => match verdict.trouble(&session.app) {
                None => problem,
                Some(reason) => Problem::Attention(format!(
                    "{problem}. {} was started again and its data was not touched, but {reason}",
                    session.app
                )),
            },
            Err(second) => session.stranded(&point, &second),
        });
    }
    Ok((point, helper))
}
