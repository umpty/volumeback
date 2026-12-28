//! Waits until an application runs, and says why when it does not.

use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

use crate::app::{App, Container};
use crate::docker::Docker;
use crate::problem::Outcome;
use crate::text::duration;

const POLL: Duration = Duration::from_millis(500);
const DEFAULT_WAIT: Duration = Duration::from_secs(120);
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_RETRIES: u32 = 3;

/// What has to be seen before a version counts as running.
#[derive(Debug, Clone)]
pub struct Patience {
    /// How long to wait. By default two minutes, or as long as the slowest
    /// health check needs.
    pub limit: Option<Duration>,
    /// How long a container without a health check has to stay up.
    pub settle: Duration,
    /// A command of the user that has to succeed.
    pub check: Option<String>,
}

impl Patience {
    /// The old version is known to work, so a short limit that was meant for
    /// the new one does not count, and neither does the check for it.
    #[must_use]
    pub fn of_old_version(&self) -> Self {
        Self {
            limit: self.limit.filter(|limit| *limit > DEFAULT_WAIT),
            settle: self.settle,
            check: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Everything runs. Names the services that have no health check.
    Good(Vec<String>),
    /// The reason.
    Bad(String),
    /// Everything runs, but not all is as it was.
    Changed(String),
}

impl Verdict {
    /// What somebody has to look at.
    pub fn trouble(self, app: &str) -> Option<String> {
        match self {
            Self::Good(_) => None,
            Self::Changed(reason) => Some(reason),
            Self::Bad(reason) => Some(format!(
                "{reason}. docker compose --project-name {app} ps --all and docker compose --project-name {app} logs show why"
            )),
        }
    }
}

/// A service to wait for.
#[derive(Debug, Clone)]
pub struct Expected {
    pub service: String,
    /// It was unhealthy before, so running is enough.
    pub is_lenient: bool,
    /// It did its work and ended before, or is new, so it may end again.
    pub may_end: bool,
}

pub fn wait(
    docker: &Docker,
    name: &str,
    expected: &[Expected],
    patience: &Patience,
) -> Outcome<Verdict> {
    let started = Instant::now();
    let mut steady: BTreeMap<String, (String, Instant)> = BTreeMap::new();
    loop {
        let app = App::read(docker, name)?;
        let limit = patience
            .limit
            .unwrap_or_else(|| natural_limit(&app.containers));
        let mut waiting = None;
        let mut unchecked = Vec::new();
        for one in expected {
            let mut found = app
                .containers
                .iter()
                .filter(|container| container.service() == one.service)
                .peekable();
            if found.peek().is_none() {
                waiting = Some(format!("{} has no container", one.service));
            }
            for container in found {
                let since = steady_since(&mut steady, container);
                match look(container, one, since.elapsed() >= patience.settle) {
                    Look::Good => {}
                    Look::Unchecked => unchecked.push(one.service.clone()),
                    Look::Waiting(reason) => waiting = Some(reason),
                    Look::Bad(reason) => return Ok(Verdict::Bad(reason)),
                }
            }
        }
        if waiting.is_none()
            && let Some(check) = &patience.check
        {
            let left = limit
                .saturating_sub(started.elapsed())
                .max(Duration::from_secs(1));
            let passes = match docker.within(left, || docker.shell(check)) {
                Err(crate::problem::Problem::Late(_)) => false,
                outcome => outcome?,
            };
            if !passes {
                waiting = Some("the command of --check did not succeed".to_owned());
            }
        }
        let Some(reason) = waiting else {
            unchecked.dedup();
            return Ok(Verdict::Good(unchecked));
        };
        if started.elapsed() >= limit {
            return Ok(Verdict::Bad(format!("{reason} after {}", duration(limit))));
        }
        docker.signals.check()?;
        thread::sleep(POLL);
    }
}

/// Since when a container runs without a restart, on our own clock.
fn steady_since(
    steady: &mut BTreeMap<String, (String, Instant)>,
    container: &Container,
) -> Instant {
    let start = &container.state.started_at;
    let entry = steady
        .entry(container.id.clone())
        .or_insert_with(|| (start.clone(), Instant::now()));
    if entry.0 != *start {
        *entry = (start.clone(), Instant::now());
    }
    entry.1
}

#[derive(Debug, PartialEq, Eq)]
enum Look {
    Good,
    Unchecked,
    Waiting(String),
    Bad(String),
}

fn look(container: &Container, expected: &Expected, is_steady: bool) -> Look {
    let name = container.short_name();
    let code = container.state.exit_code;
    match container.state.status.as_str() {
        "running" => {}
        "exited" if container.is_done() && expected.may_end => return Look::Good,
        "exited" | "dead"
            if matches!(
                container.host_config.restart_policy.name.as_str(),
                "" | "no"
            ) =>
        {
            return Look::Bad(format!("{name} ended with exit code {code}"));
        }
        "exited" | "dead" | "restarting" => {
            return Look::Waiting(format!("{name} keeps ending, last with exit code {code}"));
        }
        other => return Look::Waiting(format!("{name} is {other}")),
    }
    if container.has_health_check() && !expected.is_lenient {
        return match container.health() {
            Some("healthy") => Look::Good,
            Some("unhealthy") => Look::Waiting(format!("{name} is unhealthy")),
            _ => Look::Waiting(format!("{name} is not healthy yet")),
        };
    }
    if is_steady {
        Look::Unchecked
    } else {
        Look::Waiting(format!("{name} does not stay up"))
    }
}

/// The longest time that a health check may take to reach its answer.
fn natural_limit(containers: &[Container]) -> Duration {
    let needed = containers
        .iter()
        .filter(|container| container.has_health_check())
        .filter_map(|container| {
            let check = container.config.healthcheck.as_ref()?;
            let or_default = |nanoseconds| match nanoseconds {
                0 => DEFAULT_INTERVAL,
                set => Duration::from_nanos(set),
            };
            let retries = u32::try_from(check.retries)
                .ok()
                .filter(|retries| *retries > 0);
            let round = or_default(check.interval).saturating_add(or_default(check.timeout));
            let rounds = round.saturating_mul(retries.unwrap_or(DEFAULT_RETRIES));
            Some(Duration::from_nanos(check.start_period).saturating_add(rounds))
        });
    needed.max().unwrap_or_default().max(DEFAULT_WAIT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn container(status: &str, code: i64, health: Option<&str>, restart: &str) -> Container {
        let check = health.map(|_| json!({"Test": ["CMD", "true"], "StartPeriod": 600_000_000_000_u64, "Interval": 1_000_000_000}));
        serde_json::from_value(json!({
            "Id": "1", "Name": "/shop-web-1", "Image": "sha256:1",
            "State": {"Status": status, "ExitCode": code, "Health": health.map(|h| json!({"Status": h}))},
            "Config": {"Healthcheck": check},
            "HostConfig": {"RestartPolicy": {"Name": restart}}
        }))
        .unwrap()
    }

    #[test]
    fn judges_a_container() {
        let see = |status, code, health, restart: &str, steady| {
            let expected = Expected {
                service: "web".into(),
                is_lenient: false,
                may_end: restart.is_empty(),
            };
            look(&container(status, code, health, restart), &expected, steady)
        };
        assert_eq!(see("running", 0, Some("healthy"), "no", false), Look::Good);
        assert_eq!(see("running", 0, None, "no", true), Look::Unchecked);
        assert!(matches!(
            see("running", 0, None, "no", false),
            Look::Waiting(_)
        ));
        assert!(matches!(
            see("running", 0, Some("unhealthy"), "no", true),
            Look::Waiting(_)
        ));
        assert!(matches!(
            see("running", 0, Some("starting"), "no", true),
            Look::Waiting(_)
        ));
        assert_eq!(see("exited", 0, None, "", true), Look::Good);
        assert!(matches!(see("exited", 0, None, "no", true), Look::Bad(_)));
        assert!(matches!(
            see("exited", 0, None, "always", true),
            Look::Waiting(_)
        ));
        assert!(matches!(see("exited", 1, None, "no", true), Look::Bad(_)));
        assert!(matches!(
            see("restarting", 1, None, "always", true),
            Look::Waiting(_)
        ));
        assert!(matches!(
            see("created", 0, None, "no", true),
            Look::Waiting(_)
        ));
        let was_unhealthy = container("running", 0, Some("unhealthy"), "no");
        let lenient = Expected {
            service: "web".into(),
            is_lenient: true,
            may_end: false,
        };
        assert_eq!(look(&was_unhealthy, &lenient, true), Look::Unchecked);
    }

    #[test]
    fn a_short_limit_is_not_for_the_old_version() {
        let of = |seconds| {
            let patience = Patience {
                limit: Some(Duration::from_secs(seconds)),
                settle: Duration::from_secs(1),
                check: Some("true".into()),
            };
            patience.of_old_version()
        };
        assert_eq!(of(5).limit, None);
        assert_eq!(of(900).limit, Some(Duration::from_mins(15)));
        assert_eq!(of(5).check, None);
    }

    #[test]
    fn waits_as_long_as_the_slowest_health_check() {
        assert_eq!(natural_limit(&[]), DEFAULT_WAIT);
        let slow = container("running", 0, Some("starting"), "no");
        assert_eq!(natural_limit(&[slow]), Duration::from_secs(600 + 3 * 31));
    }
}
