//! What is remembered about an update, so that any run can finish or undo it.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::fs::{FlockOperation, flock};
use rustix::io::{FdFlags, fcntl_setfd};
use serde::{Deserialize, Serialize};

use crate::app::Place;
use crate::compose::{Compose, Model};
use crate::docker::Docker;
use crate::helper::{self, Kind};
use crate::problem::{Outcome, Problem, refused};
use crate::text;

const RECORD: &str = "record.json";
const MODEL: &str = "previous.json";
const JOURNAL: &str = "journal";
const IMAGES: &str = "images.json";
const SLOT: usize = 64;
const SLOTS: usize = 64;
const PATIENCE: Duration = Duration::from_secs(120);

/// How far an update or a way back has come. Each is written before the work
/// that it names begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Images are fetched and may have moved names. The application runs.
    Preparing,
    /// The application is being stopped and copied. Its data is untouched.
    Copying,
    /// The copies are complete and compared.
    Copied,
    /// The new version is being started and may change the data.
    Starting,
    /// The new version runs and has not passed yet.
    Started,
    /// The new version passed.
    Updated,
    /// The old version is being put back. Data is untouched so far.
    Returning,
    /// The data is being put back.
    Restoring,
    /// The data is back and the old version is being started.
    Restored,
    /// The old version runs with its data.
    Returned,
    /// Nothing was changed in the end.
    Abandoned,
    /// A copy made before going back, which is complete.
    Kept,
    /// A complete copy, from a run that was closed while the data was being
    /// put back, so that the data of the application may be incomplete.
    Halfway,
}

impl Phase {
    pub fn is_open(self) -> bool {
        !matches!(
            self,
            Self::Updated | Self::Returned | Self::Abandoned | Self::Kept | Self::Halfway
        )
    }

    fn word(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Copying => "copying",
            Self::Copied => "copied",
            Self::Starting => "starting",
            Self::Started => "started",
            Self::Updated => "updated",
            Self::Returning => "returning",
            Self::Restoring => "restoring",
            Self::Restored => "restored",
            Self::Returned => "returned",
            Self::Abandoned => "abandoned",
            Self::Kept => "kept",
            Self::Halfway => "halfway",
        }
    }

    fn read(word: &str) -> Option<Self> {
        let all = [
            Self::Preparing,
            Self::Copying,
            Self::Copied,
            Self::Starting,
            Self::Started,
            Self::Updated,
            Self::Returning,
            Self::Restoring,
            Self::Restored,
            Self::Returned,
            Self::Abandoned,
            Self::Kept,
            Self::Halfway,
        ];
        all.into_iter().find(|phase| phase.word() == word)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// Made by `update`, before the new version started.
    Update,
    /// Made by `back`, of what it was about to replace.
    Back,
    /// Made by `try`, and always removed again.
    Trial,
}

/// One container as it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Was {
    pub service: String,
    pub image: String,
    pub image_id: String,
    pub repo_digests: Vec<String>,
    pub version: Option<String>,
    /// The name of our own that keeps the image from being cleaned up. Empty
    /// when only data is kept.
    pub kept: String,
    pub container: String,
    pub is_running: bool,
    pub health: Option<String>,
}

/// A place in one container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spot {
    pub service: String,
    pub number: String,
    pub destination: String,
}

/// The copy of one volume or folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copy {
    pub place: Place,
    pub volume: String,
    pub kind: Kind,
    pub bytes: u64,
    pub spots: Vec<Spot>,
    /// Set once the copy was compared with its source.
    pub digest: Option<String>,
}

/// A moment to go back to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub app: String,
    pub reason: Reason,
    /// When the application stood still, in seconds since 1970.
    pub taken: i64,
    pub helper: String,
    pub compose: Compose,
    /// The Compose files name other images than the version of this moment.
    pub overrides: bool,
    pub was: Vec<Was>,
    pub copies: Vec<Copy>,
    /// The settings are not known, so only the data can be brought back by hand.
    pub is_data_only: bool,
    /// Places that were left out, as the user asked.
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Point {
    pub directory: PathBuf,
    pub record: Record,
}

/// Everything remembered about the applications of one Docker.
#[derive(Debug)]
pub struct Store {
    pub root: PathBuf,
}

/// Held while an application is being changed.
#[derive(Debug)]
pub struct Lock {
    _owner: File,
    _work: File,
}

pub fn now() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
}

