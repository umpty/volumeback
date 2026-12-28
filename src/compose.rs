//! Compose files, and what they ask for once Compose has resolved them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::app::Place;
use crate::docker::Docker;
use crate::problem::{Outcome, Problem, refused};

const OLDEST: (u32, u32) = (2, 29);

/// How Compose is called for an application.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compose {
    pub project: String,
    pub directory: String,
    pub files: Vec<String>,
    pub env_files: Vec<String>,
}

impl Compose {
    fn arguments<'a>(
        &'a self,
        files: impl Iterator<Item = &'a str>,
        rest: &[&'a str],
    ) -> Vec<&'a str> {
        let mut arguments = vec!["compose", "--project-name", &self.project];
        arguments.extend(["--project-directory", &self.directory]);
        // Reading needs every service. Starting names the ones it wants, and
        // must not wake up an optional dependency of a profile that is off.
        if rest.first() == Some(&"config") {
            arguments.extend(["--profile", "*"]);
        }
        files.for_each(|file| arguments.extend(["--file", file]));
        for file in &self.env_files {
            arguments.extend(["--env-file", file]);
        }
        arguments.extend(rest);
        arguments
    }

    pub fn run(&self, docker: &Docker, rest: &[&str]) -> Outcome<String> {
        let files = self.files.iter().map(String::as_str);
        docker.run(&self.arguments(files, rest))
    }

    /// The files with every variable filled in and every path made absolute.
    pub fn resolve(&self, docker: &Docker) -> Outcome<Model> {
        let output = self.run(docker, &["config", "--format", "json"])?;
        Model::parse(&output)
    }

    /// What Compose compares to see whether a container is still as asked.
    ///
    /// It is taken from the resolved model, because `config --hash` on the
    /// files themselves leaves out what an `env_file` holds.
    pub fn hashes(&self, docker: &Docker, model: &Model) -> Outcome<BTreeMap<String, String>> {
        let arguments = self.arguments(["-"].into_iter(), &["config", "--hash", "*"]);
        let output = docker.feed(&arguments, &model.0.to_string())?;
        let pairs = output
            .lines()
            .filter_map(|line| line.trim().rsplit_once(' '));
        Ok(pairs
            .map(|(name, hash)| (name.to_owned(), hash.to_owned()))
            .collect())
    }
}

/// A version without what a distributor adds to it. The label on a container
/// leaves that out: Docker Desktop calls itself 2.29.7-desktop.1 and writes
/// 2.29.7.
pub fn plain_version(version: &str) -> &str {
    let version = version.trim().trim_start_matches('v');
    version.split(['-', '+']).next().unwrap_or(version)
}

/// The version of Compose, which has to be recent enough.
pub fn version(docker: &Docker) -> Outcome<String> {
    let answer = docker.ask(&["compose", "version", "--short"])?;
    if !answer.is_success {
        return Err(refused!(
            "docker compose does not work here. The Compose plugin of Docker is needed"
        ));
    }
    let version = plain_version(&answer.output).to_owned();
    let mut numbers = version.split('.').map(|part| part.parse().unwrap_or(0));
    let found = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
    if found < OLDEST {
        return Err(refused!(
            "Compose {version} is too old. {}.{} or newer is needed",
            OLDEST.0,
            OLDEST.1
        ));
    }
    Ok(version)
}

/// A resolved Compose file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Model(pub Value);

impl Model {
    pub fn parse(text: &str) -> Outcome<Self> {
        let value: Value = serde_json::from_str(text).map_err(|error| Problem::Docker {
            what: "compose config".to_owned(),
            detail: format!("its answer cannot be read: {error}"),
        })?;
        Ok(Self(value))
    }

    pub fn services(&self) -> impl Iterator<Item = (&str, &Value)> {
        let services = self.0.get("services").and_then(Value::as_object);
        let all = services.into_iter().flat_map(Map::iter);
        all.map(|(name, service)| (name.as_str(), service))
    }

    pub fn service(&self, name: &str) -> Option<&Value> {
        self.0.get("services")?.get(name)
    }

    /// The name of the image of a service. Compose makes one up for a service
    /// that is only built.
    pub fn image(&self, service: &str) -> Option<String> {
        let named = self.service(service)?.get("image").and_then(Value::as_str);
        let project = self.0.get("name").and_then(Value::as_str).unwrap_or("");
        Some(named.map_or_else(|| format!("{project}-{service}"), str::to_owned))
    }

    pub fn names_image(&self, service: &str) -> bool {
        self.service(service)
            .is_some_and(|service| service.get("image").is_some())
    }

    pub fn is_built(&self, service: &str) -> bool {
        self.service(service)
            .is_some_and(|service| service.get("build").is_some())
    }

    pub fn has_profile(&self, service: &str) -> bool {
        let profiles = self
            .service(service)
            .and_then(|service| service.get("profiles"));
        profiles
            .and_then(Value::as_array)
            .is_some_and(|all| !all.is_empty())
    }

    /// Whether the file asks for no container at all.
    pub fn is_scaled_away(&self, service: &str) -> bool {
        self.service(service).is_some_and(|service| {
            service.get("scale").and_then(Value::as_u64) == Some(0)
                || service.pointer("/deploy/replicas").and_then(Value::as_u64) == Some(0)
        })
    }

