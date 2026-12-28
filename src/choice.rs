//! Decides which data is copied, and refuses what is not safe to touch.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::app::{self, App, Container, Image, Mount, PROJECT, Place};
use crate::docker::Docker;
use crate::helper::{Helper, Kind, Room, Size};
use crate::problem::{Outcome, Problem, refused};
use crate::state::Spot;
use crate::text::{list, quote, size};

/// Room that is taken beside the copies and given back when going back. Docker
/// cannot even start a container on a disk that the new version has filled.
pub const RESERVED_BYTES: u64 = 64 << 20;
/// Room that has to be left after that, for logs.
const SPARE_BYTES: u64 = 64 << 20;
const SPARE_SHARE: u64 = 50;
const SPARE_INODES: u64 = 1000;

/// Folders of the system. Going back would empty one before it fills it.
const NEVER_COPIED: [&str; 20] = [
    "/",
    "/bin",
    "/boot",
    "/etc",
    "/home",
    "/lib",
    "/lib64",
    "/media",
    "/mnt",
    "/opt",
    "/private",
    "/root",
    "/sbin",
    "/srv",
    "/usr",
    "/var",
    "/var/lib",
    "/var/lib/docker",
    "/Users",
    "/Volumes",
];
/// What is below these is made by the kernel or by a running program.
const NO_DATA: [&str; 5] = ["/proc", "/sys", "/dev", "/run", "/var/run"];

/// What the user said about places.
#[derive(Debug, Clone, Default)]
pub struct Wishes {
    pub copy: Vec<String>,
    pub skip: Vec<String>,
}

/// A place that will be copied.
#[derive(Debug, Clone)]
pub struct Wanted {
    pub place: Place,
    pub size: Size,
    pub spots: Vec<Spot>,
}

#[derive(Debug, Clone)]
pub struct Selection {
    pub wanted: Vec<Wanted>,
    /// Writable places that are not copied.
    pub skipped: Vec<String>,
    pub room: Room,
}

impl Selection {
    pub fn bytes(&self) -> u64 {
        self.wanted.iter().map(|wanted| wanted.size.bytes).sum()
    }

    /// Refuses when the copies would not fit.
    pub fn check_room(&self) -> Outcome<()> {
        let bytes = self.bytes();
        let needed = bytes + bytes / SPARE_SHARE + RESERVED_BYTES + SPARE_BYTES;
        if self.room.bytes < needed {
            return Err(refused!(
                "the copies need {} where Docker keeps its volumes, and {} is free",
                size(needed),
                size(self.room.bytes)
            ));
        }
        let files = self
            .wanted
            .iter()
            .map(|wanted| wanted.size.inodes)
            .sum::<u64>()
            + SPARE_INODES;
        if self.room.inodes.is_some_and(|free| free < files) {
            return Err(refused!(
                "the copies need room for {files} files where Docker keeps its volumes, and there is less"
            ));
        }
        Ok(())
    }
}

/// Makes a path absolute without asking the file system.
pub fn absolute(path: &str) -> String {
    let mut whole = PathBuf::new();
    let joined = std::env::current_dir().unwrap_or_default().join(path);
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                whole.pop();
            }
            Component::CurDir => {}
            part => whole.push(part),
        }
    }
    whole.to_string_lossy().into_owned()
}

fn is_below(path: &str, folder: &str) -> bool {
    Path::new(path).starts_with(folder)
}

/// Whether two places share content.
fn overlap(one: &Place, other: &Place) -> bool {
    match (one, other) {
        (Place::Path(one), Place::Path(other)) => {
            let (one, other) = (real(one), real(other));
            is_below(&one, &other) || is_below(&other, &one)
        }
        _ => one == other,
    }
}

pub fn spot(container: &Container, mount: &Mount) -> Spot {
    Spot {
        service: container.service().to_owned(),
        number: container.number().to_owned(),
        destination: mount.destination.clone(),
    }
}

/// A place that a version can write to, and where containers mount it now.
#[derive(Debug)]
struct Found {
    place: Place,
    spots: Vec<Spot>,
}