fn at<T>(path: &Path, result: io::Result<T>) -> Outcome<T> {
    result.map_err(|source| Problem::State {
        path: path.to_owned(),
        source,
    })
}

fn base() -> Option<PathBuf> {
    let set = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let home = set("HOME");
    set("XDG_STATE_HOME").or_else(|| {
        let below = if cfg!(target_os = "macos") {
            "Library/Application Support"
        } else {
            ".local/state"
        };
        home.map(|home| home.join(below))
    })
}

impl Store {
    pub fn open(docker: &Docker) -> Outcome<Self> {
        let id = docker.run(&["info", "--format", "{{.ID}}"])?;
        let id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        if id.is_empty() {
            return Err(refused!("this Docker does not tell its identity"));
        }
        let base = base().ok_or_else(|| refused!("neither HOME nor XDG_STATE_HOME is set"))?;
        Ok(Self {
            root: base.join("volumeback").join(id),
        })
    }

    /// The start of every path that is ours.
    pub fn prefix(&self) -> String {
        let ours = self.root.parent().unwrap_or(&self.root);
        format!("{}/", ours.display())
    }

    fn directory(&self, app: &str) -> PathBuf {
        self.root.join(app)
    }

    /// Waits for what a killed run left at work, and refuses beside a live one.
    pub fn lock(&self, docker: &Docker, app: &str) -> Outcome<Lock> {
        let directory = self.directory(app);
        make_directory(&directory)?;
        let owner = open_lock(&directory.join("owner.lock"))?;
        if flock(&owner, FlockOperation::NonBlockingLockExclusive).is_err() {
            return Err(refused!("another volumeback is working on {app}"));
        }
        // Every docker command inherits this one, so it stays taken while one
        // of a killed run is still at work.
        let path = directory.join("work.lock");
        let work = open_lock(&path)?;
        at(
            &path,
            fcntl_setfd(&work, FdFlags::empty()).map_err(io::Error::from),
        )?;
        let until = Instant::now() + PATIENCE;
        let mut is_told = false;
        while flock(&work, FlockOperation::NonBlockingLockExclusive).is_err() {
            if !is_told {
                docker
                    .talk
                    .step("waiting for a docker command of a run that was killed");
                self.end_helpers(docker, app)?;
                is_told = true;
            }
            if Instant::now() >= until {
                return Err(refused!(
                    "a docker command of a run that was killed is still at work on {app}. Wait until it ends, or end it, and try again"
                ));
            }
            docker.signals.check()?;
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(Lock {
            _owner: owner,
            _work: work,
        })
    }

    /// Copying containers of a killed run are of no use any more.
    fn end_helpers(&self, docker: &Docker, app: &str) -> Outcome<()> {
        for point in self.points(app)? {
            let name = format!("volumeback-{app}-{}", point.record.id);
            helper::remove_container(docker, &name)?;
        }
        Ok(())
    }

    pub fn apps(&self) -> Outcome<Vec<String>> {
        let mut names = Vec::new();
        for entry in entries(&self.root)? {
            names.extend(
                entry
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned),
            );
        }
        names.sort();
        Ok(names)
    }

    /// Every remembered moment of an application, the oldest first.
    pub fn points(&self, app: &str) -> Outcome<Vec<Point>> {
        let mut points = Vec::new();
        for directory in entries(&self.directory(app))? {
            let path = directory.join(RECORD);
            // A run that was killed before the record existed changed nothing.
            if !directory.is_dir() || !path.exists() {
                continue;
            }
            let text = at(&path, fs::read_to_string(&path))?;
            let record: Record = serde_json::from_str(&text).map_err(|error| Problem::State {
                path,
                source: error.into(),
            })?;
            points.push(Point { directory, record });
        }
        points.sort_by(|a, b| a.record.id.cmp(&b.record.id));
        Ok(points)
    }

    /// A name for a new moment. Names sort by time.
    pub fn new_id(&self, app: &str) -> Outcome<String> {
        let mut time = now();
        let newest = self.points(app)?.pop().map(|point| point.record.id);
        loop {
            let id = text::name_of_moment(time)
                .ok_or_else(|| refused!("the clock of this machine is wrong"))?;
            let is_new = newest.as_ref().is_none_or(|newest| id > *newest);
            if is_new && !self.directory(app).join(&id).exists() {
                return Ok(id);
            }
            time += 1;
        }
    }

