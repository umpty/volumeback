//! Reads, copies and restores volumes and folders from a container of our own.
//!
//! Volumes live on the machine of Docker and belong to root there, so only a
//! container reaches them. It has no network, and sees its source read-only.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::app::{Image, Place};
use crate::docker::Docker;
use crate::problem::{Outcome, Problem, refused};

/// Debian 13, by digest: the copy is compared with the output of its `tar`.
const IMAGE: &str =
    "debian@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979";
const OTHER_IMAGE: &str = "VOLUMEBACK_IMAGE";

pub const LABEL_APP: &str = "volumeback.app";
pub const LABEL_POINT: &str = "volumeback.point";

const START: &str = r#"set -euo pipefail
export LC_ALL=C
digest() {
  tar --create --file=- --directory="$1" --sort=name --format=posix \
    --pax-option="exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime${LESS:-}" \
    --numeric-owner --acls --xattrs --xattrs-include='*' --xattrs-exclude=security.selinux \
    --one-file-system -- "$2" | sha256sum | cut -d' ' -f1
}
copy() {
  if [ "$1" = . ]; then cp -a --reflink=auto --one-file-system /from/. /to/
  else cp -a --reflink=auto "/from/$1" "/to/$1"; fi
  sync -f /to
}
"#;

const MEASURE: &str = r#"
for path in "$@"; do
  if [ -f "$path" ]; then kind=file
  elif [ -d "$path" ]; then kind=folder
  else echo "other 0 0 1 0"; continue; fi
  bytes=$({ du --summarize --one-file-system --block-size=1 -- "$path" || true; } 2> /dev/null | cut -f1)
  inodes=$({ du --summarize --one-file-system --inodes -- "$path" || true; } 2> /dev/null | cut -f1)
  systems=$({ find "$path" -xdev -printf '%D\n' || true; } 2> /dev/null | sort -u | wc -l)
  room=$(df --block-size=1 --output=avail -- "$path" | tail -n 1)
  echo "$kind ${bytes:-0} ${inodes:-0} $systems $room"
done
df --block-size=1 --output=avail,iavail,itotal /room | tail -n 1
"#;

const COPY: &str = r#"
[ -z "$(ls -A /to)" ] || { echo "the volume for the copy is not empty" >&2; exit 1; }
copy "$1"
"#;

const COPY_AND_COMPARE: &str = r#"
[ -z "$(ls -A /to)" ] || { echo "the volume for the copy is not empty" >&2; exit 1; }
copy "$1"
digest /from "$1" > /tmp/from & reading=$!
digest /to "$1" > /tmp/to
wait "$reading"
cat /tmp/from /tmp/to
"#;

const RESERVE: &str = r#"
fallocate --length "$1" /to/room 2> /dev/null || head --bytes "$1" /dev/zero > /to/room
sync -f /to
"#;

const DIGEST: &str = r#"
digest /from "$1"
"#;

const RESTORE: &str = r#"
[ "$1" != . ] || find /to -xdev -mindepth 1 -delete
copy "$1"
digest /to "$1"
"#;

const COMPARE_ROUGHLY: &str = r#"
LESS=,delete=mtime
digest /from "$1"
digest /to "$1"
"#;

/// What was found at a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Folder,
    File,
    /// A socket or a device, which holds no data.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub kind: Kind,
    pub bytes: u64,
    pub inodes: u64,
    /// Another file system is mounted inside, which a copy would leave out.
    pub is_split: bool,
    /// What is free in the file system it is on.
    pub room: u64,
}

/// What is free where Docker keeps its volumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    pub bytes: u64,
    /// Nothing when the file system does not count them.
    pub inodes: Option<u64>,
}

/// The container that does the work.
#[derive(Debug, Clone)]
pub struct Helper<'a> {
    docker: &'a Docker<'a>,
    image: String,
    app: String,
    point: String,
}

impl<'a> Helper<'a> {
    /// Makes sure the image is there. `image` is that of an earlier run.
    pub fn prepare(
        docker: &'a Docker<'a>,
        app: &str,
        point: &str,
        image: Option<&str>,
    ) -> Outcome<Self> {
        let chosen = std::env::var(OTHER_IMAGE)
            .ok()
            .filter(|name| !name.is_empty());
        let image = image.map(str::to_owned).or(chosen);
        let image = image.unwrap_or_else(|| IMAGE.to_owned());
        if Image::find(docker, &image)?.is_none() {
            docker
                .talk
                .step(&format!("fetching {image}, which copies the volumes"));
            docker.run(&["pull", "--quiet", &image])?;
        }
        Ok(Self {
            docker,
            image,
            app: app.to_owned(),
            point: point.to_owned(),
        })
    }

