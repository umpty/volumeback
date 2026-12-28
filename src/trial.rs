//! Tries a new version on a copy of the data, next to the running one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::app::{self, App, Container, PROJECT, Place};
use crate::back::{finish_open, save_logs};
use crate::change::{Moment, Session};
use crate::choice::{check_owners, select};
use crate::compose::{Compose, Model};
use crate::health::{self, Expected, Verdict};
use crate::helper::{Helper, Kind, LABEL_APP, LABEL_POINT, item};
use crate::problem::{Outcome, Problem, refused};
use crate::state::{Copy, Phase, Point, Reason};
use crate::talk::Talk;
use crate::text::{count, duration, list, quote, size};
use crate::update::{
    Request, abandon, check_databases, fetch, new_images, plan, say_skipped, wanted_services,
    writes_of,
};

const FILE: &str = "trial.json";

/// How the names of the images of a trial begin. Two applications can be tried
/// in the same second.
fn image_prefix(point: &Point) -> String {
    let app = crate::change::shorten(&point.record.app);
    format!("volumeback/trial:{app}-{}-", point.record.id)
}

/// The project that a trial runs as.
fn name_of(app: &str) -> String {
    format!("volumeback-try-{app}")
}

pub fn run(session: &Session, request: &Request) -> Outcome<()> {
    let docker = session.docker;
    let _lock = session.store.lock(docker, &session.app)?;
    if finish_open(session, &request.patience)? {
        return Ok(());
    }
    let plan = plan(session, &request.files, request.previous.as_deref())?;
    let id = session.store.new_id(&session.app)?;
    let helper = Helper::prepare(docker, &session.app, &id, None)?;
    let command = format!("volumeback try {}", session.app);
    let more = writes_of(&plan.model, &wanted_services(&plan.app, &plan.model))?;
    let selection = select(docker, &helper, &plan.app, &more, &request.wishes, &command)?;
    selection.check_room()?;
    session.claim(&helper)?;
    let moment = Moment {
        reason: Reason::Trial,
        id,
        app: &plan.app,
        previous: Some(&plan.previous),
        selection: &selection,
    };
    let outcome = session.remember(&moment, &helper).and_then(|mut point| {
        let outcome = work(session, request, &plan, &helper, &mut point);
        docker.signals.be_firm();
        let log = match &outcome {
            Ok(Verdict::Bad(_)) => save_trial_logs(session, &point),
            _ => None,
        };
        let cleaned = clean(session, &point).and_then(|()| abandon(session, &point));
        if let Err(problem) = cleaned {
            return Err(Problem::Attention(format!(
                "the trial could not be cleaned up: {problem}. {} itself was not changed. Finish it with: volumeback back {}",
                session.app, session.app
            )));
        }
        outcome.map(|verdict| (verdict, log))
    });
    if !matches!(outcome, Err(Problem::Attention(_))) {
        session.release();
    }
    let (verdict, log) = outcome?;
    say_skipped(&selection.skipped);
    match verdict {
        Verdict::Good(unchecked) => {
            let line = if unchecked.is_empty() {
                format!(
                    "The new version of {} runs on a copy of the data, and is healthy.",
                    session.app
                )
            } else {
                format!(
                    "The new version of {} runs on a copy of the data. Started, not checked, because there is no health check: {}.",
                    session.app,
                    list(&unchecked)
                )
            };
            Talk::done(&line);
            Ok(())
        }
        Verdict::Bad(reason) | Verdict::Changed(reason) => {
            if let Some(line) = log {
                Talk::done(&line);
            }
            Err(refused!(
                "the new version does not run on a copy of the data: {reason}. {} was not changed",
                session.app
            ))
        }
    }
}

fn work(
    session: &Session,
    request: &Request,
    plan: &crate::update::Plan,
    helper: &Helper,
    point: &mut Point,
) -> Outcome<Verdict> {
    let docker = session.docker;
    session.keep_images(point)?;
    let services = wanted_services(&plan.app, &plan.model);
    fetch(session, plan, &services, request)?;
    if services.is_empty() {
        return Err(refused!("{} has no service that runs", session.app));
    }
    let images = new_images(session, plan, &services)?;
    if !request.allows_major {
        check_databases(session, &plan.app, &images)?;
    }
    let mut named = BTreeMap::new();
    for (index, (service, image)) in images.iter().enumerate() {
        named.insert(
            service.clone(),
            (image.id.clone(), format!("{}{index}", image_prefix(point))),
        );
    }
    let images_by_service: BTreeMap<_, _> = named
        .iter()
        .map(|(service, (_, name))| (service.clone(), name.clone()))
        .collect();
    let project = name_of(&session.app);
    let closed = Closed::of(docker)?;
    let Isolated {
        model,
        dropped,
        given,
    } = isolate(
        &plan.model,
        &project,
        point,
        &images_by_service,
        &services,
        closed,
    )?;
    check_doors(helper, &given)?;
    say_dropped(&dropped);
    for (image, name) in named.values() {
        docker.run(&["image", "tag", image, name])?;
    }
    copy_live(session, plan, helper, point)?;

    let path = point.directory.join(FILE);
    crate::state::write(&path, model.0.to_string().as_bytes())?;
    let compose = Compose {
        project: project.clone(),
        directory: plan.target.directory.clone(),
        files: vec![path.display().to_string()],
        env_files: Vec::new(),
    };
    docker
        .talk
        .step("starting the new version on the copy, without a network to the outside");
    let mut create = vec!["up", "--no-start", "--no-build", "--pull", "never"];
    create.extend(services.iter().map(String::as_str));
    compose.run(docker, &create)?;
    let trial = App::read(docker, &project)?;
    check_isolation(session, &trial, point)?;
    check_doors(helper, &given)?;
    let started = Instant::now();
    let mut start = vec!["up", "--detach", "--no-build", "--pull", "never"];
    start.extend(services.iter().map(String::as_str));
    let limit = request
        .patience
        .limit
        .unwrap_or(crate::change::LONGEST_START);
    match docker.within(limit, || compose.run(docker, &start)) {
        Err(Problem::Docker { detail, .. }) => return Ok(Verdict::Bad(explain(&detail, &dropped))),
        Err(Problem::Late(_)) => {
            let late = format!("it did not start within {}", duration(limit));
            return Ok(Verdict::Bad(explain(&late, &dropped)));
        }
        outcome => outcome?,
    };
    let was_live = |service: &String| {
        plan.app
            .containers
            .iter()
            .any(|container| container.service() == service && container.is_live())
    };
    let expected: Vec<_> = services
        .iter()
        .map(|service| Expected {
            service: service.clone(),
            is_lenient: false,
            may_end: !was_live(service),
        })
        .collect();
    let verdict = match health::wait(docker, &project, &expected, &request.patience)? {
        Verdict::Bad(reason) => Verdict::Bad(explain(&reason, &dropped)),
        other => other,
    };
    // A program of somebody else may have opened one meanwhile.
    check_doors(helper, &given)?;
    if matches!(verdict, Verdict::Good(_)) {
        docker
            .talk
            .step(&format!("it runs after {}", duration(started.elapsed())));
    }
    Ok(verdict)
}

