//! Applications of our own, in the real Docker of this machine.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;

use tempfile::TempDir;

const IMAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/cli/image");
pub(crate) const REPOSITORY: &str = "volumeback-test/app";
/// A value of the environment that must never show up in any output.
pub(crate) const SECRET: &str = "s3cr3t-m4rk3r";

/// Whether there is a Docker to test with. In CI on Linux there has to be one.
pub(crate) fn has_docker() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let is_there = Command::new("docker")
            .args(["version", "--format", "{{.Server.Os}}"])
            .output()
            .is_ok_and(|output| output.status.success() && output.stdout.starts_with(b"linux"));
        let is_needed = std::env::var_os("CI").is_some() && cfg!(target_os = "linux");
        assert!(is_there || !is_needed, "these tests need Docker");
        if is_there {
            ["alpine:3.22", "debian:trixie-slim", "registry:2"]
                .into_iter()
                .for_each(fetch);
            build_images();
        }
        is_there
    })
}

/// Fetches an image once, so that no test depends on a registry later on. A
/// registry that is busy is asked again.
fn fetch(image: &str) {
    const ATTEMPTS: usize = 6;
    let is_there = |arguments: &[&str]| {
        let output = Command::new("docker")
            .args(arguments)
            .output()
            .expect("docker runs");
        output.status.success()
    };
    for _ in 0..ATTEMPTS {
        if is_there(&["image", "inspect", image]) || is_there(&["pull", "--quiet", image]) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_secs(10));
    }
    panic!("{image} cannot be fetched");
}

/// Version 1 is what runs, 2 migrates the data, and 3 migrates it and fails.
fn build_images() {
    for (version, broken) in [("1", ""), ("2", ""), ("3", "yes")] {
        let (version, broken) = (format!("VERSION={version}"), format!("BROKEN={broken}"));
        let tag = format!("{REPOSITORY}:{}", version.trim_start_matches("VERSION="));
        docker(&[
            "build",
            "--quiet",
            "--build-arg",
            &version,
            "--build-arg",
            &broken,
            "--tag",
            &tag,
            IMAGE,
        ]);
    }
}