    pub fn image(&self) -> &str {
        &self.image
    }

    fn name(&self) -> String {
        format!("volumeback-{}-{}", self.app, self.point)
    }

    /// Removes a container that a killed run left at work.
    pub fn stop(&self) -> Outcome<()> {
        remove_container(self.docker, &self.name())
    }

    fn run(&self, mounts: &[String], script: &str, arguments: &[&str]) -> Outcome<String> {
        let name = self.name();
        let (app, point) = (
            format!("{LABEL_APP}={}", self.app),
            format!("{LABEL_POINT}={}", self.point),
        );
        let mut command = vec!["run", "--rm", "--pull", "never", "--name", &name];
        command.extend(["--label", &app, "--label", &point, "--network", "none"]);
        command.extend(["--user", "0:0", "--security-opt", "label=disable"]);
        command.extend(["--pids-limit", "100"]);
        for mount in mounts {
            command.extend(["--mount", mount]);
        }
        let script = format!("{START}{script}");
        command.extend([
            "--entrypoint",
            "bash",
            &self.image,
            "-c",
            &script,
            "volumeback",
        ]);
        command.extend(arguments);
        let outcome = self.docker.run(&command);
        if matches!(outcome, Err(Problem::Signal(_) | Problem::Late(_))) {
            // Ending the command does not end the container.
            let answer = self.docker.ask(&["rm", "--force", &name]);
            drop(answer);
        }
        outcome
    }

    /// The size of every place, and the room for copies of them.
    pub fn measure(&self, places: &[&Place]) -> Outcome<(Vec<Size>, Room)> {
        let mut mounts = vec!["type=volume,target=/room".to_owned()];
        let targets: Vec<_> = (0..places.len())
            .map(|index| format!("/place/{index}"))
            .collect();
        for (place, target) in places.iter().zip(&targets) {
            mounts.push(mount(place, target, true));
        }
        let targets: Vec<_> = targets.iter().map(String::as_str).collect();
        let output = self.run(&mounts, MEASURE, &targets)?;
        read_measure(&output, places.len())
            .ok_or_else(|| refused!("the size of the volumes cannot be read: {}", output.trim()))
    }

    /// Copies a place into a fresh volume, without looking at the result.
    pub fn copy(&self, place: &Place, item: &str, volume: &str) -> Outcome<()> {
        self.run(&Self::pair(place, item, volume), COPY, &[item])?;
        Ok(())
    }

    /// Copies a place into a fresh volume, reads both back and returns the
    /// digest they share.
    pub fn copy_and_compare(&self, place: &Place, item: &str, volume: &str) -> Outcome<String> {
        let output = self.run(&Self::pair(place, item, volume), COPY_AND_COMPARE, &[item])?;
        let digests: Vec<_> = output.split_whitespace().collect();
        match digests[..] {
            [from, to] if from == to && is_digest(from) => Ok(from.to_owned()),
            [from, to] if is_digest(from) && is_digest(to) => Err(refused!(
                "the copy of {} is not equal to it, so something still writes to it or the disk is not to be trusted",
                place.name()
            )),
            _ => Err(refused!(
                "the copy of {} could not be compared",
                place.name()
            )),
        }
    }

    /// Fills a volume with room that can be given back when the disk is full.
    pub fn reserve(&self, volume: &str, bytes: u64) -> Outcome<()> {
        let to = mount(&Place::Volume(volume.to_owned()), "/to", false);
        self.run(&[to], RESERVE, &[&bytes.to_string()])?;
        Ok(())
    }

    /// The digest of a copy as it is now.
    pub fn digest(&self, volume: &str, item: &str) -> Outcome<String> {
        let from = mount(&Place::Volume(volume.to_owned()), "/from", true);
        let output = self.run(&[from], DIGEST, &[item])?;
        Ok(output.trim().to_owned())
    }

    /// Replaces what is at a place by a copy, and returns the digest of what is
    /// there afterwards.
    pub fn restore(&self, volume: &str, item: &str, place: &Place) -> Outcome<String> {
        let from = mount(&Place::Volume(volume.to_owned()), "/from", true);
        let target = if item == WHOLE {
            "/to".to_owned()
        } else {
            format!("/to/{item}")
        };
        let output = self.run(&[from, mount(place, &target, false)], RESTORE, &[item])?;
        Ok(output.trim().to_owned())
    }

