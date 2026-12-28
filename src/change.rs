//! The steps that an update, a way back and a trial share.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::app::{App, Container, Image, Place};
use crate::choice::{self, Selection, Wanted};
use crate::compose::{Compose, image_file};
use crate::docker::Docker;
use crate::health::{self, Expected, Patience, Verdict};
use crate::helper::{self, Helper, LABEL_APP, LABEL_POINT, item};
use crate::previous::Previous;
use crate::problem::{Outcome, Problem, refused};
use crate::state::{Copy, Phase, Point, Reason, Record, Store, Was, now};
use crate::talk::Talk;
use crate::text::{duration, list, size};

const KEPT: &str = "volumeback/kept";
const LONGEST_NAME: usize = 80;
/// Compose waits by itself for services that others depend on.
pub const LONGEST_START: Duration = Duration::from_hours(1);
const LABEL_STATE: &str = "volumeback.state";

/// Docker, the memory of volumeback and the application at hand.
#[derive(Debug)]
pub struct Session<'a> {
    pub docker: &'a Docker<'a>,
    pub store: &'a Store,
    pub app: String,
}

/// What a new moment is made of.
#[derive(Debug)]
pub struct Moment<'m> {
    pub reason: Reason,
    pub id: String,
    pub app: &'m App,
    pub previous: &'m Previous,
    pub selection: &'m Selection,
}