fn say_dropped(dropped: &[String]) {
    if !dropped.is_empty() {
        Talk::note(&format!("the copy runs without {}", list(dropped)));
    }
}

/// What else a failed trial may be due to: it was no copy of the whole world.
fn explain(reason: &str, dropped: &[String]) -> String {
    let without = if dropped.is_empty() {
        String::new()
    } else {
        format!(" and ran without {}", list(dropped))
    };
    format!(
        "{}. The trial had no network{without}",
        reason.trim_end_matches('.')
    )
}

/// Copies the data while the containers are frozen, so that all of it is of one
/// moment. A database starts from that as after a power failure.
fn copy_live(
    session: &Session,
    plan: &crate::update::Plan,
    helper: &Helper,
    point: &Point,
) -> Outcome<()> {
    let docker = session.docker;
    let wanted: Vec<_> = point
        .record
        .copies
        .iter()
        .map(crate::change::wanted)
        .collect();
    check_owners(docker, &plan.app, &wanted)?;
    for copy in &point.record.copies {
        session.create_volume(&copy.volume, &point.record.id)?;
    }
    let live: Vec<_> = plan
        .app
        .containers
        .iter()
        .chain(&plan.app.one_offs)
        .filter(|container| container.is_live())
        .map(|container| container.id.as_str())
        .collect();
    let total: u64 = point.record.copies.iter().map(|copy| copy.bytes).sum();
    if point.record.copies.is_empty() {
        return Ok(());
    }
    docker.talk.step(&format!(
        "freezing {} to copy {}, {}",
        session.app,
        count(point.record.copies.len(), "place"),
        size(total)
    ));
    let since = Instant::now();
    point.enter(Phase::Copying)?;
    let guard = Thaw::begin(&live)?;
    let copied = freeze(docker, &live).and_then(|()| {
        point
            .record
            .copies
            .iter()
            .try_for_each(|copy| helper.copy(&copy.place, item(copy.kind), &copy.volume))
    });
    if copied.is_err() {
        // Also when it failed because the user asked to stop.
        docker.signals.be_firm();
    }
    let thawed = thaw(docker, &live);
    if thawed.is_ok() {
        guard.end();
    }
    copied.and(thawed)?;
    point.enter(Phase::Preparing)?;
    docker.talk.step(&format!(
        "{} was frozen for {}",
        session.app,
        duration(since.elapsed())
    ));
    Ok(())
}

fn freeze(docker: &crate::docker::Docker, live: &[&str]) -> Outcome<()> {
    if live.is_empty() {
        return Ok(());
    }
    let mut arguments = vec!["pause"];
    arguments.extend(live);
    docker.run(&arguments)?;
    Ok(())
}

/// Lets containers go on, and checks that they do.
fn thaw(docker: &crate::docker::Docker, live: &[&str]) -> Outcome<()> {
    for id in live {
        let format = ["container", "inspect", "--format", "{{.State.Paused}}", id];
        if docker.ask(&format)?.output.trim() == "true" {
            docker.run(&["unpause", id])?;
        }
    }
    Ok(())
}

/// A process of its own that lets the containers go on when this one is killed.
struct Thaw(Option<Child>);

impl Thaw {
    fn begin(live: &[&str]) -> Outcome<Self> {
        const SCRIPT: &str = r#"read -r _ && exit 0
for turn in 1 2 3 4 5; do docker unpause "$@"; sleep 1; done"#;
        if live.is_empty() {
            return Ok(Self(None));
        }
        let child = Command::new("sh")
            .args(["-c", SCRIPT, "volumeback"])
            .args(live)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|error| {
                refused!("the guard that ends the freeze cannot be started: {error}")
            })?;
        Ok(Self(Some(child)))
    }

    fn end(mut self) {
        if let Some(child) = &mut self.0 {
            if let Some(mut stdin) = child.stdin.take() {
                // If it is gone already there is nothing left to end.
                let _ = stdin.write_all(b"\n");
            }
            let _ = child.wait();
        }
    }
}

