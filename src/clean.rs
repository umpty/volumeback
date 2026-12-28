//! Removes copies that are no longer needed.

use crate::change::{Session, versions};
use crate::problem::{Outcome, Problem, refused};
use crate::state::{Phase, Point, Reason};
use crate::talk::Talk;
use crate::text::{moment, size};

#[derive(Debug, Clone, Copy)]
pub struct Request {
    /// Also the copy that `back` would use.
    pub removes_newest: bool,
    pub is_sure: bool,
    pub is_dry: bool,
}

pub fn run(session: &Session, request: Request) -> Outcome<()> {
    let docker = session.docker;
    let _lock = session.store.lock(docker, &session.app)?;
    let points = session.store.points(&session.app)?;
    let mut closed = Vec::new();
    for point in points {
        let phase = point.phase()?;
        if phase.is_open() {
            return Err(refused!(
                "a run on {} was interrupted, and it needs its copies. volumeback back {} finishes it",
                session.app,
                session.app
            ));
        }
        closed.push((point, phase));
    }
    let newest = closed
        .iter()
        .rposition(|(_, phase)| *phase == Phase::Updated);
    let is_needed = |index: usize| {
        Some(index) == newest
            || closed.get(index).is_some_and(|(point, phase)| {
                point.record.reason == Reason::Back && *phase == Phase::Kept
            })
    };
    let is_wanted = |index: usize| request.removes_newest || !is_needed(index);
    let chosen: Vec<_> = closed
        .iter()
        .enumerate()
        .filter(|(index, _)| is_wanted(*index))
        .map(|(_, (point, _))| point)
        .collect();
    let said = |line: &str| {
        Talk::result(line).map_err(|source| Problem::State {
            path: "stdout".into(),
            source,
        })
    };
    if chosen.is_empty() {
        let kept = if (0..closed.len()).any(is_needed) {
            " but those that going back and coming here again need. --all removes them too"
        } else {
            ""
        };
        return said(&format!("There are no copies of {}{kept}.", session.app));
    }
    let bytes: u64 = chosen.iter().map(|point| bytes_of(point)).sum();
    if request.is_dry || !request.is_sure {
        for point in &chosen {
            said(&format!("would remove {}", name_of(point)))?;
        }
        if request.is_dry {
            return Ok(());
        }
        let all = if request.removes_newest { " --all" } else { "" };
        return Err(refused!(
            "nothing was removed yet. There is no way back to these afterwards. If that is right: volumeback clean {}{all} --yes",
            session.app
        ));
    }
    for point in &chosen {
        session.forget(point)?;
        said(&format!("removed {}", name_of(point)))?;
    }
    said(&format!("{} freed", size(bytes)))
}

fn bytes_of(point: &Point) -> u64 {
    point.record.copies.iter().map(|copy| copy.bytes).sum()
}

fn name_of(point: &Point) -> String {
    format!(
        "{}, {} of {}, {}",
        point.record.id,
        versions(point),
        moment(point.record.taken),
        size(bytes_of(point))
    )
}
