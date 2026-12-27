//! Finds the configuration that the running containers were started with.
//!
//! The Compose files may already ask for the new version. Going back needs the
//! old configuration, and only one that is proven to be it will do.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::app::{App, Container, DIRECTORY, ENV_FILES, FILES, HASH, VERSION};
use crate::compose::{Compose, Model, plain_version};
use crate::docker::Docker;
use crate::problem::{Outcome, refused};
use crate::text::{list, quote};

/// The configuration of the running version.
#[derive(Debug, Clone)]
pub struct Previous {
    pub compose: Compose,
    /// The images to put over those in the files, when the files already name
    /// others.
    pub images: BTreeMap<String, String>,
    pub model: Model,
    /// Services that were compared by what can be seen, because another version
    /// of Compose started them.
    pub inexact: Vec<String>,
}

/// How Compose was called for the running containers.
pub fn call(app: &App, files: &[String], own: &str) -> Outcome<Compose> {
    let Some(first) = app.containers.first() else {
        return Err(refused!("{} has no containers", app.name));
    };
    let paths = |label: &str| -> Vec<String> {
        let all = first.label_of(label).split(',').map(str::trim);
        all.filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let directory = first.label_of(DIRECTORY).to_owned();
    let mut found = if files.is_empty() {
        paths(FILES)
    } else {
        files.to_vec()
    };
    found.retain(|file| !file.starts_with(own));
    if let Some(gone) = found
        .iter()
        .find(|file| !std::path::Path::new(file).is_file())
    {
        return Err(refused!(
            "the Compose file {gone} of {} is not on this machine. Name the file with --file",
            app.name
        ));
    }
    if found.is_empty() {
        return Err(refused!(
            "the containers of {} do not say which Compose file they came from. Name it with --file",
            app.name
        ));
    }
    Ok(Compose {
        project: app.name.clone(),
        directory,
        files: found,
        env_files: paths(ENV_FILES),
    })
}

/// Proves which configuration started the containers of `app`.
///
/// `files` is taken as it is, and with the images of the containers. `current`
/// is the version of Compose.
pub fn prove(docker: &Docker, app: &App, files: &Compose, current: &str) -> Outcome<Previous> {
    let model = files.resolve(docker)?;
    model
        .values()
        .into_iter()
        .for_each(|value| docker.talk.keep_secret(value));
    let absent: Vec<_> = app
        .services()
        .into_iter()
        .filter(|name| model.service(name).is_none())
        .collect();
    if !absent.is_empty() {
        return Err(refused!(
            "{} runs, but is not in {}. {}",
            list(&absent),
            quote_files(files),
            way_out(app)
        ));
    }
    let images = other_images(app, &model)?;
    for images in [BTreeMap::new(), images.clone()] {
        let model = model.with_images(&images);
        let hashes = files.hashes(docker, &model)?;
        if app
            .containers
            .iter()
            .all(|container| is_proven(container, &hashes))
        {
            return Ok(Previous {
                compose: files.clone(),
                images,
                model,
                inexact: Vec::new(),
            });
        }
    }
    let model = model.with_images(&images);
    let hashes = files.hashes(docker, &model)?;
    let mut inexact = BTreeSet::new();
    let mut reasons = Vec::new();
    for container in app
        .containers
        .iter()
        .filter(|container| !is_proven(container, &hashes))
    {
        let service = container.service();
        let then = plain_version(container.label_of(VERSION));
        let differences = model
            .service(service)
            .map(|asked| differences(asked, container, &model));
        let differences = differences.unwrap_or_default();
        if then != current && differences.is_empty() {
            inexact.insert(service.to_owned());
        } else if differences.is_empty() {
            reasons.push(format!("{service} was started with other settings"));
        } else {
            reasons.push(format!(
                "{service} was started with another {}",
                list(&differences)
            ));
        }
    }
    reasons.dedup();
    if reasons.is_empty() {
        let inexact = inexact.into_iter().collect();
        return Ok(Previous {
            compose: files.clone(),
            images,
            model,
            inexact,
        });
    }
    Err(refused!(
        "{} asks for more than other images, so it cannot tell how to go back: {}. {}",
        quote_files(files),
        reasons.join(", and "),
        way_out(app)
    ))
}

fn quote_files(files: &Compose) -> String {
    list(
        &files
            .files
            .iter()
            .map(|file| quote(file))
            .collect::<Vec<_>>(),
    )
}

fn way_out(app: &App) -> String {
    format!(
        "Give the file that {} was started with as --previous <file>, or bring that change in by itself first",
        app.name
    )
}

fn is_proven(container: &Container, hashes: &BTreeMap<String, String>) -> bool {
    let hash = container.label_of(HASH);
    !hash.is_empty()
        && hashes
            .get(container.service())
            .is_some_and(|known| known == hash)
}

/// The images that the containers have and the files do not name.
fn other_images(app: &App, model: &Model) -> Outcome<BTreeMap<String, String>> {
    let mut images: BTreeMap<String, String> = BTreeMap::new();
    for container in &app.containers {
        let service = container.service();
        let image = &container.config.image;
        if let Some(other) = images.insert(service.to_owned(), image.clone())
            && other != *image
        {
            return Err(refused!(
                "the containers of {service} have different images. Run docker compose up --detach first, so that {} is one version",
                app.name
            ));
        }
    }
    images.retain(|service, image| {
        model.names_image(service) && model.image(service).as_ref() != Some(image)
    });
    Ok(images)
}

/// In what a container visibly differs from what the model asks for.
fn differences(asked: &Value, container: &Container, model: &Model) -> Vec<&'static str> {
    let mut found = Vec::new();
    let environment = asked.get("environment").and_then(Value::as_object);
    let has = |key: &str, value: &str| container.env().any(|pair| pair == (key, value));
    let is_same = environment.into_iter().flatten().all(|(key, value)| {
        value
            .as_str()
            .is_none_or(|value| has(key, &unescape(value)))
    });
    if !is_same {
        found.push("environment");
    }
    for (key, actual) in [
        ("command", &container.config.cmd),
        ("entrypoint", &container.config.entrypoint),
    ] {
        let wanted = asked.get(key).and_then(Value::as_array);
        let wanted = wanted.map(|words| {
            let words = words.iter().filter_map(Value::as_str);
            words.map(unescape).collect::<Vec<_>>()
        });
        if wanted.is_some_and(|wanted| wanted != actual.clone().unwrap_or_default()) {
            found.push(key);
        }
    }
    if !mounts(asked, model).iter().all(|(source, target)| {
        container.mounts.iter().any(|mount| {
            let is_there = same_path(&mount.destination, target);
            is_there
                && source
                    .as_ref()
                    .is_none_or(|source| *source == mount.name || *source == mount.source)
        })
    }) {
        found.push("volumes");
    }
    if ports(asked) != bound(container) {
        found.push("ports");
    }
    found
}