impl Session<'_> {
    /// Marks the application as being changed, for other users of this Docker.
    pub fn claim(&self, helper: &Helper) -> Outcome<()> {
        let name = self.claim_name();
        let state = self.store.root.display().to_string();
        let (app, label) = (
            format!("{LABEL_APP}={}", self.app),
            format!("{LABEL_STATE}={state}"),
        );
        let answer = self.docker.ask(&[
            "create",
            "--pull",
            "never",
            "--name",
            &name,
            "--label",
            &app,
            "--label",
            &label,
            "--network",
            "none",
            helper.image(),
            "true",
        ])?;
        if answer.is_success {
            return Ok(());
        }
        let format = format!("{{{{index .Config.Labels \"{LABEL_STATE}\"}}}}");
        let owner = self
            .docker
            .run(&["container", "inspect", "--format", &format, &name])?;
        if owner.trim() == state {
            return Ok(());
        }
        Err(refused!(
            "{} is being changed by another user, or was when that one was stopped. Its record is in {} there. When nobody is at work on it, docker rm {name} takes this mark away",
            self.app,
            owner.trim()
        ))
    }

    /// Takes the mark away. The work is done by then, so a failure is only told.
    pub fn release(&self) {
        self.docker.signals.be_firm();
        if let Err(problem) = self.remove_own_mark() {
            Talk::note(&format!(
                "the container {} could not be removed ({problem}). The next volumeback command on {} does that",
                self.claim_name(),
                self.app
            ));
        }
    }

    /// Removes a mark that a killed run of this user left, and no other.
    pub fn remove_own_mark(&self) -> Outcome<()> {
        let name = self.claim_name();
        let filter = format!("name=^/{name}$");
        let state = format!("label={LABEL_STATE}={}", self.store.root.display());
        let found = self.docker.run(&[
            "ps", "--all", "--quiet", "--filter", &filter, "--filter", &state,
        ])?;
        if !found.trim().is_empty() {
            self.docker.run(&["rm", "--force", &name])?;
        }
        Ok(())
    }

    fn claim_name(&self) -> String {
        format!("volumeback-lock-{}", self.app)
    }

    /// Remembers the running version. Changes nothing about the application.
    pub fn remember(&self, moment: &Moment, helper: &Helper) -> Outcome<Point> {
        let Moment {
            reason,
            id,
            app,
            previous,
            selection,
        } = moment;
        let mut was = Vec::new();
        for (index, container) in app.containers.iter().enumerate() {
            let image = Image::find(self.docker, &container.image)?.ok_or_else(|| {
                refused!(
                    "the image that {} runs on is no longer on this machine, so there would be no way back",
                    container.short_name()
                )
            })?;
            let version = image.version().map(str::to_owned);
            was.push(Was {
                service: container.service().to_owned(),
                image: container.config.image.clone(),
                image_id: container.image.clone(),
                repo_digests: image.repo_digests.unwrap_or_default(),
                version,
                kept: format!("{KEPT}:{}-{id}-{index}", shorten(&self.app)),
                is_running: container.is_live(),
                health: container.health().map(str::to_owned),
            });
        }
        let copies = selection
            .wanted
            .iter()
            .enumerate()
            .map(|(index, one)| Copy {
                place: one.place.clone(),
                volume: format!("volumeback-{}-{id}-{index}", self.app),
                kind: one.size.kind,
                bytes: one.size.bytes,
                spots: one.spots.clone(),
                digest: None,
            });
        let record = Record {
            id: id.clone(),
            app: self.app.clone(),
            reason: *reason,
            taken: now(),
            helper: helper.image().to_owned(),
            compose: previous.compose.clone(),
            overrides: !previous.images.is_empty(),
            was,
            copies: copies.collect(),
            skipped: selection.skipped.clone(),
        };
        let point = self.store.create(record, &previous.model)?;
        if point.record.overrides {
            point.write_images(&image_file(&previous.images))?;
        }
        Ok(point)
    }

    /// Gives every image of a moment a name of our own.
    pub fn keep_images(&self, point: &Point) -> Outcome<()> {
        for was in &point.record.was {
            self.docker
                .run(&["image", "tag", &was.image_id, &was.kept])?;
        }
        Ok(())
    }

    /// Stops every container of the application and checks that they stopped.
    pub fn stop(&self) -> Outcome<App> {
        self.docker
            .run(&["compose", "--project-name", &self.app, "stop"])?;
        let app = App::read(self.docker, &self.app)?;
        if let Some(live) = app
            .containers
            .iter()
            .chain(&app.one_offs)
            .find(|c| c.is_live())
        {
            return Err(refused!("{} does not stop", live.short_name()));
        }
        Ok(app)
    }

    /// Copies all data of a stopped application and compares every copy.
    pub fn copy(&self, point: &mut Point, app: &App, helper: &Helper) -> Outcome<()> {
        point.record.taken = now();
        let killed = app
            .containers
            .iter()
            .filter(|container| container.state.exit_code == 137);
        for container in killed {
            Talk::note(&format!(
                "{} did not end in time and was killed, so its data is as after a power failure",
                container.short_name()
            ));
        }
        let wanted: Vec<_> = point.record.copies.iter().map(wanted).collect();
        choice::check_owners(self.docker, app, &wanted)?;
        for index in 0..point.record.copies.len() {
            let copy = &point.record.copies[index];
            self.docker.talk.step(&format!(
                "copying {}, {}",
                copy.place.name(),
                size(copy.bytes)
            ));
            self.create_volume(&copy.volume, &point.record.id)?;
            let digest = helper.copy_and_compare(&copy.place, item(copy.kind), &copy.volume)?;
            point.record.copies[index].digest = Some(digest);
        }
        let room = room_of(point);
        self.create_volume(&room, &point.record.id)?;
        helper.reserve(&room, choice::RESERVED_BYTES)?;
        point.save()?;
        point.enter(Phase::Copied)
    }

    pub fn create_volume(&self, name: &str, id: &str) -> Outcome<()> {
        if self.has_volume(name)? {
            return Err(refused!("a volume named {name} exists already"));
        }
        let (app, point) = (
            format!("{LABEL_APP}={}", self.app),
            format!("{LABEL_POINT}={id}"),
        );
        self.docker
            .run(&["volume", "create", "--label", &app, "--label", &point, name])?;
        Ok(())
    }

    pub fn has_volume(&self, name: &str) -> Outcome<bool> {
        let names = self
            .docker
            .run(&["volume", "ls", "--format", "{{.Name}}"])?;
        Ok(names.lines().any(|line| line.trim() == name))
    }

    /// Removes the copies and image names of a moment, and only those.
    pub fn forget(&self, point: &Point) -> Outcome<()> {
        self.drop_copies(point)?;
        let app = App::read(self.docker, &self.app)?;
        for was in &point.record.was {
            if Image::find(self.docker, &was.kept)?.is_none() {
                continue;
            }
            let mut arguments = vec!["image", "rm", "--no-prune"];
            // Docker does not take the last name from an image that runs
            // without this, and then only takes the name. It is not used for
            // any other image, because there it removes the image itself.
            if app
                .containers
                .iter()
                .any(|c| c.is_live() && c.image == was.image_id)
            {
                arguments.push("--force");
            }
            arguments.push(&was.kept);
            self.docker.run(&arguments)?;
        }
        point.remove()
    }

    /// Gives the reserved room back. That needs none itself.
    pub fn free_room(&self, point: &Point) -> Outcome<()> {
        self.remove_volume(&room_of(point), &point.record.id)
    }

    /// Removes copies that nothing needs, because the data was not touched.
    pub fn drop_copies(&self, point: &Point) -> Outcome<()> {
        self.free_room(point)?;
        for copy in &point.record.copies {
            self.remove_volume(&copy.volume, &point.record.id)?;
        }
        Ok(())
    }

    fn remove_volume(&self, name: &str, id: &str) -> Outcome<()> {
        if !self.has_volume(name)? {
            return Ok(());
        }
        let format = format!("{{{{index .Labels \"{LABEL_POINT}\"}}}}");
        let owner = self
            .docker
            .run(&["volume", "inspect", "--format", &format, name])?;
        if owner.trim() != id {
            return Err(refused!(
                "the volume {name} was not made by volumeback, so it stays"
            ));
        }
        self.docker.run(&["volume", "rm", name])?;
        Ok(())
    }

    /// Gives every name back to the image that had it.
    pub fn restore_names(&self, point: &Point) -> Outcome<()> {
        for was in &point.record.was {
            if !can_be_named(&was.image) {
                continue;
            }
            let present = Image::find(self.docker, &was.image)?;
            if present.is_none_or(|image| image.id != was.image_id) {
                self.docker.run(&["image", "tag", &was.kept, &was.image])?;
            }
        }
        Ok(())
    }

    /// Makes sure the images of a moment are there, and fetches a lost one.
    fn find_images(&self, point: &Point) -> Outcome<()> {
        for was in &point.record.was {
            let is_right =
                |image: Option<Image>| image.is_some_and(|image| image.id == was.image_id);
            if is_right(Image::find(self.docker, &was.kept)?) {
                continue;
            }
            if Image::find(self.docker, &was.image_id)?.is_none() {
                let Some(digest) = was.repo_digests.first() else {
                    return Err(refused!(
                        "the image {} of {} is gone and was never in a registry, so the old version cannot be started",
                        was.image_id,
                        was.service
                    ));
                };
                self.docker.talk.step(&format!("fetching {digest} again"));
                self.docker.run(&["pull", "--quiet", digest])?;
            }
            self.docker
                .run(&["image", "tag", &was.image_id, &was.kept])?;
        }
        Ok(())
    }

    /// The call of Compose that gives exactly the configuration of a moment:
    /// the files of the user when they still do, otherwise the saved one.
    fn compose_of(&self, point: &Point) -> Outcome<Compose> {
        let mut compose = point.record.compose.clone();
        let saved = point.model()?;
        if point.record.overrides {
            compose
                .files
                .push(point.images_path().display().to_string());
        }
        // Files that are gone or broken by now are no reason to stop.
        let is_same = compose
            .resolve(self.docker)
            .is_ok_and(|model| model == saved);
        if !is_same {
            compose.files = vec![point.model_path().display().to_string()];
            compose.env_files.clear();
        }
        Ok(compose)
    }

    /// Runs the version of a moment again, with its data when `with_data`.
    ///
    /// It can be repeated from any state in which it was interrupted.
    pub fn put_back(
        &self,
        point: &Point,
        helper: &Helper,
        with_data: bool,
        patience: &Patience,
    ) -> Outcome<Verdict> {
        self.docker.signals.be_firm();
        self.free_room(point)?;
        let services: BTreeSet<_> = point
            .record
            .was
            .iter()
            .map(|was| was.service.as_str())
            .collect();
        self.find_images(point)?;
        if with_data {
            self.check_copies(point)?;
            self.stop()?;
            point.enter(Phase::Returning)?;
        }
        self.restore_names(point)?;
        let compose = self.compose_of(point)?;
        if with_data {
            self.remove_strangers(&services)?;
        }
        let scales = scales(point);
        let mut create = vec!["up", "--no-start", "--no-build", "--pull", "never"];
        for scale in &scales {
            create.extend(["--scale", scale]);
        }
        create.extend(&services);
        compose.run(self.docker, &create)?;
        let app = self.check_versions(point)?;
        if with_data {
            self.restore_data(point, helper, &app)?;
        }
        let running: BTreeSet<_> = point
            .record
            .was
            .iter()
            .filter(|was| was.is_running)
            .map(|was| was.service.as_str())
            .collect();
        let mut start = vec!["up", "--detach", "--no-build", "--pull", "never"];
        for scale in &scales {
            start.extend(["--scale", scale]);
        }
        start.extend(&running);
        if running.is_empty() {
            // Without names Compose would start everything.
            return Ok(Verdict::Good(Vec::new()));
        }
        let limit = patience.limit.unwrap_or(LONGEST_START);
        self.docker
            .within(limit, || compose.run(self.docker, &start))?;
        let expected: Vec<_> = running
            .iter()
            .map(|service| Expected {
                service: (*service).to_owned(),
                is_lenient: !was_healthy(point, service),
                may_end: false,
            })
            .collect();
        health::wait(self.docker, &self.app, &expected, patience)
    }

    /// Containers of services that only the new version has.
    fn remove_strangers(&self, services: &BTreeSet<&str>) -> Outcome<()> {
        let app = App::read(self.docker, &self.app)?;
        let strangers = app
            .containers
            .iter()
            .filter(|container| !services.contains(container.service()));
        for container in strangers {
            self.docker.run(&["rm", "--force", &container.id])?;
        }
        Ok(())
    }

    fn check_versions(&self, point: &Point) -> Outcome<App> {
        let app = App::read(self.docker, &self.app)?;
        for was in &point.record.was {
            let mut found = app
                .containers
                .iter()
                .filter(|container| container.service() == was.service);
            if !found.any(|container| container.image == was.image_id) {
                return Err(refused!(
                    "Compose did not make {} with its old image",
                    was.service
                ));
            }
        }
        Ok(app)
    }

    /// Reads every copy again, before anything is thrown away for it.
    pub fn check_copies(&self, point: &Point) -> Outcome<()> {
        for copy in &point.record.copies {
            if !self.has_volume(&copy.volume)? {
                return Err(refused!(
                    "the copy {} of {} is gone, so the data cannot be brought back",
                    copy.volume,
                    copy.place.name()
                ));
            }
        }
        Ok(())
    }

    /// Compares every copy with the digest of when it was made.
    pub fn read_copies(&self, point: &Point, helper: &Helper) -> Outcome<()> {
        self.free_room(point)?;
        self.check_copies(point)?;
        for copy in &point.record.copies {
            self.docker
                .talk
                .step(&format!("reading the copy of {}", copy.place.name()));
            let digest = helper.digest(&copy.volume, item(copy.kind))?;
            if copy.digest.as_ref() != Some(&digest) {
                return Err(refused!(
                    "the copy {} of {} is not what it was when it was made, so it is not used",
                    copy.volume,
                    copy.place.name()
                ));
            }
        }
        Ok(())
    }

    fn restore_data(&self, point: &Point, helper: &Helper, app: &App) -> Outcome<()> {
        let mut targets = Vec::new();
        for copy in &point.record.copies {
            targets.push((copy, target_of(copy, app)?));
        }
        let places: BTreeSet<_> = targets.iter().map(|(_, place)| place).collect();
        if places.len() != targets.len() {
            return Err(refused!("two copies would go to one place"));
        }
        let wanted: Vec<_> = targets
            .iter()
            .map(|(copy, place)| Wanted {
                place: place.clone(),
                ..wanted(copy)
            })
            .collect();
        choice::check_owners(self.docker, app, &wanted)?;
        let (sizes, _) =
            helper.measure(&targets.iter().map(|(_, place)| place).collect::<Vec<_>>())?;
        for ((copy, place), found) in targets.iter().zip(&sizes) {
            if found.is_split {
                return Err(refused!(
                    "another file system is mounted inside {}",
                    place.name()
                ));
            }
            if found.bytes + found.room < copy.bytes {
                return Err(refused!(
                    "{} needs {} and there is room for {}",
                    place.name(),
                    size(copy.bytes),
                    size(found.bytes + found.room)
                ));
            }
        }
        point.enter(Phase::Restoring)?;
        for (copy, place) in &targets {
            self.docker.talk.step(&format!(
                "bringing back {}, {}",
                place.name(),
                size(copy.bytes)
            ));
            let digest = helper.restore(&copy.volume, item(copy.kind), place)?;
            if copy.digest.as_ref() == Some(&digest) {
                continue;
            }
            if !helper.is_roughly_equal(&copy.volume, item(copy.kind), place)? {
                return Err(refused!(
                    "{} is not equal to its copy {} after it was written back",
                    place.name(),
                    copy.volume
                ));
            }
            Talk::note(&format!(
                "{} is back, but its file system keeps times in whole seconds only",
                place.name()
            ));
        }
        point.enter(Phase::Restored)
    }

    /// Says what is left to do when a way back did not end.
    pub fn stranded(&self, point: &Point, problem: &Problem) -> Problem {
        let copies = &point.record.copies;
        let is_complete = !copies.is_empty() && copies.iter().all(|copy| copy.digest.is_some());
        let data = if is_complete {
            format!(
                "Its data of {} was copied and compared. ",
                crate::text::moment(point.record.taken)
            )
        } else {
            String::new()
        };
        Problem::Attention(format!(
            "{} could not be put back as it was: {problem}. {data}When the cause is gone, go on with: volumeback back {}",
            self.app, self.app
        ))
    }
}