    /// Whether a place is equal to a copy in everything but the parts of a
    /// second in its times, which some file systems do not keep.
    pub fn is_roughly_equal(&self, volume: &str, item: &str, place: &Place) -> Outcome<bool> {
        let from = mount(&Place::Volume(volume.to_owned()), "/from", true);
        let target = if item == WHOLE {
            "/to".to_owned()
        } else {
            format!("/to/{item}")
        };
        let to = mount(place, &target, true);
        let output = self.run(&[from, to], COMPARE_ROUGHLY, &[item])?;
        let digests: Vec<_> = output.split_whitespace().collect();
        Ok(matches!(digests[..], [from, to] if from == to && is_digest(from)))
    }

    fn pair(place: &Place, item: &str, volume: &str) -> [String; 2] {
        let source = if item == WHOLE {
            "/from".to_owned()
        } else {
            format!("/from/{item}")
        };
        let to = Place::Volume(volume.to_owned());
        [mount(place, &source, true), mount(&to, "/to", false)]
    }
}

/// The item that stands for a whole folder.
pub const WHOLE: &str = ".";
/// The name of a single file inside its copy.
pub const FILE: &str = "file";

pub fn item(kind: Kind) -> &'static str {
    if kind == Kind::File { FILE } else { WHOLE }
}

/// Removes a container if it is there.
pub fn remove_container(docker: &Docker, name: &str) -> Outcome<()> {
    let filter = format!("name=^/{name}$");
    let found = docker.run(&["ps", "--all", "--quiet", "--filter", &filter])?;
    if !found.trim().is_empty() {
        docker.run(&["rm", "--force", name])?;
    }
    Ok(())
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn read_measure(output: &str, places: usize) -> Option<(Vec<Size>, Room)> {
    let mut lines = output.lines();
    let mut sizes = Vec::with_capacity(places);
    for line in lines.by_ref().take(places) {
        let words: Vec<_> = line.split_whitespace().collect();
        let [kind, bytes, inodes, systems, room] = words[..] else {
            return None;
        };
        let kind = match kind {
            "folder" => Kind::Folder,
            "file" => Kind::File,
            _ => Kind::Other,
        };
        let (bytes, inodes) = (bytes.parse().ok()?, inodes.parse().ok()?);
        let is_split = systems.parse::<u64>().ok()? > 1;
        let room = room.parse().ok()?;
        sizes.push(Size {
            kind,
            bytes,
            inodes,
            is_split,
            room,
        });
    }
    let room: Vec<_> = lines.next()?.split_whitespace().collect();
    let [bytes, inodes, all_inodes] = room[..] else {
        return None;
    };
    let counts = all_inodes.parse::<u64>().is_ok_and(|all| all > 0);
    let inodes = if counts {
        Some(inodes.parse().ok()?)
    } else {
        None
    };
    let room = Room {
        bytes: bytes.parse().ok()?,
        inodes,
    };
    (sizes.len() == places).then_some((sizes, room))
}

/// A value for `--mount`, which Docker reads as a line of CSV.
fn mount(place: &Place, target: &str, is_read_only: bool) -> String {
    let (kind, extra) = match place {
        Place::Volume(_) => ("volume", "volume-nocopy"),
        Place::Path(_) => ("bind", "bind-propagation=rprivate"),
    };
    let mut fields: BTreeSet<_> = [
        format!("type={kind}"),
        format!("source={}", place.name()),
        format!("target={target}"),
        extra.to_owned(),
    ]
    .into();
    if is_read_only {
        fields.insert("readonly".to_owned());
    }
    let fields: Vec<_> = fields.iter().map(|field| csv(field)).collect();
    fields.join(",")
}

fn csv(field: &str) -> String {
    if field.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_what_a_mount_would_split() {
        let place = Place::Path("/srv/a,b \"c\"".to_owned());
        assert_eq!(
            mount(&place, "/from", true),
            "bind-propagation=rprivate,readonly,\"source=/srv/a,b \"\"c\"\"\",target=/from,type=bind"
        );
    }

    #[test]
    fn reads_sizes() {
        let text =
            "folder 4096 1 1 9\nfile 10 1 1 9\nother 0 0 1 0\nfolder 1 1 2 9\n  1000 50 100\n";
        let (sizes, room) = read_measure(text, 4).unwrap();
        assert_eq!(sizes[1].kind, Kind::File);
        assert!(sizes[3].is_split && !sizes[0].is_split);
        assert_eq!(
            room,
            Room {
                bytes: 1000,
                inodes: Some(50)
            }
        );
        let (_, room) = read_measure("1000 0 0\n", 0).unwrap();
        assert_eq!(room.inodes, None);
        assert!(read_measure("folder 1 1 1\n1 1 1\n", 1).is_none());
        assert!(read_measure("", 0).is_none());
    }
}
