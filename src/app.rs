//! What Docker knows about an application: its containers and what they mount.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::docker::Docker;
use crate::problem::{Outcome, refused};

pub const PROJECT: &str = "com.docker.compose.project";
const SERVICE: &str = "com.docker.compose.service";
const NUMBER: &str = "com.docker.compose.container-number";
const ONE_OFF: &str = "com.docker.compose.oneoff";
pub const HASH: &str = "com.docker.compose.config-hash";
pub const VERSION: &str = "com.docker.compose.version";
pub const FILES: &str = "com.docker.compose.project.config_files";
pub const DIRECTORY: &str = "com.docker.compose.project.working_dir";
pub const ENV_FILES: &str = "com.docker.compose.project.environment_file";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Container {
    pub id: String,
    pub name: String,
    /// The identity of the image, not its name.
    pub image: String,
    #[serde(default)]
    pub restart_count: u64,
    pub state: State,
    pub config: Config,
    pub host_config: HostConfig,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub network_settings: NetworkSettings,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct NetworkSettings {
    pub networks: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct State {
    pub status: String,
    #[serde(default)]
    pub exit_code: i64,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub health: Option<Health>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Health {
    pub status: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Config {
    pub image: String,
    pub env: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub entrypoint: Option<Vec<String>>,
    pub labels: Option<BTreeMap<String, String>>,
    pub healthcheck: Option<Healthcheck>,
}

/// Times are in nanoseconds. Zero means the default of Docker.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Healthcheck {
    pub test: Option<Vec<String>>,
    pub interval: u64,
    pub timeout: u64,
    pub start_period: u64,
    pub retries: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct HostConfig {
    pub restart_policy: RestartPolicy,
    pub port_bindings: Option<BTreeMap<String, Option<Vec<Binding>>>>,
    pub network_mode: String,
    pub pid_mode: String,
    pub ipc_mode: String,
    #[serde(rename = "UTSMode")]
    pub uts_mode: String,
    pub userns_mode: String,
    pub cgroupns_mode: String,
    pub privileged: bool,
    pub cap_add: Option<Vec<String>>,
    pub security_opt: Option<Vec<String>>,
    pub extra_hosts: Option<Vec<String>>,
    pub links: Option<Vec<String>>,
    pub volumes_from: Option<Vec<String>>,
    pub devices: Option<Vec<serde_json::Value>>,
    pub device_requests: Option<Vec<serde_json::Value>>,
    pub sysctls: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RestartPolicy {
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Binding {
    pub host_port: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Mount {
    #[serde(rename = "Type")]
    pub kind: String,
    pub name: String,
    pub source: String,
    pub destination: String,
    #[serde(rename = "RW")]
    pub is_writable: bool,
}

/// Where data lives outside the containers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Volume(String),
    /// A path on the machine that runs Docker.
    Path(String),
}

impl Place {
    pub fn name(&self) -> &str {
        match self {
            Self::Volume(name) | Self::Path(name) => name,
        }
    }
}

impl Mount {
    /// The place behind a mount, for the kinds that outlive a container.
    pub fn place(&self) -> Option<Place> {
        match self.kind.as_str() {
            "volume" => Some(Place::Volume(self.name.clone())),
            "bind" => Some(Place::Path(self.source.clone())),
            _ => None,
        }
    }
}

impl Container {
    fn label(&self, name: &str) -> &str {
        let labels = self.config.labels.as_ref();
        labels
            .and_then(|all| all.get(name))
            .map_or("", |value| value)
    }

    pub fn service(&self) -> &str {
        self.label(SERVICE)
    }

    pub fn number(&self) -> &str {
        self.label(NUMBER)
    }

    pub fn short_name(&self) -> &str {
        self.name.trim_start_matches('/')
    }

    pub fn is_one_off(&self) -> bool {
        self.label(ONE_OFF).eq_ignore_ascii_case("true")
    }

    /// Whether a process of it can still write.
    pub fn is_live(&self) -> bool {
        matches!(
            self.state.status.as_str(),
            "running" | "restarting" | "paused" | "removing"
        )
    }

    /// Whether it did its work and ended, as a migration does.
    pub fn is_done(&self) -> bool {
        self.state.status == "exited"
            && self.state.exit_code == 0
            && matches!(
                self.host_config.restart_policy.name.as_str(),
                "" | "no" | "on-failure"
            )
    }

    pub fn has_health_check(&self) -> bool {
        let test = self
            .config
            .healthcheck
            .as_ref()
            .and_then(|check| check.test.as_ref());
        test.is_some_and(|test| test.first().is_some_and(|word| word != "NONE"))
    }

    pub fn health(&self) -> Option<&str> {
        let health = self
            .state
            .health
            .as_ref()
            .map(|health| health.status.as_str());
        health.filter(|status| !matches!(*status, "" | "none"))
    }

    pub fn env(&self) -> impl Iterator<Item = (&str, &str)> {
        let all = self.config.env.iter().flatten();
        all.filter_map(|entry| entry.split_once('='))
    }

    pub fn label_of(&self, name: &str) -> &str {
        self.label(name)
    }
}

/// The containers of one Compose project.
#[derive(Debug, Clone)]
pub struct App {
    pub name: String,
    pub containers: Vec<Container>,
    /// Containers of `docker compose run`.
    pub one_offs: Vec<Container>,
}

impl App {
    /// Reads the application, and has its environment kept off the screen.
    pub fn read(docker: &Docker, name: &str) -> Outcome<Self> {
        let filter = format!("label={PROJECT}={name}");
        let containers = inspect(docker, &["--filter", &filter])?;
        for (_, value) in containers.iter().flat_map(Container::env) {
            docker.talk.keep_secret(value);
        }
        let (one_offs, mut containers): (Vec<_>, Vec<_>) =
            containers.into_iter().partition(Container::is_one_off);
        containers.sort_by(|a, b| {
            let key = |c: &Container| (c.service().to_owned(), c.number().parse::<u32>().ok());
            key(a).cmp(&key(b)).then(a.name.cmp(&b.name))
        });
        Ok(Self {
            name: name.to_owned(),
            containers,
            one_offs,
        })
    }

    pub fn existing(docker: &Docker, name: &str) -> Outcome<Self> {
        let app = Self::read(docker, name)?;
        if app.containers.is_empty() {
            return Err(refused!(
                "there are no containers of an application named {name}. volumeback list shows the names"
            ));
        }
        Ok(app)
    }

    pub fn services(&self) -> BTreeSet<&str> {
        self.containers.iter().map(Container::service).collect()
    }

    /// Every place that is mounted, with the containers that mount it.
    pub fn places(&self) -> BTreeMap<Place, Vec<(&Container, &Mount)>> {
        let mut places: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for container in &self.containers {
            for mount in &container.mounts {
                if let Some(place) = mount.place() {
                    places.entry(place).or_default().push((container, mount));
                }
            }
        }
        places
    }

    pub fn is_live(&self) -> bool {
        let mut all = self.containers.iter().chain(&self.one_offs);
        all.any(Container::is_live)
    }
}

/// Every container that a filter of `docker ps` selects.
pub fn inspect(docker: &Docker, filter: &[&str]) -> Outcome<Vec<Container>> {
    let mut arguments = vec!["ps", "--all", "--quiet", "--no-trunc"];
    arguments.extend(filter);
    let output = docker.run(&arguments)?;
    let ids: Vec<_> = output.split_whitespace().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut arguments = vec!["container", "inspect"];
    arguments.extend(&ids);
    let answer = docker.ask(&arguments)?;
    let mut complaints = answer
        .complaint
        .lines()
        .filter(|line| !line.trim().is_empty());
    // A container of somebody else may be removed between the two commands.
    let is_readable = answer.is_success
        || complaints.clone().count() > 0
            && complaints.all(|line| line.to_ascii_lowercase().contains("no such container"));
    if is_readable {
        return crate::docker::parse(&arguments, &answer.output);
    }
    docker.read(&arguments)
}

pub fn has_volume(docker: &Docker, name: &str) -> Outcome<bool> {
    let names = docker.run(&["volume", "ls", "--format", "{{.Name}}"])?;
    Ok(names.lines().any(|line| line.trim() == name))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Image {
    pub id: String,
    #[serde(default)]
    pub repo_digests: Option<Vec<String>>,
    #[serde(default)]
    pub config: Option<Config>,
}

impl Image {
    /// The image behind a name, or nothing when it is not on this machine.
    pub fn find(docker: &Docker, name: &str) -> Outcome<Option<Self>> {
        let answer = docker.ask(&["image", "inspect", name])?;
        if answer.is_success {
            let all: Vec<Self> = serde_json::from_str(&answer.output)
                .map_err(|error| refused!("the image {name} cannot be read: {error}"))?;
            return Ok(all.into_iter().next());
        }
        if answer
            .complaint
            .to_ascii_lowercase()
            .contains("no such image")
        {
            return Ok(None);
        }
        Err(docker.failure(&["image", "inspect"], &answer.complaint))
    }

    pub fn env(&self, name: &str) -> Option<&str> {
        let env = self.config.as_ref()?.env.as_ref()?;
        let mut pairs = env.iter().filter_map(|entry| entry.split_once('='));
        pairs.find(|(key, _)| *key == name).map(|(_, value)| value)
    }

    /// What the maker of the image calls this version. A hint, not a fact.
    pub fn version(&self) -> Option<&str> {
        let labels = self.config.as_ref()?.labels.as_ref()?;
        let version = labels.get("org.opencontainers.image.version")?;
        Some(version.as_str()).filter(|version| !version.is_empty())
    }
}