fn unescape(text: &str) -> String {
    text.replace("$$", "$")
}

fn same_path(one: &str, other: &str) -> bool {
    one.trim_end_matches('/') == other.trim_end_matches('/')
}

/// The volumes and folders a service asks for, as source and target.
fn mounts(asked: &Value, model: &Model) -> Vec<(Option<String>, String)> {
    let all = asked.get("volumes").and_then(Value::as_array);
    let text = |mount: &Value, key: &str| mount.get(key).and_then(Value::as_str).map(str::to_owned);
    all.into_iter()
        .flatten()
        .filter(|mount| matches!(text(mount, "type").as_deref(), Some("volume" | "bind")))
        .filter_map(|mount| {
            let is_volume = text(mount, "type").as_deref() == Some("volume");
            let source = text(mount, "source").map(|source| {
                if is_volume {
                    volume_name(model, &source)
                } else {
                    source
                }
            });
            Some((source, text(mount, "target")?))
        })
        .collect()
}

/// The name in Docker of a volume in a Compose file.
pub fn volume_name(model: &Model, key: &str) -> String {
    let volume = model.0.get("volumes").and_then(|all| all.get(key));
    let name = volume
        .and_then(|volume| volume.get("name"))
        .and_then(Value::as_str);
    name.unwrap_or(key).to_owned()
}

fn ports(asked: &Value) -> BTreeSet<(String, String)> {
    let all = asked.get("ports").and_then(Value::as_array);
    all.into_iter()
        .flatten()
        .map(|port| {
            let target = port.get("target").and_then(Value::as_u64).unwrap_or(0);
            let protocol = port
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("tcp");
            let published = port.get("published").and_then(Value::as_str).unwrap_or("");
            (format!("{target}/{protocol}"), published.to_owned())
        })
        .collect()
}

fn bound(container: &Container) -> BTreeSet<(String, String)> {
    let all = container.host_config.port_bindings.iter().flatten();
    all.flat_map(|(port, bindings)| {
        let bindings = bindings.iter().flatten();
        bindings.map(|binding| (port.clone(), binding.host_port.clone()))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn container(value: &Value) -> Container {
        let mut whole = json!({
            "Id": "1", "Name": "/shop-web-1", "Image": "sha256:1",
            "State": {"Status": "running"},
            "Config": {
                "Image": "web:1", "Env": ["A=1", "P=a$b", "PATH=/bin"],
                "Cmd": ["run", "$x"], "Entrypoint": null
            },
            "HostConfig": {"PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "8080"}]}},
            "Mounts": [
                {"Type": "volume", "Name": "shop_data", "Source": "/x", "Destination": "/data", "RW": true},
                {"Type": "bind", "Source": "/srv/conf", "Destination": "/conf", "RW": false}
            ]
        });
        for (key, value) in value.as_object().unwrap() {
            whole["Config"][key] = value.clone();
        }
        serde_json::from_value(whole).unwrap()
    }

    fn asked() -> Value {
        json!({
            "environment": {"A": "1", "P": "a$$b", "UNSET": null},
            "command": ["run", "$$x"], "entrypoint": null,
            "volumes": [
                {"type": "volume", "source": "data", "target": "/data/"},
                {"type": "bind", "source": "/srv/conf", "target": "/conf"},
                {"type": "tmpfs", "target": "/tmp"}
            ],
            "ports": [{"target": 80, "published": "8080", "protocol": "tcp"}]
        })
    }

    fn model() -> Model {
        Model(json!({"volumes": {"data": {"name": "shop_data"}}}))
    }

    #[test]
    fn sees_no_difference_where_there_is_none() {
        assert_eq!(
            differences(&asked(), &container(&json!({})), &model()),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn names_what_differs() {
        let mut changed = asked();
        changed["environment"]["A"] = json!("2");
        changed["command"] = json!(["other"]);
        changed["volumes"][0]["source"] = json!("elsewhere");
        changed["ports"] = json!([]);
        let found = differences(&changed, &container(&json!({})), &model());
        assert_eq!(found, ["environment", "command", "volumes", "ports"]);
    }
}
