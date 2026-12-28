//! Shows the applications of a Docker, their data and their copies.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::app::{self, App, Container, Image, PROJECT, Place};
use crate::docker::Docker;
use crate::helper::LABEL_POINT;
use crate::problem::{Outcome, Problem, refused};
use crate::state::{Phase, Point, Reason, Store};
use crate::talk::Talk;
use crate::text::{count, list, moment, quote, size};

const REFUSALS: usize = 5;
const PAUSE: Duration = Duration::from_millis(500);

#[derive(Debug, Serialize)]
pub struct Listed {
    pub application: String,
    /// `running`, `partly running` or `stopped`.
    pub state: &'static str,
    pub interrupted: bool,
    pub services: Vec<Service>,
    pub places: Vec<Data>,
    pub copies: Vec<Kept>,
}

#[derive(Debug, Serialize)]
pub struct Service {
    #[serde(rename = "service")]
    pub name: String,
    pub container: String,
    pub image: String,
    pub image_id: String,
    /// What the maker of the image calls it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Data {
    pub kind: &'static str,
    pub name: String,
    pub writable: bool,
    pub services: Vec<String>,
    /// As Docker rounds it. Only for volumes, and only for one application.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Kept {
    pub id: String,
    pub reason: Reason,
    pub phase: Phase,
    pub taken: i64,
    pub bytes: u64,
    pub images: Vec<String>,
    pub volumes: Vec<String>,
    pub skipped: Vec<String>,
}

fn kept(point: &Point) -> Outcome<Kept> {
    let images: BTreeSet<_> = point
        .record
        .was
        .iter()
        .map(|was| was.image.clone())
        .collect();
    Ok(Kept {
        id: point.record.id.clone(),
        reason: point.record.reason,
        phase: point.phase()?,
        taken: point.record.taken,
        bytes: point.record.copies.iter().map(|copy| copy.bytes).sum(),
        images: images.into_iter().collect(),
        volumes: point
            .record
            .copies
            .iter()
            .map(|copy| copy.volume.clone())
            .collect(),
        skipped: point.record.skipped.clone(),
    })
}

fn describe(store: &Store, app: &App) -> Outcome<Listed> {
    let live = app
        .containers
        .iter()
        .filter(|container| container.is_live())
        .count();
    let all = app
        .containers
        .iter()
        .filter(|container| !container.is_done())
        .count();
    let state = match live {
        0 => "stopped",
        live if live >= all => "running",
        _ => "partly running",
    };
    let services = app.containers.iter().map(|container| Service {
        name: container.service().to_owned(),
        container: container.short_name().to_owned(),
        image: container.config.image.clone(),
        image_id: container.image.clone(),
        version: None,
        state: container.state.status.clone(),
        health: container.health().map(str::to_owned),
    });
    let places = app.places().into_iter().map(|(place, mounts)| {
        let services: BTreeSet<_> = mounts
            .iter()
            .map(|(container, _)| container.service().to_owned())
            .collect();
        Data {
            kind: if matches!(place, Place::Volume(_)) {
                "volume"
            } else {
                "folder"
            },
            name: place.name().to_owned(),
            writable: mounts.iter().any(|(_, mount)| mount.is_writable),
            services: services.into_iter().collect(),
            size: None,
        }
    });
    let copies = store
        .points(&app.name)?
        .iter()
        .map(kept)
        .collect::<Outcome<Vec<_>>>()?;
    Ok(Listed {
        application: app.name.clone(),
        state,
        interrupted: copies.iter().any(|copy| copy.phase.is_open()),
        services: services.collect(),
        places: places.collect(),
        copies,
    })
}

/// Every application that has containers or copies.
pub fn all(docker: &Docker, store: &Store) -> Outcome<Vec<Listed>> {
    let filter = format!("label={PROJECT}");
    let mut apps: BTreeMap<String, Vec<Container>> = BTreeMap::new();
    for name in store.apps()? {
        apps.insert(name, Vec::new());
    }
    for container in app::inspect(docker, &["--filter", &filter])? {
        // The containers of a trial are not an application.
        if container.label_of(LABEL_POINT).is_empty() && !container.is_one_off() {
            apps.entry(container.label_of(PROJECT).to_owned())
                .or_default()
                .push(container);
        }
    }
    let mut listed = Vec::new();
    for (name, containers) in apps {
        let one = describe(
            store,
            &App {
                name,
                containers,
                one_offs: Vec::new(),
            },
        )?;
        if !one.services.is_empty() || !one.copies.is_empty() {
            listed.push(one);
        }
    }
    Ok(listed)
}

/// The size of every volume. Docker walks through all of them for this, which
/// can fail while other programs make and remove some, so it is asked again.
fn read_sizes(docker: &Docker) -> Outcome<BTreeMap<String, String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Volume {
        name: String,
        size: String,
    }
    let ask = || -> Outcome<Vec<Vec<Volume>>> {
        docker.read_lines(&["system", "df", "--verbose", "--format", "{{json .Volumes}}"])
    };
    let mut answer = ask();
    for _ in 0..REFUSALS {
        if !matches!(answer, Err(Problem::Docker { .. })) {
            break;
        }
        std::thread::sleep(PAUSE);
        answer = ask();
    }
    let volumes = answer?.into_iter().flatten();
    Ok(volumes.map(|volume| (volume.name, volume.size)).collect())
}