/// Settings of a service that stay inside its container.
const KEPT: [&str; 42] = [
    "attach",
    "command",
    "configs",
    "cpu_count",
    "cpu_percent",
    "cpu_period",
    "cpu_quota",
    "cpu_rt_period",
    "cpu_rt_runtime",
    "cpu_shares",
    "cpus",
    "cpuset",
    "cap_drop",
    "depends_on",
    "domainname",
    "entrypoint",
    "environment",
    "group_add",
    "healthcheck",
    "hostname",
    "init",
    "mem_limit",
    "mem_reservation",
    "mem_swappiness",
    "memswap_limit",
    "oom_kill_disable",
    "oom_score_adj",
    "pids_limit",
    "platform",
    "read_only",
    "restart",
    "secrets",
    "shm_size",
    "stdin_open",
    "stop_grace_period",
    "stop_signal",
    "tmpfs",
    "tty",
    "ulimits",
    "user",
    "working_dir",
    "blkio_config",
];
/// Settings that a trial does without, or makes itself.
const LEFT_OUT: [&str; 22] = [
    "annotations",
    "build",
    "container_name",
    "deploy",
    "develop",
    "env_file",
    "expose",
    "extends",
    "image",
    "label_file",
    "labels",
    "logging",
    "mac_address",
    "name",
    "network_mode",
    "networks",
    "ports",
    "profiles",
    "pull_policy",
    "scale",
    "volumes",
    "cap_add",
];
/// The same, but the new version may miss them.
const MISSED: [&str; 8] = [
    "devices",
    "dns",
    "dns_opt",
    "dns_search",
    "external_links",
    "extra_hosts",
    "gpus",
    "storage_opt",
];
/// The rights that Docker gives by itself, and two that only reach the memory
/// and the priority of its own processes.
const HARMLESS_RIGHTS: [&str; 16] = [
    "AUDIT_WRITE",
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "MKNOD",
    "NET_BIND_SERVICE",
    "NET_RAW",
    "SETFCAP",
    "SETGID",
    "SETPCAP",
    "SETUID",
    "SYS_CHROOT",
    "IPC_LOCK",
    "SYS_NICE",
];

/// How a network is cut off. An internal one still reaches the machine through
/// the address of its bridge, and with it every port that is open there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Closed {
    has_isolated_mode: bool,
}

impl Closed {
    const FIRST_WITH_MODE: u32 = 28;

    fn of(docker: &crate::docker::Docker) -> Outcome<Self> {
        let version = docker.run(&["version", "--format", "{{.Server.Version}}"])?;
        let major = version
            .trim()
            .split('.')
            .next()
            .and_then(|major| major.parse::<u32>().ok());
        let Some(major) = major else {
            return Err(refused!(
                "the version of Docker cannot be read, so it is not known how to cut off a network"
            ));
        };
        Ok(Self {
            has_isolated_mode: major >= Self::FIRST_WITH_MODE,
        })
    }

    fn option(self) -> (&'static str, &'static str) {
        if self.has_isolated_mode {
            ("com.docker.network.bridge.gateway_mode_ipv4", "isolated")
        } else {
            ("com.docker.network.bridge.inhibit_ipv4", "true")
        }
    }

    fn network(self) -> Value {
        let (name, value) = self.option();
        json!({"driver": "bridge", "internal": true, "enable_ipv6": false, "driver_opts": {name: value}})
    }
}

/// The new version, cut off from everything outside.
#[derive(Debug)]
struct Isolated {
    model: Model,
    /// What it has to do without.
    dropped: Vec<String>,
    /// What it sees and that is not a copy.
    given: Vec<Place>,
}

struct Mounts<'m> {
    model: &'m Model,
    point: &'m Point,
    volumes: Map<String, Value>,
    dropped: Vec<String>,
    given: Vec<Place>,
}

/// Makes a model from nothing with only what is known to be closed.
fn isolate(
    model: &Model,
    project: &str,
    point: &Point,
    images: &BTreeMap<String, String>,
    wanted: &[String],
    closed: Closed,
) -> Outcome<Isolated> {
    let volumes = point.record.copies.iter().enumerate().map(|(index, copy)| {
        (
            format!("copy{index}"),
            json!({"external": true, "name": copy.volume}),
        )
    });
    let mut mounts = Mounts {
        model,
        point,
        volumes: volumes.collect(),
        dropped: Vec::new(),
        given: Vec::new(),
    };
    let mut services = Map::new();
    let mut networks = Map::new();
    let mut links = Vec::new();
    for name in wanted {
        let Some(asked) = model.service(name).and_then(Value::as_object) else {
            return Err(refused!("{name} is not in the Compose file"));
        };
        let mut service = Map::new();
        for (key, value) in asked {
            if key == "links" {
                links.extend(link_names(name, value));
            } else if key == "sysctls" {
                let (kept, went) = without_network_settings(value);
                if went {
                    mounts
                        .dropped
                        .push(format!("sysctls of the network of {name}"));
                }
                if !is_nothing(&kept) {
                    service.insert(key.clone(), kept);
                }
            } else if KEPT.contains(&key.as_str()) {
                service.insert(key.clone(), value.clone());
            } else if MISSED.contains(&key.as_str()) && !is_nothing(value) {
                mounts.dropped.push(format!("{key} of {name}"));
            } else if let Some(value) = checked(name, key, value, wanted)? {
                service.insert(key.clone(), value);
            }
        }
        if let Some(needed) = service.get_mut("depends_on").and_then(Value::as_object_mut) {
            needed.retain(|name, _| wanted.contains(name));
        }
        let image = images.get(name).cloned();
        let image = image.ok_or_else(|| refused!("there is no image for {name}"))?;
        service.insert("image".into(), Value::String(image));
        service.insert("logging".into(), json!({"driver": "json-file"}));
        let labels = json!({LABEL_APP: point.record.app, LABEL_POINT: point.record.id});
        service.insert("labels".into(), labels);
        if asked.get("network_mode").is_none_or(Value::is_null) {
            let own = networks_of(asked);
            for network in own.keys() {
                networks.insert(network.clone(), closed.network());
            }
            service.insert("networks".into(), Value::Object(own));
        }
        let own = mounts.of(name, asked)?;
        service.insert("volumes".into(), Value::Array(own));
        services.insert(name.clone(), Value::Object(service));
    }
    let Mounts {
        volumes,
        mut dropped,
        mut given,
        ..
    } = mounts;
    for (from, target, alias) in links {
        if !add_alias(&mut services, &target, &alias) {
            dropped.push(format!("links of {from}"));
        }
    }
    let mut whole =
        json!({"name": project, "services": services, "networks": networks, "volumes": volumes});
    for key in ["configs", "secrets"] {
        let found = model.0.get(key).and_then(Value::as_object);
        let mut found = found.cloned().unwrap_or_default();
        found.retain(|name, _| services_use(&whole, key, name));
        for item in found.values_mut().filter_map(Value::as_object_mut) {
            item.remove("name");
            if let Some(file) = item.get("file").and_then(Value::as_str) {
                given.push(Place::Path(file.to_owned()));
            }
        }
        whole[key] = Value::Object(found);
    }
    given.sort();
    given.dedup();
    Ok(Isolated {
        model: Model(whole),
        dropped,
        given,
    })
}