/// Every place that the running containers or `more` can write to.
fn writable(app: &App, more: &[Place]) -> Vec<Found> {
    let mut found = Vec::new();
    let mut missing: Vec<_> = more.to_vec();
    for (place, mounts) in app.places() {
        let is_wanted_too = missing.iter().any(|other| is_same(other, &place));
        missing.retain(|other| !is_same(other, &place));
        if is_wanted_too || mounts.iter().any(|(_, mount)| mount.is_writable) {
            let spots = mounts
                .iter()
                .map(|(container, mount)| spot(container, mount))
                .collect();
            found.push(Found { place, spots });
        }
    }
    for place in missing {
        if !found.iter().any(|one| is_same(&one.place, &place)) {
            found.push(Found {
                place,
                spots: Vec::new(),
            });
        }
    }
    found
}

/// Decides about every place that the running version can write to, and about
/// `more`, which the version that comes next can write to.
pub fn select(
    docker: &Docker,
    helper: &Helper,
    app: &App,
    more: &[Place],
    wishes: &Wishes,
    command: &str,
) -> Outcome<Selection> {
    let found = writable(app, more);
    let read_only: Vec<_> = app.places().into_keys().collect();
    let known: Vec<_> = found
        .iter()
        .map(|one| &one.place)
        .chain(&read_only)
        .collect();
    check_wishes(wishes, &known, app)?;

    let (mounted, new): (Vec<_>, Vec<_>) = found.into_iter().partition(|one| !one.spots.is_empty());
    let (sizes, room) =
        helper.measure(&mounted.iter().map(|one| &one.place).collect::<Vec<_>>())?;
    let mut measured: Vec<_> = mounted.into_iter().zip(sizes).collect();
    for one in new {
        // Measuring a volume that is not there would make it.
        if matches!(&one.place, Place::Volume(name) if !app::has_volume(docker, name)?) {
            continue;
        }
        if let Some(size) = helper.measure_if_there(&one.place)? {
            measured.push((one, size));
        }
    }

    let (mut wanted, mut undecided) = (Vec::new(), Vec::new());
    let (mut skipped, mut unwanted) = (Vec::new(), Vec::new());
    for (Found { place, spots }, size) in measured {
        let is_named = |names: &[String]| names.iter().any(|name| matches(&place, name));
        let is_dataless = size.kind == Kind::Other
            || matches!(&place, Place::Path(path) if NO_DATA.iter().any(|folder| is_below(path, folder)));
        if is_named(&wishes.skip) {
            skipped.push(place.name().to_owned());
            unwanted.push(place);
        } else if is_dataless {
            skipped.push(place.name().to_owned());
        } else if matches!(place, Place::Volume(_)) || is_named(&wishes.copy) {
            wanted.push(Wanted { place, size, spots });
        } else {
            undecided.push((place, size));
        }
    }
    for inner in &unwanted {
        if let Some(outer) = wanted.iter().find(|one| covers(&one.place, inner)) {
            return Err(refused!(
                "{} is inside {}, so it cannot be left out when that is copied. Say --copy for both or --skip for both, or mount them from separate folders",
                inner.name(),
                outer.place.name()
            ));
        }
    }
    let outer: Vec<_> = wanted.iter().map(|one| one.place.clone()).collect();
    let is_inside_another = |place: &Place| {
        outer
            .iter()
            .any(|other| other != place && covers(other, place))
    };
    undecided.retain(|(place, _)| !is_inside_another(place));
    wanted.retain(|one| !is_inside_another(&one.place));
    if !undecided.is_empty() {
        return Err(ask_about(&undecided, command));
    }
    for one in &wanted {
        check_place(one)?;
    }
    check_owners(docker, app, &wanted)?;
    Ok(Selection {
        wanted,
        skipped,
        room,
    })
}

/// The path behind symbolic links, where this machine knows it.
fn real(path: &str) -> String {
    std::fs::canonicalize(path).map_or_else(
        |_| path.to_owned(),
        |real| real.to_string_lossy().into_owned(),
    )
}