/// One application, with versions and sizes.
pub fn one(docker: &Docker, store: &Store, name: &str) -> Outcome<Listed> {
    let app = App::read(docker, name)?;
    let mut listed = describe(store, &app)?;
    if listed.services.is_empty() && listed.copies.is_empty() {
        return Err(refused!(
            "there is no application named {name}. volumeback list shows the names"
        ));
    }
    for service in &mut listed.services {
        let image = Image::find(docker, &service.image_id)?;
        service.version = image.and_then(|image| image.version().map(str::to_owned));
    }
    let sizes = match read_sizes(docker) {
        Ok(sizes) => sizes,
        Err(problem @ Problem::Docker { .. }) => {
            Talk::note(&format!(
                "the sizes of the volumes are not known: {problem}"
            ));
            BTreeMap::new()
        }
        Err(problem) => return Err(problem),
    };
    for place in listed
        .places
        .iter_mut()
        .filter(|place| place.kind == "volume")
    {
        place.size = sizes.get(&place.name).cloned();
    }
    Ok(listed)
}

/// The overview as lines of text.
pub fn table(listed: &[Listed]) -> Vec<String> {
    let rows: Vec<_> = listed
        .iter()
        .map(|one| {
            let state = if one.interrupted {
                "interrupted"
            } else {
                one.state
            };
            let copies = one
                .copies
                .iter()
                .filter(|copy| copy.phase != Phase::Abandoned);
            let bytes: u64 = copies.clone().map(|copy| copy.bytes).sum();
            let copies = match copies.count() {
                0 => "no copies".to_owned(),
                1 => format!("1 copy, {}", size(bytes)),
                several => format!("{several} copies, {}", size(bytes)),
            };
            [
                one.application.clone(),
                state.to_owned(),
                count(one.services.len(), "container"),
                count(
                    one.places.iter().filter(|place| place.writable).count(),
                    "writable place",
                ),
                copies,
            ]
        })
        .collect();
    let mut widths = [0; 5];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |row: &[String; 5]| {
        let cells: Vec<_> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        cells.join("  ").trim_end().to_owned()
    };
    rows.iter().map(line).collect()
}

/// One application as lines of text.
pub fn details(one: &Listed) -> Vec<String> {
    let mut lines = vec![format!("{}, {}", one.application, one.state)];
    for service in &one.services {
        let version = service
            .version
            .as_ref()
            .map_or_default(|version| format!(" ({version})"));
        let health = service
            .health
            .as_ref()
            .map_or_default(|health| format!(", {health}"));
        lines.push(format!(
            "  {}  {}{version}, {}{health}",
            service.container, service.image, service.state
        ));
        lines.push(format!("    {}", service.image_id));
    }
    lines.push(if one.places.is_empty() {
        "no data outside the containers".into()
    } else {
        "data".into()
    });
    for place in &one.places {
        let size = place
            .size
            .as_ref()
            .map_or_default(|size| format!(", {size}"));
        let access = if place.writable { "" } else { ", read-only" };
        lines.push(format!(
            "  {} {}{size}{access}, in {}",
            place.kind,
            quote(&place.name),
            list(&place.services)
        ));
    }
    if !one.copies.is_empty() {
        lines.push("copies".into());
    }
    for copy in &one.copies {
        lines.push(format!(
            "  {}  {}, {}: {}",
            copy.id,
            moment(copy.taken),
            size(copy.bytes),
            meaning(copy)
        ));
        if !copy.skipped.is_empty() {
            let names: Vec<_> = copy.skipped.iter().map(|name| quote(name)).collect();
            lines.push(format!("    without {}", list(&names)));
        }
        lines.extend(copy.volumes.iter().map(|volume| format!("    {volume}")));
    }
    if let Some(copy) = one.copies.iter().find(|copy| copy.phase == Phase::Halfway) {
        lines.push(format!(
            "A run was closed halfway, so the data of {} may be incomplete. volumeback back {} --to {} goes back to the copy.",
            one.application, one.application, copy.id
        ));
    }
    if one.interrupted {
        lines.push(format!(
            "A run was interrupted. volumeback back {} goes on with it.",
            one.application
        ));
    }
    lines
}

fn meaning(copy: &Kept) -> String {
    let images = list(&copy.images);
    match (copy.phase, copy.reason) {
        (phase, _) if phase.is_open() => format!("interrupted, {images}"),
        (Phase::Updated, _) => format!("before the update from {images}"),
        (Phase::Returned, _) => format!("{images}, went back to it"),
        (Phase::Halfway, _) => format!("{images}, closed halfway, the data may be incomplete"),
        (Phase::Abandoned, _) => format!("{images}, not needed"),
        (_, Reason::Back) => format!("{images}, before going back"),
        _ => images,
    }
}

/// The names of the volumes that are ours but that no record of this user knows.
pub fn strangers(docker: &Docker, store: &Store) -> Outcome<Vec<String>> {
    let filter = format!("label={LABEL_POINT}");
    let names = docker.run(&["volume", "ls", "--quiet", "--filter", &filter])?;
    let mut known = BTreeSet::new();
    for app in store.apps()? {
        for point in store.points(&app)? {
            known.extend(point.record.copies.into_iter().map(|copy| copy.volume));
        }
    }
    let unknown = names
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !known.contains(*name));
    Ok(unknown.map(str::to_owned).collect())
}

pub fn as_json(listed: &Listed) -> Outcome<String> {
    serde_json::to_string(listed).map_err(|error| Problem::State {
        path: "stdout".into(),
        source: error.into(),
    })
}