    /// These services and all that Compose starts for them.
    pub fn with_dependencies(&self, services: Vec<String>) -> Vec<String> {
        let mut all = services;
        let mut next = 0;
        while let Some(service) = all.get(next).cloned() {
            next += 1;
            let needed = self
                .service(&service)
                .and_then(|service| service.get("depends_on"));
            for (name, how) in needed.and_then(Value::as_object).into_iter().flatten() {
                let is_optional = how.get("required") == Some(&Value::Bool(false));
                let is_off = is_optional && self.has_profile(name);
                if !is_off && !all.contains(name) {
                    all.push(name.clone());
                }
            }
            let joined = ["network_mode", "pid", "ipc"]
                .into_iter()
                .filter_map(|key| {
                    self.service(&service)?
                        .get(key)?
                        .as_str()?
                        .strip_prefix("service:")
                });
            for name in joined {
                if !all.iter().any(|one| one == name) {
                    all.push(name.to_owned());
                }
            }
        }
        all
    }

    /// Every volume and folder that a service mounts, and whether it can write.
    pub fn places(&self, service: &str) -> Vec<(Place, bool)> {
        let mounts = self
            .service(service)
            .and_then(|service| service.get("volumes"));
        let mounts = mounts.and_then(Value::as_array).into_iter().flatten();
        let text =
            |mount: &Value, key: &str| mount.get(key).and_then(Value::as_str).map(str::to_owned);
        mounts
            .filter_map(|mount| {
                let source = text(mount, "source")?;
                let place = match text(mount, "type")?.as_str() {
                    "volume" => Place::Volume(self.volume_name(&source)),
                    "bind" => Place::Path(source),
                    _ => return None,
                };
                Some((place, mount.get("read_only") != Some(&Value::Bool(true))))
            })
            .collect()
    }

    /// The name in Docker of a volume in a Compose file.
    pub fn volume_name(&self, key: &str) -> String {
        let volume = self.0.get("volumes").and_then(|all| all.get(key));
        let name = volume
            .and_then(|volume| volume.get("name"))
            .and_then(Value::as_str);
        name.unwrap_or(key).to_owned()
    }

    /// The same model with other images.
    #[must_use]
    pub fn with_images(&self, images: &BTreeMap<String, String>) -> Self {
        let mut model = self.clone();
        for (service, image) in images {
            if let Some(service) = model
                .0
                .pointer_mut(&format!("/services/{}", pointer(service)))
            {
                service["image"] = Value::String(image.clone());
            }
        }
        model
    }

    /// Every value that may be a secret: the environment and written contents.
    pub fn values(&self) -> Vec<&str> {
        let environments = self
            .services()
            .filter_map(|(_, service)| service.get("environment"));
        let mut values: Vec<_> = environments
            .filter_map(Value::as_object)
            .flat_map(Map::values)
            .filter_map(Value::as_str)
            .collect();
        for kind in ["configs", "secrets"] {
            let all = self.0.get(kind).and_then(Value::as_object);
            let contents = all.into_iter().flat_map(Map::values);
            values.extend(contents.filter_map(|item| item.get("content")?.as_str()));
        }
        values
    }
}

fn pointer(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// A Compose file that only sets images.
pub fn image_file(images: &BTreeMap<String, String>) -> String {
    let services: Map<_, _> = images
        .iter()
        .map(|(service, image)| (service.clone(), serde_json::json!({ "image": image })))
        .collect();
    serde_json::json!({ "services": services }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn knows_what_starts_and_what_it_can_write_to() {
        let model = Model(json!({
            "services": {
                "web": {
                    "depends_on": {
                        "db": {"required": true},
                        "extra": {"required": false},
                        "cache": {"required": false}
                    },
                    "network_mode": "service:vpn"
                },
                "db": {"volumes": [
                    {"type": "volume", "source": "data", "target": "/data"},
                    {"type": "bind", "source": "/srv/conf", "target": "/conf", "read_only": true},
                    {"type": "volume", "target": "/anonymous"},
                    {"type": "tmpfs", "target": "/tmp"}
                ]},
                "extra": {"profiles": ["extra"]}, "cache": {}, "vpn": {}, "other": {"scale": 0}
            },
            "volumes": {"data": {"name": "shop_data"}}
        }));
        let all = model.with_dependencies(vec!["web".into()]);
        assert_eq!(all, ["web", "cache", "db", "vpn"]);
        assert_eq!(
            model.places("db"),
            [
                (Place::Volume("shop_data".into()), true),
                (Place::Path("/srv/conf".into()), false)
            ]
        );
        assert!(model.is_scaled_away("other") && !model.is_scaled_away("db"));
    }

    #[test]
    fn a_distributor_does_not_make_another_version() {
        for version in [
            "2.29.7-desktop.1",
            "v2.29.7",
            "2.29.7+ds1-0ubuntu1\n",
            "2.29.7",
        ] {
            assert_eq!(plain_version(version), "2.29.7");
        }
    }
}