    pub fn create(&self, record: Record, model: &Model) -> Outcome<Point> {
        let directory = self.directory(&record.app).join(&record.id);
        make_directory(&directory)?;
        let point = Point { directory, record };
        write(&point.directory.join(MODEL), model.0.to_string().as_bytes())?;
        // A full disk must not keep a later phase from being written.
        write(&point.directory.join(JOURNAL), &[b' '; SLOT * SLOTS])?;
        point.enter(Phase::Preparing)?;
        point.save()?;
        Ok(point)
    }
}

impl Point {
    pub fn save(&self) -> Outcome<()> {
        let text = serde_json::to_vec_pretty(&self.record).map_err(|error| Problem::State {
            path: self.directory.join(RECORD),
            source: error.into(),
        })?;
        write(&self.directory.join(RECORD), &text)
    }

    pub fn model(&self) -> Outcome<Model> {
        let path = self.model_path();
        Model::parse(&at(&path, fs::read_to_string(&path))?)
    }

    pub fn model_path(&self) -> PathBuf {
        self.directory.join(MODEL)
    }

    pub fn images_path(&self) -> PathBuf {
        self.directory.join(IMAGES)
    }

    pub fn write_images(&self, text: &str) -> Outcome<()> {
        write(&self.images_path(), text.as_bytes())
    }

    pub fn write_log(&self, text: &str) -> Outcome<PathBuf> {
        let path = self.directory.join("failed.log");
        write(&path, text.as_bytes())?;
        Ok(path)
    }

    /// Every phase so far with its time.
    pub fn history(&self) -> Outcome<Vec<(Phase, i64)>> {
        let path = self.directory.join(JOURNAL);
        let mut text = String::new();
        at(
            &path,
            File::open(&path).and_then(|mut file| file.read_to_string(&mut text)),
        )?;
        let entries = text.lines().filter_map(|line| {
            let (word, time) = line.trim().split_once(' ')?;
            Some((Phase::read(word)?, time.trim().parse().ok()?))
        });
        Ok(entries.collect())
    }

    pub fn phase(&self) -> Outcome<Phase> {
        let history = self.history()?;
        // Without a single phase nothing was done yet.
        Ok(history.last().map_or(Phase::Preparing, |(phase, _)| *phase))
    }

    /// When a phase was entered for the last time.
    pub fn time_of(&self, wanted: Phase) -> Outcome<Option<i64>> {
        let history = self.history()?;
        let found = history.iter().rev().find(|(phase, _)| *phase == wanted);
        Ok(found.map(|(_, time)| *time))
    }

    /// Writes a phase over room that was reserved for it, and waits until it is
    /// on the disk.
    pub fn enter(&self, phase: Phase) -> Outcome<()> {
        let path = self.directory.join(JOURNAL);
        let slot = self.history()?.len() * SLOT;
        let entry = format!("{} {}", phase.word(), now());
        let line = format!("{entry:<width$}\n", width = SLOT - 1);
        let file = at(&path, OpenOptions::new().write(true).open(&path))?;
        let offset = u64::try_from(slot).unwrap_or(u64::MAX);
        at(&path, file.write_all_at(line.as_bytes(), offset))?;
        at(&path, file.sync_all())
    }

    pub fn remove(&self) -> Outcome<()> {
        at(&self.directory, fs::remove_dir_all(&self.directory))
    }
}

fn entries(directory: &Path) -> Outcome<Vec<PathBuf>> {
    match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        listing => at(directory, listing)?
            .map(|entry| at(directory, entry).map(|entry| entry.path()))
            .collect(),
    }
}

fn make_directory(path: &Path) -> Outcome<()> {
    at(
        path,
        DirBuilder::new().recursive(true).mode(0o700).create(path),
    )
}

fn open_lock(path: &Path) -> Outcome<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false).mode(0o600);
    at(path, options.open(path))
}