/// The volume that holds the reserved room of a moment.
fn room_of(point: &Point) -> String {
    format!("volumeback-{}-{}-room", point.record.app, point.record.id)
}

/// Where to look when an application is back in place and does not run well.
pub fn look_into(app: &str) -> String {
    format!(
        "docker compose --project-name {app} ps --all and docker compose --project-name {app} logs show why"
    )
}

/// How long the application was down, as a sentence.
pub fn down_for(since: Instant) -> String {
    format!("Down for {}.", duration(since.elapsed()))
}

pub fn wanted(copy: &Copy) -> Wanted {
    let size = helper::Size {
        kind: copy.kind,
        bytes: copy.bytes,
        inodes: 0,
        is_split: false,
        room: 0,
    };
    Wanted {
        place: copy.place.clone(),
        size,
        spots: copy.spots.clone(),
    }
}

/// Where the data of a copy belongs now. An anonymous volume has another name
/// in every new container, so the container is asked.
fn target_of(copy: &Copy, app: &App) -> Outcome<Place> {
    let mount_at = |container: &Container, destination: &str| {
        let mut mounts = container.mounts.iter();
        mounts
            .find(|mount| mount.destination == destination)?
            .place()
    };
    let found = copy.spots.iter().find_map(|spot| {
        let mut containers = app.containers.iter();
        let container =
            containers.find(|c| c.service() == spot.service && c.number() == spot.number)?;
        mount_at(container, &spot.destination)
    });
    match found {
        Some(Place::Path(path)) if Place::Path(path.clone()) != copy.place => Err(refused!(
            "the folder {} is mounted from {path} now",
            copy.place.name()
        )),
        Some(place) => Ok(place),
        None => Err(refused!(
            "no container mounts {} any more",
            copy.place.name()
        )),
    }
}

fn was_healthy(point: &Point, service: &str) -> bool {
    let mut all = point.record.was.iter().filter(|was| was.service == service);
    all.all(|was| was.health.as_deref() == Some("healthy"))
}

/// A digest or an identity is no name that can move.
fn can_be_named(image: &str) -> bool {
    !image.starts_with("sha256:") && !image.contains('@')
}

fn scales(point: &Point) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for was in &point.record.was {
        *counts.entry(&was.service).or_default() += 1;
    }
    let several = counts.into_iter().filter(|(_, count)| *count > 1);
    several
        .map(|(service, count)| format!("{service}={count}"))
        .collect()
}

/// A name for a tag, which may have 128 characters.
pub fn shorten(app: &str) -> String {
    app.chars().take(LONGEST_NAME).collect()
}

/// The versions of a moment, one per service.
pub fn versions(point: &Point) -> String {
    let mut seen = BTreeSet::new();
    let names: Vec<_> = point
        .record
        .was
        .iter()
        .filter(|was| seen.insert(&was.service))
        .map(|was| match &was.version {
            Some(version) => format!("{} ({version})", was.image),
            None => was.image.clone(),
        })
        .collect();
    list(&names)
}
