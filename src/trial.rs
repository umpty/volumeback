//! Tries a new version on a copy of the data, next to the running one.

use std::collections::BTreeMap;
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
use crate::previous::volume_name;
use crate::problem::{Outcome, Problem, refused};
use crate::state::{Copy, Phase, Point, Reason};
use crate::talk::Talk;
use crate::text::{count, duration, list, quote, size};
use crate::update::{
    Request, abandon, check_databases, fetch, new_images, plan, say_skipped, wanted_services,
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
    let selection = select(docker, &helper, &plan.app, &request.wishes, &command)?;
    selection.check_room()?;
    session.claim(&helper)?;
    let moment = Moment {
        reason: Reason::Trial,
        id,
        app: &plan.app,
        previous: &plan.previous,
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
        Verdict::Bad(reason) => {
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
    let services = wanted_services(&plan.app, &plan.previous.model, &plan.model);
    if !request.is_offline {
        fetch(session, plan, &services)?;
    }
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
    let (model, dropped) = isolate(&plan.model, &project, point, &images_by_service, &services)?;
    if !dropped.is_empty() {
        Talk::note(&format!("the copy runs without {}", list(&dropped)));
    }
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
    let started = Instant::now();
    let mut start = vec!["up", "--detach", "--no-build", "--pull", "never"];
    start.extend(services.iter().map(String::as_str));
    let limit = request
        .patience
        .limit
        .unwrap_or(crate::change::LONGEST_START);
    match docker.within(limit, || compose.run(docker, &start)) {
        Err(Problem::Docker { detail, .. }) => return Ok(Verdict::Bad(detail)),
        Err(Problem::Late(_)) => {
            return Ok(Verdict::Bad(format!(
                "it did not start within {}",
                duration(limit)
            )));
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
    let verdict = health::wait(docker, &project, &expected, &request.patience)?;
    if matches!(verdict, Verdict::Good(_)) {
        docker
            .talk
            .step(&format!("it runs after {}", duration(started.elapsed())));
    }
    Ok(verdict)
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

/// The model of the new version, cut off from everything outside.
fn isolate(
    model: &Model,
    project: &str,
    point: &Point,
    images: &BTreeMap<String, String>,
    wanted: &[String],
) -> Outcome<(Model, Vec<String>)> {
    const KEPT: [&str; 2] = ["configs", "secrets"];
    const DROPPED: [&str; 19] = [
        "ports",
        "container_name",
        "labels",
        "label_file",
        "links",
        "external_links",
        "build",
        "develop",
        "logging",
        "mac_address",
        "networks",
        "volumes",
        "network_mode",
        "profiles",
        "image",
        "annotations",
        "devices",
        "gpus",
        "deploy",
    ];
    let mut volumes = Map::new();
    let mut dropped = Vec::new();
    for (index, copy) in point.record.copies.iter().enumerate() {
        volumes.insert(
            format!("copy{index}"),
            json!({"external": true, "name": copy.volume}),
        );
    }
    let mut services = Map::new();
    let mut networks = Map::from_iter([("default".to_owned(), json!({"internal": true}))]);
    for (name, asked) in model.services() {
        refuse_unsafe(name, asked)?;
        let Some(asked) = asked.as_object() else {
            continue;
        };
        let mut service: Map<_, _> = asked
            .iter()
            .filter(|(key, _)| !DROPPED.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for hardware in ["devices", "gpus"] {
            if asked.contains_key(hardware) {
                dropped.push(format!("the {hardware} of {name}"));
            }
        }
        // A service that is not started still has to be valid.
        let image = images
            .get(name)
            .cloned()
            .or_else(|| model.image(name))
            .unwrap_or_default();
        service.insert("image".into(), Value::String(image));
        service.insert(
            "labels".into(),
            json!({LABEL_APP: point.record.app, LABEL_POINT: point.record.id}),
        );
        if let Some(mode) = asked.get("network_mode") {
            service.insert("network_mode".into(), mode.clone());
            if mode == "bridge" {
                service.remove("network_mode");
            }
        } else if let Some(joined) = asked.get("networks").and_then(Value::as_object) {
            let mut own = Map::new();
            for (network, options) in joined {
                networks.insert(network.clone(), json!({"internal": true}));
                let aliases = options.get("aliases").cloned().unwrap_or_else(|| json!([]));
                own.insert(network.clone(), json!({"aliases": aliases}));
            }
            service.insert("networks".into(), Value::Object(own));
        }
        let mounts = mounts_of(
            name,
            asked,
            model,
            point,
            &mut volumes,
            &mut dropped,
            wanted.contains(&name.to_owned()),
        );
        service.insert("volumes".into(), Value::Array(mounts?));
        services.insert(name.to_owned(), Value::Object(service));
    }
    let mut whole =
        json!({"name": project, "services": services, "networks": networks, "volumes": volumes});
    for key in KEPT {
        if let Some(found) = model.0.get(key).and_then(Value::as_object) {
            let mut found = found.clone();
            for item in found.values_mut().filter_map(Value::as_object_mut) {
                item.remove("name");
            }
            whole[key] = Value::Object(found);
        }
    }
    Ok((Model(whole), dropped))
}

/// What would reach the machine or the outside world whatever the network is.
fn refuse_unsafe(name: &str, asked: &Value) -> Outcome<()> {
    let text = |key: &str| asked.get(key).and_then(Value::as_str).unwrap_or("");
    let is_shared = |mode: &str| mode == "host" || mode.starts_with("container:");
    for key in ["network_mode", "pid", "ipc", "userns_mode", "uts", "cgroup"] {
        if is_shared(text(key)) {
            return Err(refused!(
                "{name} has {key} {}, so a copy of it cannot be kept apart from the running one",
                text(key)
            ));
        }
    }
    for key in ["privileged", "use_api_socket"] {
        if asked.get(key) == Some(&Value::Bool(true)) {
            return Err(refused!(
                "{name} has {key}, so a copy of it cannot be kept apart from the running one"
            ));
        }
    }
    for key in ["volumes_from", "provider"] {
        if asked.get(key).is_some_and(|value| !value.is_null()) {
            return Err(refused!("{name} has {key}, which cannot be copied"));
        }
    }
    Ok(())
}

fn mounts_of(
    name: &str,
    asked: &Map<String, Value>,
    model: &Model,
    point: &Point,
    volumes: &mut Map<String, Value>,
    dropped: &mut Vec<String>,
    is_wanted: bool,
) -> Outcome<Vec<Value>> {
    let mut mounts = Vec::new();
    let mut given = Vec::new();
    let all = asked.get("volumes").and_then(Value::as_array);
    for mount in all.into_iter().flatten() {
        let text = |key: &str| mount.get(key).and_then(Value::as_str).unwrap_or("");
        let (kind, target) = (
            text("type"),
            text("target").trim_end_matches('/').to_owned(),
        );
        given.push(target.clone());
        let source = match kind {
            "volume" if !text("source").is_empty() => {
                Some(Place::Volume(volume_name(model, text("source"))))
            }
            "bind" => Some(Place::Path(text("source").to_owned())),
            "volume" => None,
            "tmpfs" => {
                mounts.push(mount.clone());
                continue;
            }
            other => {
                return Err(refused!(
                    "{name} has a mount of type {other}, which cannot be copied"
                ));
            }
        };
        let is_read_only = mount.get("read_only") == Some(&Value::Bool(true));
        if let Some((index, copy)) = copy_for(point, name, &target, source.as_ref()) {
            mounts.push(copy_mount(index, copy, &target, is_read_only));
        } else if let Some(Place::Path(path)) = &source {
            if is_reachable(path) {
                if is_wanted && is_socket_of_docker(path) {
                    return Err(refused!(
                        "{name} controls Docker through {path}, so a copy of it cannot be kept apart from the running one"
                    ));
                }
                dropped.push(format!("{} in {name}", quote(path)));
                continue;
            }
            let mut mount = mount.clone();
            mount["read_only"] = Value::Bool(true);
            if !is_read_only {
                dropped.push(format!("the right to write to {} in {name}", quote(path)));
            }
            mounts.push(mount);
        } else if let Some(Place::Volume(volume)) = &source {
            if !is_read_only {
                dropped.push(format!("the right to write to {} in {name}", quote(volume)));
            }
            let key = format!("read{}", volumes.len());
            volumes.insert(key.clone(), json!({"external": true, "name": volume}));
            mounts.push(
                json!({"type": "volume", "source": key, "target": target, "read_only": true}),
            );
        } else {
            mounts.push(json!({"type": "volume", "target": target}));
        }
    }
    // Volumes that only the image declares.
    for (index, copy) in point.record.copies.iter().enumerate() {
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

fn copy_for<'p>(
    point: &'p Point,
    service: &str,
    target: &str,
    source: Option<&Place>,
) -> Option<(usize, &'p Copy)> {
    let mut copies = point.record.copies.iter().enumerate();
    copies.find(|(_, copy)| {
        source == Some(&copy.place)
            || source.is_none()
                && copy.spots.iter().any(|spot| {
                    spot.service == service && spot.destination.trim_end_matches('/') == target
                })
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

/// Sockets and devices, through which a copy could reach the outside.
fn is_reachable(path: &str) -> bool {
    ["/dev", "/run", "/var/run", "/proc", "/sys"]
        .iter()
        .any(|folder| std::path::Path::new(path).starts_with(folder))
        || std::path::Path::new(path)
            .extension()
            .is_some_and(|kind| kind == "sock")
}

fn is_socket_of_docker(path: &str) -> bool {
    ["docker.sock", "podman.sock", "containerd.sock"]
        .iter()
        .any(|name| path.ends_with(name))
}

/// Looks at what Docker made of the model before anything in it runs.
fn check_isolation(session: &Session, trial: &App, point: &Point) -> Outcome<()> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Network {
        name: String,
        internal: bool,
    }
    let filter = format!("label={PROJECT}={}", trial.name);
    let ids = session
        .docker
        .run(&["network", "ls", "--quiet", "--filter", &filter])?;
    let ids: Vec<_> = ids.split_whitespace().collect();
    if !ids.is_empty() {
        let mut arguments = vec!["network", "inspect"];
        arguments.extend(ids);
        let networks: Vec<Network> = session.docker.read(&arguments)?;
        if let Some(open) = networks.iter().find(|network| !network.internal) {
            return Err(refused!(
                "Compose made the network {} with a way out",
                open.name
            ));
        }
    }
    for container in &trial.containers {
        let has_ports = container
            .host_config
            .port_bindings
            .iter()
            .flatten()
            .any(|(_, bound)| bound.is_some());
        let is_own = |mount: &app::Mount| {
            mount.kind == "tmpfs"
                || !mount.is_writable
                || mount.kind == "volume"
                    && (point
                        .record
                        .copies
                        .iter()
                        .any(|copy| copy.volume == mount.name)
                        || is_anonymous(&mount.name))
        };
        if has_ports || !container.mounts.iter().all(is_own) {
            return Err(refused!(
                "Compose gave {} a way out of the copy",
                container.short_name()
            ));
        }
    }
    Ok(())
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

    fn cut_off(service: Value) -> Outcome<(Value, Vec<String>)> {
        let mut service = service;
        service["image"] = json!("shop:2");
        let model = Model(json!({
            "name": "shop",
            "services": {"web": service},
            "networks": {"front": {"name": "shop_front", "ipam": {"config": [{"subnet": "10.0.0.0/24"}]}}},
            "volumes": {"data": {"name": "shop_data"}, "photos": {"name": "shop_photos"}},
            "secrets": {"key": {"name": "shop_key", "file": "/srv/shop/key"}}
        }));
        let point = Point {
            directory: "/nowhere".into(),
            record: crate::state::tests::record(),
        };
        let images = BTreeMap::from([("web".to_owned(), "volumeback/trial:1-0".to_owned())]);
        let (model, dropped) = isolate(
            &model,
            "volumeback-try-shop",
            &point,
            &images,
            &["web".to_owned()],
        )?;
        Ok((model.0, dropped))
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
    fn a_trial_has_no_way_out() {
        let (model, dropped) = cut_off(json!({
            "container_name": "shop", "ports": [{"target": 80}], "labels": {"traefik.enable": "true"},
            "logging": {"driver": "gelf"}, "devices": [{"source": "/dev/ttyUSB0"}],
            "environment": {"A": "1"}, "external_links": ["db"],
            "networks": {"front": {"ipv4_address": "10.0.0.9", "aliases": ["shop"]}},
        }))
        .unwrap();
        let web = model["services"]["web"].as_object().unwrap();
        for gone in [
            "container_name",
            "ports",
            "logging",
            "devices",
            "external_links",
        ] {
            assert!(!web.contains_key(gone), "{gone}");
        }
        assert_eq!(
            web["labels"],
            json!({LABEL_APP: "shop", LABEL_POINT: "20260102-030405"})
        );
        assert_eq!(web["networks"], json!({"front": {"aliases": ["shop"]}}));
        assert_eq!(web["environment"], json!({"A": "1"}));
        assert_eq!(web["image"], "volumeback/trial:1-0");
        assert_eq!(
            model["networks"],
            json!({"default": {"internal": true}, "front": {"internal": true}})
        );
        assert_eq!(model["secrets"], json!({"key": {"file": "/srv/shop/key"}}));
        assert_eq!(dropped, ["the devices of web"]);
    }

    #[test]
    fn a_trial_writes_to_copies_only() {
        let (model, dropped) = cut_off(json!({"volumes": [
            {"type": "volume", "source": "data", "target": "/data/"},
            {"type": "volume", "source": "photos", "target": "/photos"},
            {"type": "bind", "source": "/srv/shop/up", "target": "/up"},
            {"type": "bind", "source": "/srv/shop/conf", "target": "/conf"},
            {"type": "bind", "source": "/srv/other", "target": "/other"},
            {"type": "bind", "source": "/run/mysqld/mysqld.sock", "target": "/sock"},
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
        assert!(at("/sock").is_none());
        assert!(at("/tmp").is_some());
        assert_eq!(model["volumes"]["copy0"]["name"], "volumeback-shop-1-0");
        assert_eq!(dropped.len(), 3, "{dropped:?}");
    }

    #[test]
    fn what_shares_the_machine_is_refused() {
        for unsafe_one in [
            json!({"network_mode": "host"}),
            json!({"network_mode": "container:other"}),
            json!({"pid": "host"}),
            json!({"ipc": "host"}),
            json!({"privileged": true}),
            json!({"use_api_socket": true}),
            json!({"volumes_from": ["container:other"]}),
            json!({"volumes": [{"type": "bind", "source": "/var/run/docker.sock", "target": "/x"}]}),
        ] {
            assert!(
                matches!(cut_off(unsafe_one.clone()), Err(Problem::Refused(_))),
                "{unsafe_one}"
            );
        }
        let (model, _) = cut_off(json!({"network_mode": "bridge"})).unwrap();
        assert!(model["services"]["web"].get("network_mode").is_none());
    }
}