/// Replaces a file in one step, readable by the owner only.
pub fn write(path: &Path, content: &[u8]) -> Outcome<()> {
    let temporary = path.with_extension("new");
    let write = || -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        let mut file = options.open(&temporary)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        match path.parent() {
            Some(parent) => File::open(parent)?.sync_all(),
            None => Ok(()),
        }
    };
    at(path, write())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    /// A record with a volume, a folder and a single file.
    pub fn record() -> Record {
        let copy = |place: Place, index: usize, kind: Kind, destination: &str| Copy {
            place,
            volume: format!("volumeback-shop-1-{index}"),
            kind,
            bytes: 10,
            spots: vec![Spot {
                service: "web".into(),
                number: "1".into(),
                destination: destination.into(),
            }],
            digest: None,
        };
        Record {
            id: "20260102-030405".into(),
            app: "shop".into(),
            reason: Reason::Update,
            taken: 0,
            helper: "debian".into(),
            compose: Compose {
                project: "shop".into(),
                directory: "/srv/shop".into(),
                files: vec!["/srv/shop/compose.yaml".into()],
                env_files: Vec::new(),
            },
            overrides: false,
            was: Vec::new(),
            copies: vec![
                copy(Place::Volume("shop_data".into()), 0, Kind::Folder, "/data"),
                copy(Place::Path("/srv/shop/up".into()), 1, Kind::Folder, "/up"),
                copy(Place::Path("/srv/shop/conf".into()), 2, Kind::File, "/conf"),
                copy(Place::Volume("0a1b".into()), 3, Kind::Folder, "/hidden"),
            ],
            is_data_only: false,
            skipped: Vec::new(),
        }
    }

    fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::TempDir::new().unwrap();
        let root = directory.path().join("volumeback/docker");
        (directory, Store { root })
    }

    #[test]
    fn any_run_can_read_how_far_another_one_came() {
        let (_directory, store) = store();
        let model = Model(json!({"services": {}}));
        let point = store.create(record(), &model).unwrap();
        point.enter(Phase::Copying).unwrap();
        point.enter(Phase::Copied).unwrap();
        let found = store.points("shop").unwrap().pop().unwrap();
        assert_eq!(found.phase().unwrap(), Phase::Copied);
        assert!(found.time_of(Phase::Copying).unwrap().is_some());
        assert_eq!(found.time_of(Phase::Updated).unwrap(), None);
        assert_eq!(found.model().unwrap(), model);
        assert_eq!(found.record.copies, record().copies);
        assert_eq!(store.apps().unwrap(), ["shop"]);
        found.remove().unwrap();
        assert!(store.points("shop").unwrap().is_empty());
    }

    #[test]
    fn a_torn_entry_does_not_hide_the_one_before_it() {
        let (_directory, store) = store();
        let point = store.create(record(), &Model(json!({}))).unwrap();
        let journal = point.directory.join(JOURNAL);
        let mut bytes = fs::read(&journal).unwrap();
        bytes[SLOT..SLOT + 6].copy_from_slice(b"copyin");
        fs::write(&journal, &bytes).unwrap();
        assert_eq!(point.phase().unwrap(), Phase::Preparing);
        point.enter(Phase::Copying).unwrap();
        assert_eq!(point.phase().unwrap(), Phase::Copying);
        assert_eq!(
            fs::read(&journal).unwrap().len(),
            SLOT * SLOTS,
            "no new room is needed"
        );
    }

    #[test]
    fn the_journal_goes_on_past_its_reserved_room() {
        let (_directory, store) = store();
        let point = store.create(record(), &Model(json!({}))).unwrap();
        for _ in 0..SLOTS + 5 {
            point.enter(Phase::Restoring).unwrap();
        }
        point.enter(Phase::Returned).unwrap();
        assert_eq!(point.phase().unwrap(), Phase::Returned);
        assert_eq!(point.history().unwrap().len(), SLOTS + 7);
    }

    #[test]
    fn a_directory_without_a_record_is_no_moment() {
        let (_directory, store) = store();
        fs::create_dir_all(store.root.join("shop/20260101-000000")).unwrap();
        assert!(store.points("shop").unwrap().is_empty());
        fs::write(store.root.join("shop/20260101-000000").join(RECORD), "{").unwrap();
        assert!(matches!(store.points("shop"), Err(Problem::State { .. })));
    }

    #[test]
    fn only_the_owner_can_read_what_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let (_directory, store) = store();
        let point = store.create(record(), &Model(json!({}))).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&point.directory), 0o700);
        assert_eq!(mode(&point.model_path()), 0o600);
    }

    #[test]
    fn every_phase_reads_back() {
        for phase in [
            Phase::Started,
            Phase::Kept,
            Phase::Halfway,
            Phase::Abandoned,
            Phase::Restored,
        ] {
            assert_eq!(Phase::read(phase.word()), Some(phase));
        }
        assert!(Phase::Restored.is_open() && !Phase::Returned.is_open());
    }
}