pub(crate) fn docker(arguments: &[&str]) -> String {
    let output = Command::new("docker")
        .args(arguments)
        .output()
        .expect("docker runs");
    assert!(
        output.status.success(),
        "docker {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) code: Option<i32>,
    pub(crate) out: String,
    pub(crate) err: String,
}

impl Answer {
    pub(crate) fn of(output: &Output) -> Self {
        let answer = Self {
            code: output.status.code(),
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        assert!(
            !answer.out.contains(SECRET) && !answer.err.contains(SECRET),
            "{answer:?}"
        );
        answer
    }

    /// The commands that a message tells the user to run.
    pub(crate) fn advice(&self) -> Option<Vec<String>> {
        let text = format!("{}\n{}", self.err, self.out);
        let (_, command) = text
            .lines()
            .rev()
            .find_map(|line| line.rsplit_once(": volumeback "))?;
        Some(command.split_whitespace().map(str::to_owned).collect())
    }
}

/// One Compose project with a state directory of its own.
#[derive(Debug)]
pub(crate) struct Lab {
    pub(crate) name: String,
    pub(crate) directory: TempDir,
}

impl Lab {
    /// Starts version 1 with a volume, and waits until it is healthy.
    pub(crate) fn start(name: &str) -> Self {
        let lab = Self::new(name);
        lab.compose_file(&Lab::plain("1"));
        lab.up();
        lab
    }

    pub(crate) fn new(name: &str) -> Self {
        let name = format!("volumeback-test-{name}-{}", std::process::id());
        let directory = TempDir::new().expect("a temporary directory");
        fs::create_dir(directory.path().join("shim")).expect("a directory for the shim");
        Self { name, directory }
    }

    pub(crate) fn plain(version: &str) -> String {
        format!(
            "services:\n  web:\n    image: {REPOSITORY}:{version}\n    cpus: 1\n    mem_limit: 256m\n    pids_limit: 200\n    environment:\n      SECRET: {SECRET}\n    \
             volumes: [data:/data]\n    restart: unless-stopped\nvolumes:\n  data: {{}}\n"
        )
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    pub(crate) fn compose_file(&self, text: &str) {
        fs::write(self.path("compose.yaml"), text).expect("the Compose file");
    }

    pub(crate) fn compose(&self, arguments: &[&str]) -> Output {
        Command::new("docker")
            .args(["compose", "--project-name", &self.name])
            .args(arguments)
            .current_dir(self.directory.path())
            .output()
            .expect("docker compose runs")
    }

    pub(crate) fn up(&self) {
        let output = self.compose(&["up", "--detach", "--wait"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    pub(crate) fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_volumeback"));
        command
            .args(arguments)
            .current_dir(self.directory.path())
            .env("XDG_STATE_HOME", self.path("state"))
            .stdin(Stdio::null());
        command
    }

    pub(crate) fn run(&self, arguments: &[&str]) -> Answer {
        Answer::of(&self.command(arguments).output().expect("volumeback runs"))
    }

    /// Runs with a docker in between that kills, fails or dies at a call.
    pub(crate) fn run_shimmed(&self, arguments: &[&str], fault: Option<(&str, &str)>) -> Answer {
        let mut command = self.shimmed(arguments);
        command.envs(fault);
        Answer::of(&command.output().expect("volumeback runs"))
    }

    pub(crate) fn shimmed(&self, arguments: &[&str]) -> Command {
        let shim = self.path("shim");
        // The first of many calls starts to count again.
        let _ = fs::remove_file(shim.join("count"));
        let _ = fs::remove_file(shim.join("calls"));
        let path = std::env::var("PATH").expect("a PATH");
        let real = std::env::split_paths(&path)
            .map(|folder| folder.join("docker"))
            .find(|file| file.is_file())
            .expect("docker is on the PATH");
        let mut command = self.command(arguments);
        command
            .env("PATH", format!("{IMAGE}:{path}"))
            .env("REAL_DOCKER", real)
            .env("SHIM", &shim);
        command
    }

    /// The docker commands of the last shimmed run.
    pub(crate) fn calls(&self) -> Vec<String> {
        let text = fs::read_to_string(self.path("shim/calls")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    pub(crate) fn update(&self, more: &[&str]) -> Answer {
        self.run(&self.fast("update", more))
    }

    /// A command that does not wait longer than a test needs.
    pub(crate) fn fast<'a>(&'a self, command: &'a str, more: &[&'a str]) -> Vec<&'a str> {
        let mut arguments = vec![command, self.name.as_str(), "--no-pull", "--settle", "1s"];
        if !more.contains(&"--timeout") {
            arguments.extend(["--timeout", "30s"]);
        }
        arguments.extend(more);
        arguments
    }

    pub(crate) fn fast_back(&self) -> Vec<&str> {
        vec![
            "back",
            &self.name,
            "--yes",
            "--settle",
            "1s",
            "--timeout",
            "30s",
        ]
    }

    /// Everything about the content of a volume that has to come back.
    pub(crate) fn fingerprint(&self, volume: &str) -> String {
        fingerprint(&format!(
            "type=volume,source={}_{volume},target=/x,readonly",
            self.name
        ))
    }

    pub(crate) fn folder(&self, name: &str) -> String {
        fingerprint(&format!(
            "type=bind,source={},target=/x,readonly",
            self.path(name).display()
        ))
    }

    /// An image for the copying container in which some programs misbehave.
    pub(crate) fn helper_image(&self, name: &str, lines: &str) -> String {
        let image = format!("volumeback-test/{name}:{}", self.name);
        let folder = self.path(name);
        fs::create_dir(&folder).expect("a folder");
        let text = format!(
            "FROM debian:trixie-slim\nLABEL volumeback.app={}\n{lines}\n",
            self.name
        );
        write(&folder.join("Dockerfile"), &text);
        docker(&[
            "build",
            "--quiet",
            "--tag",
            &image,
            &folder.display().to_string(),
        ]);
        image
    }

    pub(crate) fn schema(&self) -> String {
        let mount = format!("type=volume,source={}_data,target=/x,readonly", self.name);
        let run = [
            "run",
            "--rm",
            "--network",
            "none",
            "--mount",
            &mount,
            "alpine:3.22",
        ];
        docker(&[&run[..], &["cat", "/x/schema"]].concat())
            .trim()
            .to_owned()
    }

    pub(crate) fn inspect(&self, service: &str, format: &str) -> String {
        docker(&[
            "inspect",
            "--format",
            format,
            &format!("{}-{service}-1", self.name),
        ])
        .trim()
        .to_owned()
    }

    pub(crate) fn image(&self) -> String {
        self.inspect("web", "{{.Image}}")
    }

    pub(crate) fn is_healthy(&self) -> bool {
        self.inspect("web", "{{.State.Health.Status}}") == "healthy"
    }

    /// Everything in Docker that volumeback made for this application.
    pub(crate) fn leftovers(&self) -> Vec<String> {
        let label = format!("label=volumeback.app={}", self.name);
        let containers = docker(&["ps", "--all", "--filter", &label, "--format", "{{.Names}}"]);
        let volumes = docker(&["volume", "ls", "--filter", &label, "--format", "{{.Name}}"]);
        let images = docker(&["image", "ls", "--format", "{{.Repository}}:{{.Tag}}"]);
        let images = images
            .lines()
            .filter(|image| image.starts_with("volumeback/") && image.contains(&self.name));
        let project = format!(
            "label=com.docker.compose.project=volumeback-try-{}",
            self.name
        );
        let networks = docker(&[
            "network",
            "ls",
            "--filter",
            &project,
            "--format",
            "{{.Name}}",
        ]);
        let all = containers
            .lines()
            .chain(volumes.lines())
            .chain(images)
            .chain(networks.lines());
        all.map(str::to_owned).collect()
    }
}

pub(crate) fn image_id(version: &str) -> String {
    docker(&[
        "image",
        "inspect",
        "--format",
        "{{.Id}}",
        &format!("{REPOSITORY}:{version}"),
    ])
    .trim()
    .to_owned()
}

/// Names, kinds, modes, owners, sizes, times, links and content, by other means
/// than volumeback uses.
pub(crate) fn fingerprint(mount: &str) -> String {
    const SCRIPT: &str = r#"cd /x && find . | sort | while IFS= read -r name; do
      [ -S "$name" ] && continue
      if [ -L "$name" ]; then stat -c '%n link %u %g' "$name"; readlink "$name"; continue; fi
      stat -c '%n %F %a %u %g %s %Y %h' "$name" | sed 's/ directory \(.*\) [0-9]* \([0-9]*\) [0-9]*$/ directory \1 \2/'
      [ -p "$name" ] && continue
      [ -f "$name" ] && md5sum < "$name"
      getfacl -n -p "$name" 2> /dev/null
      getfattr -d -m user "$name" 2> /dev/null
    done
    true"#;
    let image = format!("{REPOSITORY}:1");
    let run = [
        "run",
        "--rm",
        "--network",
        "none",
        "--mount",
        mount,
        &image,
        "sh",
        "-c",
        SCRIPT,
    ];
    docker(&run)
}

impl Drop for Lab {
    fn drop(&mut self) {
        let quietly = |arguments: &[&str]| {
            let _ = Command::new("docker").args(arguments).output();
        };
        let label = format!("label=volumeback.app={}", self.name);
        let list = |arguments: &[&str]| -> Vec<String> {
            let output = Command::new("docker").args(arguments).output();
            let text = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
            text.unwrap_or_default()
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        };
        for id in list(&["ps", "--all", "--quiet", "--filter", &label]) {
            quietly(&["rm", "--force", "--volumes", &id]);
        }
        let _ = self.compose(&[
            "--profile",
            "*",
            "down",
            "--volumes",
            "--remove-orphans",
            "--timeout",
            "2",
        ]);
        quietly(&[
            "compose",
            "--project-name",
            &format!("volumeback-try-{}", self.name),
            "down",
            "--volumes",
        ]);
        for volume in list(&["volume", "ls", "--quiet", "--filter", &label]) {
            quietly(&["volume", "rm", &volume]);
        }
        let images = list(&["image", "ls", "--format", "{{.Repository}}:{{.Tag}}"]);
        for image in images
            .iter()
            .filter(|image| image.starts_with("volumeback") && image.contains(&self.name))
        {
            quietly(&["image", "rm", image]);
        }
    }
}

pub(crate) fn write(path: &Path, text: &str) {
    fs::write(path, text).expect("a file");
}