/// What a link of a service names: the service it reaches, and the name for it.
fn link_names(from: &str, value: &Value) -> Vec<(String, String, String)> {
    let all = value.as_array().into_iter().flatten();
    let names = all.filter_map(Value::as_str);
    names
        .map(|link| {
            let (target, alias) = link.split_once(':').unwrap_or((link, link));
            (from.to_owned(), target.to_owned(), alias.to_owned())
        })
        .collect()
}

/// Gives a service one more name on every network it is on.
fn add_alias(services: &mut Map<String, Value>, target: &str, alias: &str) -> bool {
    let networks = services
        .get_mut(target)
        .and_then(|service| service.get_mut("networks"))
        .and_then(Value::as_object_mut);
    let Some(networks) = networks.filter(|networks| !networks.is_empty()) else {
        return false;
    };
    for options in networks.values_mut() {
        if let Some(aliases) = options.get_mut("aliases").and_then(Value::as_array_mut)
            && !aliases.iter().any(|one| one == alias)
        {
            aliases.push(json!(alias));
        }
    }
    true
}

/// Settings of the network can open ways that the network itself keeps shut:
/// on Docker before 28 a trial that turns on IPv6 reaches the machine through
/// the address of its bridge.
fn without_network_settings(value: &Value) -> (Value, bool) {
    let is_network = |name: &str| name.trim().starts_with("net.");
    match value {
        Value::Object(all) => {
            let kept: Map<_, _> = all
                .iter()
                .filter(|(name, _)| !is_network(name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            let went = kept.len() != all.len();
            (Value::Object(kept), went)
        }
        Value::Array(all) => {
            let kept: Vec<_> = all
                .iter()
                .filter(|one| !one.as_str().is_some_and(is_network))
                .cloned()
                .collect();
            let went = kept.len() != all.len();
            (Value::Array(kept), went)
        }
        other => (other.clone(), false),
    }
}

fn services_use(model: &Value, key: &str, name: &str) -> bool {
    let services = model["services"]
        .as_object()
        .into_iter()
        .flat_map(Map::values);
    let mut used = services
        .filter_map(|service| service.get(key)?.as_array())
        .flatten();
    used.any(|item| item.get("source").and_then(Value::as_str) == Some(name))
}

fn is_nothing(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(text) => text.is_empty(),
        Value::Array(all) => all.is_empty(),
        Value::Object(all) => all.is_empty(),
        _ => false,
    }
}

/// Lets through what is closed, leaves out what a trial makes itself, and
/// refuses the rest.
fn checked(name: &str, key: &str, value: &Value, wanted: &[String]) -> Outcome<Option<Value>> {
    if is_nothing(value) || key.starts_with("x-") {
        return Ok(None);
    }
    let text = value.as_str().unwrap_or("");
    let is_shared_inside = text
        .strip_prefix("service:")
        .is_some_and(|other| wanted.iter().any(|one| one == other));
    let is_closed = match key {
        "network_mode" => text == "none" || is_shared_inside,
        "pid" => is_shared_inside,
        "ipc" => is_shared_inside || matches!(text, "none" | "private" | "shareable"),
        "cgroup" => text == "private",
        "cap_add" => value
            .as_array()
            .is_some_and(|all| all.iter().all(is_harmless_right)),
        "security_opt" => value.as_array().is_some_and(|all| {
            all.iter().all(|one| {
                matches!(
                    one.as_str(),
                    Some("no-new-privileges" | "no-new-privileges:true" | "no-new-privileges=true")
                )
            })
        }),
        "post_start" | "pre_stop" => value.as_array().is_some_and(|all| {
            all.iter()
                .all(|hook| hook.get("privileged").is_none_or(is_nothing))
        }),
        _ if LEFT_OUT.contains(&key) => return Ok(None),
        _ => false,
    };
    if is_closed {
        return Ok(Some(value.clone()));
    }
    let what = if text.is_empty() {
        key.to_owned()
    } else {
        format!("{key} {text}")
    };
    Err(refused!(
        "{name} has {what}, with which a copy of it could reach more than the copy, so it is not tried"
    ))
}

fn is_harmless_right(right: &Value) -> bool {
    let right = right.as_str().unwrap_or("").to_ascii_uppercase();
    HARMLESS_RIGHTS.contains(&right.strip_prefix("CAP_").unwrap_or(&right))
}

/// The networks of a service with all the names it goes by. Compose gives it
/// the name of the service, and Docker that of the container, which is another
/// one in a trial.
fn networks_of(asked: &Map<String, Value>) -> Map<String, Value> {
    let container = asked.get("container_name").and_then(Value::as_str);
    let joined = asked.get("networks").and_then(Value::as_object);
    let nothing = Map::from_iter([("default".to_owned(), Value::Null)]);
    let joined = joined
        .filter(|joined| !joined.is_empty())
        .unwrap_or(&nothing);
    let one = |options: &Value| {
        let aliases = options
            .get("aliases")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        let aliases = aliases.filter_map(Value::as_str).chain(container);
        json!({"aliases": aliases.collect::<BTreeSet<_>>()})
    };
    joined
        .iter()
        .map(|(name, options)| (name.clone(), one(options)))
        .collect()
}

impl Mounts<'_> {
    fn of(&mut self, name: &str, asked: &Map<String, Value>) -> Outcome<Vec<Value>> {
        let mut mounts = Vec::new();
        let mut given = Vec::new();
        let all = asked.get("volumes").and_then(Value::as_array);
        for mount in all.into_iter().flatten() {
            let text = |key: &str| mount.get(key).and_then(Value::as_str).unwrap_or("");
            let target = text("target").trim_end_matches('/').to_owned();
            given.push(target.clone());
            let source = match text("type") {
                "volume" if text("source").is_empty() => None,
                "volume" => Some(Place::Volume(self.model.volume_name(text("source")))),
                "bind" => Some(Place::Path(text("source").to_owned())),
                "tmpfs" => {
                    mounts.push(json!({"type": "tmpfs", "target": target}));
                    continue;
                }
                other => {
                    return Err(refused!(
                        "{name} has a mount of type {other}, which cannot be copied"
                    ));
                }
            };
            let is_read_only = mount.get("read_only") == Some(&Value::Bool(true));
            if let Some((index, copy)) = copy_for(self.point, name, &target, source.as_ref()) {
                mounts.push(copy_mount(index, copy, &target, is_read_only));
                continue;
            }
            let Some(place) = source else {
                mounts.push(json!({"type": "volume", "target": target}));
                continue;
            };
            if let Some(outer) = self.copy_around(&place) {
                return Err(refused!(
                    "{} is inside {outer}, which is copied, so a trial cannot give {name} the two apart",
                    place.name()
                ));
            }
            if !is_read_only {
                self.dropped.push(format!(
                    "the right to write to {} in {name}",
                    quote(place.name())
                ));
            }
            mounts.push(self.read_only(&place, &target));
            self.given.push(place);
        }
        // Volumes that only the image declares.
        for (index, copy) in self.point.record.copies.iter().enumerate() {
            for spot in copy.spots.iter().filter(|spot| spot.service == name) {
                let target = spot.destination.trim_end_matches('/').to_owned();
                if !given.contains(&target) {
                    mounts.push(copy_mount(index, copy, &target, false));
                    given.push(target);
                }
            }
        }
        Ok(mounts)
    }

    fn copy_around(&self, place: &Place) -> Option<&str> {
        let mut copies = self.point.record.copies.iter();
        let outer = copies.find(|copy| crate::choice::covers(&copy.place, place))?;
        Some(outer.place.name())
    }

    fn read_only(&mut self, place: &Place, target: &str) -> Value {
        match place {
            Place::Volume(volume) => {
                let key = format!("read{}", self.volumes.len());
                self.volumes
                    .insert(key.clone(), json!({"external": true, "name": volume}));
                json!({"type": "volume", "source": key, "target": target, "read_only": true, "volume": {"nocopy": true}})
            }
            Place::Path(path) => json!({
                "type": "bind", "source": path, "target": target, "read_only": true,
                "bind": {"create_host_path": false, "propagation": "rprivate"}
            }),
        }
    }
}