pub fn is_same(one: &Place, other: &Place) -> bool {
    match (one, other) {
        (Place::Path(one), Place::Path(other)) => one == other || real(one) == real(other),
        _ => one == other,
    }
}

/// Whether the second is a folder or file inside the first.
pub fn covers(folder: &Place, inner: &Place) -> bool {
    matches!((folder, inner), (Place::Path(folder), Place::Path(inner))
        if real(inner) != real(folder) && is_below(&real(inner), &real(folder)))
}

fn matches(place: &Place, name: &str) -> bool {
    match place {
        Place::Volume(volume) => volume == name,
        Place::Path(_) => is_same(place, &Place::Path(absolute(name))),
    }
}

fn check_wishes(wishes: &Wishes, places: &[&Place], app: &App) -> Outcome<()> {
    for name in wishes.copy.iter().chain(&wishes.skip) {
        if !places.iter().any(|place| matches(place, name)) {
            return Err(Problem::Usage(format!(
                "{} mounts no volume or folder {name}",
                app.name
            )));
        }
        if wishes.copy.contains(name) && wishes.skip.contains(name) {
            return Err(Problem::Usage(format!(
                "{name} cannot be both copied and skipped"
            )));
        }
    }
    Ok(())
}

fn ask_about(undecided: &[(Place, Size)], command: &str) -> Problem {
    let folders: Vec<_> = undecided
        .iter()
        .map(|(place, found)| format!("{} ({})", quote(place.name()), size(found.bytes)))
        .collect();
    let options: Vec<_> = undecided
        .iter()
        .map(|(place, _)| format!("--copy {}", quote(place.name())))
        .collect();
    refused!(
        "the application can write to {}, which only you can judge. Say --copy for each that has to come back with the old version, and --skip for each that does not. To copy all: {command} {}",
        list(&folders),
        options.join(" ")
    )
}

fn check_place(one: &Wanted) -> Outcome<()> {
    let name = one.place.name();
    if let Place::Path(path) = &one.place
        && NEVER_COPIED.contains(&path.as_str())
    {
        return Err(refused!(
            "{path} is a folder of the system, which volumeback does not replace"
        ));
    }
    if one.size.is_split {
        return Err(refused!(
            "another file system is mounted inside {name}, which a copy would leave out. Say --skip for it, or mount that one in the container by itself"
        ));
    }
    Ok(())
}

/// Refuses places that another application uses too.
pub fn check_owners(docker: &Docker, app: &App, wanted: &[Wanted]) -> Outcome<()> {
    let volumes: Vec<_> = wanted
        .iter()
        .filter_map(|one| match &one.place {
            Place::Volume(name) => Some(name.as_str()),
            Place::Path(_) => None,
        })
        .collect();
    for (name, owner) in volume_owners(docker, &volumes)? {
        if owner != app.name {
            return Err(refused!(
                "the volume {name} belongs to the application {owner}. Say --skip {name} to leave it out"
            ));
        }
    }
    let own: BTreeSet<_> = app
        .containers
        .iter()
        .chain(&app.one_offs)
        .map(|c| c.id.as_str())
        .collect();
    for other in app::inspect(docker, &[])? {
        if own.contains(other.id.as_str()) || other.label_of(PROJECT) == app.name {
            continue;
        }
        let writes = other.mounts.iter().filter(|mount| mount.is_writable);
        for place in writes.filter_map(Mount::place) {
            if let Some(one) = wanted.iter().find(|one| overlap(&one.place, &place)) {
                let name = one.place.name();
                return Err(refused!(
                    "the container {} is not part of {} and can write to {name} too. Say --skip {} to leave it out",
                    other.short_name(),
                    app.name,
                    quote(name)
                ));
            }
        }
    }
    Ok(())
}