fn copy_for<'p>(
    point: &'p Point,
    service: &str,
    target: &str,
    source: Option<&Place>,
) -> Option<(usize, &'p Copy)> {
    let mut copies = point.record.copies.iter().enumerate();
    copies.find(|(_, copy)| match source {
        Some(source) => crate::choice::is_same(source, &copy.place),
        None => copy.spots.iter().any(|spot| {
            spot.service == service && spot.destination.trim_end_matches('/') == target
        }),
    })
}

fn copy_mount(index: usize, copy: &Copy, target: &str, is_read_only: bool) -> Value {
    let mut options = json!({"nocopy": true});
    if copy.kind == Kind::File {
        options["subpath"] = json!(crate::helper::FILE);
    }
    json!({
        "type": "volume", "source": format!("copy{index}"), "target": target,
        "read_only": is_read_only, "volume": options
    })
}

/// A socket, pipe or device in what is only lent leads to a program that is not
/// part of the copy, also when it is mounted read-only. Another file system
/// inside it can stay writable on older systems.
fn check_doors(helper: &Helper, given: &[Place]) -> Outcome<()> {
    let Some((place, path)) = helper.find_door(given)? else {
        return Ok(());
    };
    let whole = format!("{}{path}", place.name());
    Err(refused!(
        "a copy could reach a running program through {}, a socket, pipe, device or file system in what is mounted and not copied, so it is not tried",
        quote(&whole)
    ))
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Network {
    name: String,
    driver: String,
    internal: bool,
    options: Option<BTreeMap<String, String>>,
}

/// Looks at what Docker made of the model before anything in it runs.
fn check_isolation(session: &Session, trial: &App, point: &Point) -> Outcome<()> {
    let docker = session.docker;
    let option = Closed::of(docker)?.option();
    let filter = format!("label={PROJECT}={}", trial.name);
    let ids = docker.run(&["network", "ls", "--quiet", "--filter", &filter])?;
    let mut arguments = vec!["network", "inspect"];
    arguments.extend(ids.split_whitespace());
    let networks: Vec<Network> = if arguments.len() == 2 {
        Vec::new()
    } else {
        docker.read(&arguments)?
    };
    // Read last, so that nothing that was attached before goes unseen.
    let trial = App::read(docker, &trial.name)?;
    let others: Vec<_> = app::inspect(docker, &[])?
        .into_iter()
        .filter(|other| trial.containers.iter().all(|own| own.id != other.id))
        .collect();
    let borrowed: Vec<_> = others
        .iter()
        .flat_map(|other| &other.mounts)
        .map(|mount| mount.name.as_str())
        .collect();
    let ids: Vec<_> = trial
        .containers
        .iter()
        .map(|container| container.id.as_str())
        .collect();
    let copies: Vec<_> = point
        .record
        .copies
        .iter()
        .map(|copy| copy.volume.as_str())
        .collect();
    let closed: Vec<_> = networks
        .iter()
        .filter(|network| {
            let options = network.options.as_ref();
            let has_option = options
                .and_then(|all| all.get(option.0))
                .is_some_and(|value| value == option.1);
            network.internal && network.driver == "bridge" && has_option
        })
        .map(|network| network.name.as_str())
        .collect();
    if trial.containers.is_empty() {
        return Err(refused!("Compose made no container for the trial"));
    }
    for container in &trial.containers {
        if let Some(way) = way_out(container, &closed, &ids, &copies, &borrowed) {
            return Err(refused!(
                "Docker gave {} {way}, so it is not started",
                container.short_name()
            ));
        }
    }
    Ok(())
}

/// The first thing by which a container could reach more than the copy.
fn way_out(
    container: &Container,
    closed: &[&str],
    trial: &[&str],
    copies: &[&str],
    borrowed: &[&str],
) -> Option<String> {
    let host = &container.host_config;
    let is_inside = |mode: &str| {
        mode.strip_prefix("container:")
            .is_some_and(|id| trial.contains(&id))
    };
    let networks = container
        .network_settings
        .networks
        .iter()
        .flatten()
        .map(|(name, _)| name);
    for network in networks {
        if network != "none" && !closed.contains(&network.as_str()) {
            return Some(format!("the network {network}"));
        }
    }
    let mode = host.network_mode.as_str();
    if mode != "none" && !is_inside(mode) && !closed.contains(&mode) {
        return Some(format!("the network {mode}"));
    }
    for (what, mode, allowed) in [
        ("processes", &host.pid_mode, &[""][..]),
        (
            "memory",
            &host.ipc_mode,
            &["", "none", "private", "shareable"],
        ),
        ("host name", &host.uts_mode, &[""]),
        ("users", &host.userns_mode, &[""]),
        ("control groups", &host.cgroupns_mode, &["", "private"]),
    ] {
        if !allowed.contains(&mode.as_str()) && !is_inside(mode) {
            return Some(format!("the {what} of {mode}"));
        }
    }
    let has = |all: &Option<Vec<String>>| all.as_ref().is_some_and(|all| !all.is_empty());
    let has_more = |all: &Option<Vec<Value>>| all.as_ref().is_some_and(|all| !all.is_empty());
    let rights = host
        .cap_add
        .iter()
        .flatten()
        .all(|right| is_harmless_right(&json!(right)));
    let options = host
        .security_opt
        .iter()
        .flatten()
        .all(|option| option.starts_with("no-new-privileges"));
    let ports = host
        .port_bindings
        .iter()
        .flatten()
        .any(|(_, bound)| bound.is_some());
    let net_settings = host
        .sysctls
        .iter()
        .flatten()
        .any(|(name, _)| name.starts_with("net."));
    for (is_open, what) in [
        (host.privileged, "all rights of the machine"),
        (net_settings, "a setting of the network"),
        (!rights, "more rights"),
        (!options, "less protection"),
        (ports, "a port of the machine"),
        (has(&host.extra_hosts), "addresses of other machines"),
        (has(&host.links), "links to other containers"),
        (has(&host.volumes_from), "volumes of other containers"),
        (
            has_more(&host.devices) || has_more(&host.device_requests),
            "a device",
        ),
    ] {
        if is_open {
            return Some(what.to_owned());
        }
    }
    let open = container.mounts.iter().find(|mount| {
        let is_copy = copies.contains(&mount.name.as_str());
        let is_fresh = is_anonymous(&mount.name) && !borrowed.contains(&mount.name.as_str());
        mount.is_writable
            && mount.kind != "tmpfs"
            && !(mount.kind == "volume" && (is_copy || is_fresh))
    })?;
    Some(format!("the right to write to {}", open.source))
}

fn is_anonymous(volume: &str) -> bool {
    volume.len() == 64 && volume.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn save_trial_logs(session: &Session, point: &Point) -> Option<String> {
    let trial = Session {
        docker: session.docker,
        store: session.store,
        app: name_of(&session.app),
    };
    // The folder of the moment is removed with the trial.
    let kept = Point {
        directory: point.directory.parent()?.to_owned(),
        record: point.record.clone(),
    };
    Some(save_logs(&trial, &kept))
}

/// Removes the containers, networks, volumes and image names of a trial, and
/// lets the application go on if it is still frozen.
pub fn clean(session: &Session, point: &Point) -> Outcome<()> {
    let docker = session.docker;
    if point.phase()? == Phase::Copying {
        let app = App::read(docker, &session.app)?;
        let ids: Vec<_> = app
            .containers
            .iter()
            .chain(&app.one_offs)
            .map(|c| c.id.as_str())
            .collect();
        thaw(docker, &ids)?;
    }
    let helper = format!("volumeback-{}-{}", session.app, point.record.id);
    crate::helper::remove_container(docker, &helper)?;
    let project = name_of(&session.app);
    let own = |container: &Container| container.label_of(LABEL_POINT) == point.record.id;
    let trial = App::read(docker, &project)?;
    for container in trial.containers.iter().filter(|container| own(container)) {
        docker.run(&["rm", "--force", "--volumes", &container.id])?;
    }
    let filter = format!("label={PROJECT}={project}");
    let networks = docker.run(&["network", "ls", "--quiet", "--filter", &filter])?;
    for network in networks.split_whitespace() {
        docker.run(&["network", "rm", network])?;
    }
    let names = docker.run(&[
        "image",
        "ls",
        "--format",
        "{{.Repository}}:{{.Tag}}",
        "volumeback/trial",
    ])?;
    let prefix = image_prefix(point);
    for name in names.lines().filter(|name| name.starts_with(&prefix)) {
        docker.run(&["image", "rm", "--no-prune", name])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOSED: Closed = Closed {
        has_isolated_mode: true,
    };

    fn cut_off(service: Value) -> Outcome<Isolated> {
        let mut service = service;
        service["image"] = json!("shop:2");
        let model = Model(json!({
            "name": "shop",
            "services": {
                "web": service, "db": {"image": "db:1"},
                "idle": {"image": "x", "privileged": true}
            },
            "networks": {"front": {"name": "shop_front", "external": true}},
            "volumes": {"data": {"name": "shop_data"}, "photos": {"name": "shop_photos"}},
            "secrets": {
                "key": {"name": "shop_key", "file": "/srv/shop/key"},
                "other": {"file": "/unused"}
            }
        }));
        let point = Point {
            directory: "/nowhere".into(),
            record: crate::state::tests::record(),
        };
        let image = |name: &str| (name.to_owned(), format!("volumeback/trial:{name}"));
        let images = BTreeMap::from([image("web"), image("db")]);
        let wanted = ["web".to_owned(), "db".to_owned()];
        isolate(
            &model,
            "volumeback-try-shop",
            &point,
            &images,
            &wanted,
            CLOSED,
        )
    }

    #[test]
    fn trials_of_two_applications_share_no_name() {
        let mut one = Point {
            directory: "/nowhere".into(),
            record: crate::state::tests::record(),
        };
        let first = image_prefix(&one);
        one.record.app = "other".into();
        assert_ne!(first, image_prefix(&one));
    }

    #[test]
    fn a_trial_is_made_of_what_is_known_to_be_closed() {
        let Isolated { model: Model(model), dropped, given } = cut_off(json!({
            "container_name": "shop", "ports": [{"target": 80}], "labels": {"traefik.enable": "true"},
            "logging": {"driver": "gelf"}, "devices": [{"source": "/dev/ttyUSB0"}],
            "environment": {"A": "1"}, "external_links": ["db"], "extra_hosts": ["x=host-gateway"],
            "networks": {"front": {"ipv4_address": "10.0.0.9", "aliases": ["shop2"]}},
            "cap_add": ["CAP_IPC_LOCK", "chown"], "privileged": false, "x-note": "y",
            "sysctls": {"net.ipv6.conf.all.disable_ipv6": 0, "kernel.shm_rmid_forced": 1},
            "links": ["db:database"],
            "security_opt": ["no-new-privileges:true"], "secrets": [{"source": "key"}]
        }))
        .unwrap();
        let web = model["services"]["web"].as_object().unwrap();
        for gone in [
            "container_name",
            "ports",
            "devices",
            "external_links",
            "extra_hosts",
            "x-note",
        ] {
            assert!(!web.contains_key(gone), "{gone}");
        }
        assert_eq!(
            web["labels"],
            json!({LABEL_APP: "shop", LABEL_POINT: "20260102-030405"})
        );
        assert_eq!(web["logging"]["driver"], "json-file");
        assert_eq!(
            web["networks"],
            json!({"front": {"aliases": ["shop", "shop2"]}})
        );
        assert!(model["services"].get("idle").is_none());
        for network in ["front", "default"] {
            assert_eq!(model["networks"][network], CLOSED.network());
        }
        assert_eq!(model["secrets"], json!({"key": {"file": "/srv/shop/key"}}));
        assert_eq!(given, [Place::Path("/srv/shop/key".into())]);
        assert_eq!(web["sysctls"], json!({"kernel.shm_rmid_forced": 1}));
        assert!(!web.contains_key("links"));
        assert_eq!(
            model["services"]["db"]["networks"],
            json!({"default": {"aliases": ["database"]}})
        );
        assert_eq!(
            dropped,
            [
                "devices of web",
                "external_links of web",
                "extra_hosts of web",
                "sysctls of the network of web"
            ]
        );
    }

    #[test]
    fn a_trial_writes_to_copies_only() {
        let Isolated { model: Model(model), dropped, given } = cut_off(json!({"volumes": [
            {"type": "volume", "source": "data", "target": "/data/"},
            {"type": "volume", "source": "photos", "target": "/photos"},
            {"type": "bind", "source": "/srv/shop/up", "target": "/up", "bind": {"propagation": "shared"}},
            {"type": "bind", "source": "/srv/shop/conf", "target": "/conf"},
            {"type": "bind", "source": "/srv/other", "target": "/other", "bind": {"propagation": "shared"}},
            {"type": "tmpfs", "target": "/tmp"}
        ]}))
        .unwrap();
        let mounts = model["services"]["web"]["volumes"].as_array().unwrap();
        let at = |target: &str| mounts.iter().find(|mount| mount["target"] == target);
        assert_eq!(at("/data").unwrap()["source"], "copy0");
        assert_eq!(at("/up").unwrap()["source"], "copy1");
        assert_eq!(at("/conf").unwrap()["volume"]["subpath"], "file");
        assert_eq!(
            at("/hidden").unwrap()["source"],
            "copy3",
            "what only the image declares"
        );
        assert_eq!(at("/photos").unwrap()["read_only"], true);
        assert_eq!(at("/other").unwrap()["read_only"], true);
        assert_eq!(at("/other").unwrap()["bind"]["propagation"], "rprivate");
        assert_eq!(model["volumes"]["copy0"]["name"], "volumeback-shop-1-0");
        assert_eq!(
            given,
            [
                Place::Volume("shop_photos".into()),
                Place::Path("/srv/other".into())
            ]
        );
        assert_eq!(dropped.len(), 2, "{dropped:?}");
    }

    #[test]
    fn what_is_not_known_to_be_closed_is_refused() {
        for open in [
            json!({"network_mode": "host"}),
            json!({"network_mode": "bridge"}),
            json!({"network_mode": "default"}),
            json!({"network_mode": "shop_front"}),
            json!({"network_mode": "container:other"}),
            json!({"network_mode": "service:idle"}),
            json!({"pid": "host"}),
            json!({"pid": "container:other"}),
            json!({"ipc": "host"}),
            json!({"uts": "host"}),
            json!({"userns_mode": "host"}),
            json!({"cgroup": "host"}),
            json!({"cgroup_parent": "system"}),
            json!({"privileged": true}),
            json!({"use_api_socket": true}),
            json!({"cap_add": ["CHOWN", "NET_ADMIN"]}),
            json!({"cap_add": ["ALL"]}),
            json!({"security_opt": ["seccomp:unconfined"]}),
            json!({"volumes_from": ["container:other"]}),
            json!({"runtime": "other"}),
            json!({"post_start": [{"command": ["x"], "privileged": true}]}),
            json!({"provider": {"type": "x"}}),
            json!({"credential_spec": {"file": "x"}}),
            json!({"something_new": "x"}),
            json!({"volumes": [{"type": "npipe", "source": "x", "target": "/x"}]}),
            json!({"volumes": [{"type": "bind", "source": "/srv/shop/up/inner", "target": "/x"}]}),
        ] {
            assert!(
                matches!(cut_off(open.clone()), Err(Problem::Refused(_))),
                "{open}"
            );
        }
        for closed in ["none", "service:db"] {
            let made = cut_off(json!({"network_mode": closed})).unwrap().model.0;
            assert_eq!(made["services"]["web"]["network_mode"], closed);
            assert!(made["services"]["web"].get("networks").is_none());
        }
    }

    #[test]
    fn docker_is_not_believed_about_the_network_settings_either() {
        let container: Container = serde_json::from_value(json!({
            "Id": "1", "Name": "/try-web-1", "Image": "x", "State": {"Status": "created"},
            "Config": {}, "HostConfig": {"NetworkMode": "none", "Sysctls": {"net.ipv6.conf.all.disable_ipv6": "0"}}
        }))
        .unwrap();
        let way = way_out(&container, &[], &["1"], &[], &[]);
        assert_eq!(way.as_deref(), Some("a setting of the network"));
    }

    #[test]
    fn docker_is_not_believed_either() {
        let way = |change: Value| {
            let mut whole = json!({
                "Id": "1", "Name": "/try-web-1", "Image": "x", "State": {"Status": "created"},
                "Config": {}, "HostConfig": {"NetworkMode": "try_default", "IpcMode": "private"},
                "NetworkSettings": {"Networks": {"try_default": {}}},
                "Mounts": [
                    {"Type": "volume", "Name": "copy", "RW": true},
                    {"Type": "volume", "Name": "a".repeat(64), "RW": true},
                    {"Type": "bind", "Source": "/srv", "RW": false}
                ]
            });
            for (key, value) in change.as_object().unwrap() {
                for (inner, value) in value.as_object().unwrap() {
                    whole[key][inner] = value.clone();
                }
            }
            let container = serde_json::from_value(whole).unwrap();
            way_out(&container, &["try_default"], &["1", "2"], &["copy"], &["b"])
        };
        assert_eq!(way(json!({})), None);
        assert_eq!(
            way(json!({"HostConfig": {"NetworkMode": "container:2"}})),
            None
        );
        for (change, reason) in [
            (
                json!({"NetworkSettings": {"Networks": {"try_default": {}, "bridge": {}}}}),
                "the network bridge",
            ),
            (
                json!({"HostConfig": {"NetworkMode": "host"}}),
                "the network host",
            ),
            (
                json!({"HostConfig": {"NetworkMode": "container:9"}}),
                "the network container:9",
            ),
            (
                json!({"HostConfig": {"PidMode": "host"}}),
                "the processes of host",
            ),
            (
                json!({"HostConfig": {"IpcMode": "host"}}),
                "the memory of host",
            ),
            (
                json!({"HostConfig": {"UTSMode": "host"}}),
                "the host name of host",
            ),
            (
                json!({"HostConfig": {"UsernsMode": "host"}}),
                "the users of host",
            ),
            (
                json!({"HostConfig": {"CgroupnsMode": "host"}}),
                "the control groups of host",
            ),
            (
                json!({"HostConfig": {"Privileged": true}}),
                "all rights of the machine",
            ),
            (
                json!({"HostConfig": {"CapAdd": ["SYS_ADMIN"]}}),
                "more rights",
            ),
            (
                json!({"HostConfig": {"SecurityOpt": ["seccomp=unconfined"]}}),
                "less protection",
            ),
            (
                json!({"HostConfig": {"PortBindings": {"80/tcp": [{}]}}}),
                "a port of the machine",
            ),
            (
                json!({"HostConfig": {"ExtraHosts": ["x:1.2.3.4"]}}),
                "addresses of other machines",
            ),
            (
                json!({"HostConfig": {"Links": ["x"]}}),
                "links to other containers",
            ),
            (
                json!({"HostConfig": {"VolumesFrom": ["x"]}}),
                "volumes of other containers",
            ),
            (json!({"HostConfig": {"Devices": [{}]}}), "a device"),
        ] {
            assert_eq!(way(change).as_deref(), Some(reason));
        }
        for mount in [
            json!({"Type": "bind", "Source": "/srv", "RW": true}),
            json!({"Type": "volume", "Name": "shop_data", "Source": "/x", "RW": true}),
        ] {
            let container: Container = serde_json::from_value(json!({
                "Id": "1", "Name": "/try-web-1", "Image": "x", "State": {"Status": "created"},
                "Config": {}, "HostConfig": {"NetworkMode": "none"}, "Mounts": [mount]
            }))
            .unwrap();
            assert!(way_out(&container, &[], &["1"], &["copy"], &[]).is_some());
        }
    }
}