fn volume_owners(docker: &Docker, volumes: &[&str]) -> Outcome<BTreeMap<String, String>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Volume {
        name: String,
        labels: Option<BTreeMap<String, String>>,
    }
    if volumes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut arguments = vec!["volume", "inspect"];
    arguments.extend(volumes);
    let found: Vec<Volume> = docker.read(&arguments)?;
    let owned = found.into_iter().filter_map(|volume| {
        let owner = volume.labels?.remove(PROJECT)?;
        Some((volume.name, owner))
    });
    Ok(owned.collect())
}

/// Why the new image certainly cannot read the data of the old one.
pub fn cannot_read(old: &Image, new: &Image) -> Option<String> {
    let versions = |name: &str| Some((old.env(name)?.to_owned(), new.env(name)?.to_owned()));
    if let Some((before, after)) = versions("PG_MAJOR")
        && before != after
    {
        return Some(format!(
            "PostgreSQL {after} does not start on the data of PostgreSQL {before}"
        ));
    }
    for (name, title) in [
        ("MYSQL_VERSION", "MySQL"),
        ("MARIADB_VERSION", "MariaDB"),
        ("MONGO_VERSION", "MongoDB"),
    ] {
        if let Some((before, after)) = versions(name)
            && major(&after) < major(&before)
        {
            return Some(format!(
                "{title} {after} does not start on the data of {title} {before}"
            ));
        }
    }
    None
}

/// The first two numbers of a version, past an epoch such as `1:`.
fn major(version: &str) -> Vec<u32> {
    let version = version.rsplit_once(':').map_or(version, |(_, rest)| rest);
    let numbers = version
        .split(|c: char| !c.is_ascii_digit())
        .map_while(|part| part.parse().ok());
    numbers.take(2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Config;

    fn image(env: &str) -> Image {
        let config = Config {
            env: Some(vec![env.to_owned()]),
            ..Config::default()
        };
        Image {
            id: String::new(),
            repo_digests: None,
            config: Some(config),
        }
    }

    #[test]
    fn knows_which_databases_cannot_read_old_data() {
        let refuses = |old, new| cannot_read(&image(old), &image(new)).is_some();
        assert!(refuses("PG_MAJOR=17", "PG_MAJOR=18"));
        assert!(refuses("PG_MAJOR=17", "PG_MAJOR=16"));
        assert!(!refuses("PG_MAJOR=17", "PG_MAJOR=17"));
        assert!(refuses(
            "MYSQL_VERSION=8.4.3-1debian12",
            "MYSQL_VERSION=8.0.40-1debian12"
        ));
        assert!(!refuses("MYSQL_VERSION=8.0.40", "MYSQL_VERSION=8.4.3"));
        assert!(!refuses(
            "MARIADB_VERSION=1:11.8.10+maria",
            "MARIADB_VERSION=1:11.8.2+maria"
        ));
        assert!(refuses(
            "MARIADB_VERSION=1:12.0.1+maria",
            "MARIADB_VERSION=1:11.8.2+maria"
        ));
        assert!(!refuses("OTHER=2", "PG_MAJOR=18"));
    }

    #[test]
    fn makes_paths_absolute() {
        assert_eq!(absolute("/srv/a/../b/./c/"), "/srv/b/c");
        assert!(absolute("data").ends_with("/data"));
        assert!(is_below("/srv/a", "/srv") && !is_below("/srvx", "/srv"));
    }

    #[test]
    fn needs_room_for_the_copies_and_more() {
        let size = Size {
            kind: Kind::Folder,
            bytes: 100 << 20,
            inodes: 10,
            is_split: false,
            room: 0,
        };
        let wanted = vec![Wanted {
            place: Place::Volume("a".into()),
            size,
            spots: Vec::new(),
        }];
        let with = |bytes, inodes| {
            let room = Room { bytes, inodes };
            Selection {
                wanted: wanted.clone(),
                skipped: Vec::new(),
                room,
            }
            .check_room()
            .is_ok()
        };
        assert!(with(300 << 20, None));
        assert!(!with(220 << 20, None));
        assert!(!with(300 << 20, Some(1000)));
        assert!(with(300 << 20, Some(1010)));
    }
}
