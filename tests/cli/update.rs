use crate::lab::{Lab, REPOSITORY, docker, fingerprint, has_docker, image_id, write};

#[test]
fn brings_in_a_version_that_works() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("good");
    lab.compose_file(&Lab::plain("2"));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(
        answer.out.contains("web on volumeback-test/app:2 (2.0)"),
        "{answer:?}"
    );
    assert!(answer.out.contains("are kept"), "{answer:?}");
    assert_eq!((lab.image(), lab.schema()), (image_id("2"), "2".into()));
    assert!(lab.is_healthy());
    assert!(
        !lab.leftovers()
            .iter()
            .any(|name| name.starts_with("volumeback-lock"))
    );

    let again = lab.update(&[]);
    assert_eq!(again.code, Some(0));
    assert!(
        again.out.contains("is up to date. Nothing was changed."),
        "{again:?}"
    );
    assert_eq!(
        lab.leftovers().len(),
        2,
        "one copy and one image of the first update"
    );
}

#[test]
fn brings_back_the_old_version_with_its_data() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("bad");
    let before = lab.fingerprint("data");
    lab.compose_file(&Lab::plain("3"));
    let answer = lab.update(&["--timeout", "6s"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("keeps ending, last with exit code 1"),
        "{answer:?}"
    );
    assert!(
        answer
            .err
            .contains(&format!("Put {REPOSITORY}:1 back there")),
        "{answer:?}"
    );
    assert!(answer.out.contains("is back on"), "{answer:?}");
    assert_eq!(lab.image(), image_id("1"));
    assert!(lab.is_healthy());
    assert_eq!(lab.fingerprint("data"), before);

    let log = answer
        .out
        .lines()
        .find_map(|line| line.strip_prefix("The last output of the new version is in "));
    let log = std::fs::read_to_string(log.expect("the path of a log")).unwrap();
    assert!(log.contains("table jobs is missing"));
}

#[test]
fn a_name_that_moved_goes_back_to_the_old_image() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("moved");
    let tag = format!("{REPOSITORY}:moving-{}", std::process::id());
    docker(&["tag", &format!("{REPOSITORY}:1"), &tag]);
    lab.compose_file(&Lab::plain(&format!("moving-{}", std::process::id())));
    lab.up();
    let before = lab.fingerprint("data");
    docker(&["tag", &format!("{REPOSITORY}:3"), &tag]);
    let answer = lab.update(&["--timeout", "6s"]);
    let named = docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    let container = lab.inspect("web", "{{.Id}}");
    lab.up();
    let same = lab.inspect("web", "{{.Id}}");
    let image = lab.image();
    let after = lab.fingerprint("data");
    docker(&["rmi", "--force", &tag]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(!answer.err.contains("Put "), "{answer:?}");
    assert_eq!(named.trim(), image_id("1"));
    assert_eq!(image, image_id("1"));
    assert_eq!(container, same, "docker compose up finds nothing to do");
    assert_eq!(after, before);
}

/// Two services, one that ends, one that never starts, and every kind of data.
fn several(version: &str) -> String {
    format!(
        r#"services:
  web:
    image: {REPOSITORY}:{version}
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
    volumes:
      - data:/data
      - "./a folder, with \"signs\":/folder"
      - ./photos:/photos
      - ./settings:/settings
      - ./compose.yaml:/compose.yaml:ro
      - /anonymous
    command: ["sh", "-c", "for f in /folder/version /anonymous/version /settings /photos/version; do [ \"$$(cat $$f)\" = {version} ] || echo {version} > $$f; done; exec sh /run.sh"]
    depends_on:
      once: {{condition: service_completed_successfully}}
  once:
    image: {REPOSITORY}:{version}
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
    command: ["true"]
  worker:
    image: {REPOSITORY}:1
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
    volumes: [work:/data]
    deploy: {{replicas: 2}}
  idle:
    image: {REPOSITORY}:1
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
    profiles: [never]
volumes: {{data: {{}}, work: {{}}}}
"#
    )
}

#[test]
fn several_services_volumes_and_folders_come_back() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("several");
    let folder = lab.path("a folder, with \"signs\"");
    std::fs::create_dir(&folder).unwrap();
    std::fs::create_dir(lab.path("photos")).unwrap();
    write(&lab.path("settings"), "old\n");
    lab.compose_file(&several("1"));
    lab.up();
    let bind = |name: &str| {
        let source = lab.path(name).display().to_string().replace('"', "\"\"");
        format!("type=bind,\"source={source}\",target=/x,readonly")
    };
    let folder = bind("a folder, with \"signs\"");
    let before = (
        lab.fingerprint("data"),
        lab.fingerprint("work"),
        fingerprint(&folder),
    );

    lab.compose_file(&several("3"));
    let refused = lab.update(&[]);
    assert_eq!(refused.code, Some(1));
    assert!(refused.err.contains("another command"), "{refused:?}");

    lab.compose_file(&several("1").replacen(":1\n", ":3\n", 1));
    let refused = lab.update(&[]);
    assert_eq!(refused.code, Some(1));
    assert!(
        refused.err.contains("only you can judge") && refused.err.contains("--copy"),
        "{refused:?}"
    );
    let copies = [
        "--copy",
        "a folder, with \"signs\"",
        "--copy",
        "settings",
        "--skip",
        "photos",
        "--timeout",
        "6s",
    ];
    let answer = lab.update(&copies);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("not copied: ") && answer.err.contains("photos"),
        "{answer:?}"
    );
    assert_eq!(
        (
            lab.fingerprint("data"),
            lab.fingerprint("work"),
            fingerprint(&folder)
        ),
        before
    );
    assert_eq!(
        std::fs::read_to_string(lab.path("settings")).unwrap(),
        "1\n"
    );
    let read = docker(&[
        "exec",
        &format!("{}-web-1", lab.name),
        "cat",
        "/anonymous/version",
    ]);
    assert_eq!(read, "1\n");
    let project = format!("label=com.docker.compose.project={}", lab.name);
    let names = docker(&["ps", "--filter", &project, "--format", "{{.Names}}"]);
    assert_eq!(names.lines().count(), 3, "{names}");
}

#[test]
fn a_command_of_the_user_can_refuse_the_new_version() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("check");
    let before = lab.fingerprint("data");
    lab.compose_file(&Lab::plain("2"));
    let answer = lab.update(&["--check", "exit 1", "--timeout", "3s"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer
            .err
            .contains("the command of --check did not succeed after 3 s"),
        "{answer:?}"
    );
    assert_eq!(lab.fingerprint("data"), before);
    let answer = lab.update(&["--check", "test -f compose.yaml", "--quiet"]);
    assert_eq!(
        (answer.code, answer.err.as_str()),
        (Some(0), ""),
        "{answer:?}"
    );
    assert_eq!(lab.schema(), "2");
}

#[test]
fn a_dry_run_changes_nothing() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("dry");
    let container = lab.inspect("web", "{{.Id}}");
    lab.compose_file(&Lab::plain("2"));
    let answer = lab.update(&["--dry-run"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(
        answer.out.contains("web: volumeback-test/app:2"),
        "{answer:?}"
    );
    assert!(
        answer.out.contains(&format!("{}_data (", lab.name)),
        "{answer:?}"
    );
    assert_eq!(lab.inspect("web", "{{.Id}}"), container);
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn says_what_it_did_not_check() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("unchecked");
    let file = |version: &str| {
        Lab::plain(version).replace("restart: unless-stopped", "healthcheck: {disable: true}")
    };
    lab.compose_file(&file("1"));
    lab.compose(&["up", "--detach"]);
    docker(&["exec", &format!("{}-web-1", lab.name), "touch", "/lost"]);
    lab.compose_file(&file("2"));
    let answer = lab.update(&["--quiet"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(
        answer
            .out
            .contains("Started, not checked, because there is no health check: web."),
        "{answer:?}"
    );
    assert!(
        answer.err.contains("outside every volume, such as /lost"),
        "{answer:?}"
    );
}

/// A registry of our own that goes with the test.
struct Registry {
    name: String,
    image: String,
}

impl Registry {
    fn start() -> Self {
        let name = format!("volumeback-test-registry-{}", std::process::id());
        let limits = ["--cpus", "1", "--memory", "256m", "--pids-limit", "200"];
        let run = [
            "run",
            "--detach",
            "--name",
            &name,
            "--publish",
            "127.0.0.1::5000",
        ];
        docker(&[&run[..], &limits, &["registry:2"]].concat());
        let address = docker(&["port", &name, "5000/tcp"]);
        let port = address.trim().rsplit(':').next().unwrap_or_default();
        let image = format!("localhost:{port}/app:latest");
        let registry = Self { name, image };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let ready = [
            "exec",
            &registry.name,
            "wget",
            "-q",
            "-O",
            "-",
            "http://127.0.0.1:5000/v2/",
        ];
        while !std::process::Command::new("docker")
            .args(ready)
            .output()
            .is_ok_and(|output| output.status.success())
        {
            assert!(
                std::time::Instant::now() < until,
                "the registry does not answer"
            );
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        registry
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let quietly = |arguments: &[&str]| {
            let _ = std::process::Command::new("docker")
                .args(arguments)
                .output();
        };
        quietly(&["rm", "--force", "--volumes", &self.name]);
        quietly(&["rmi", "--force", &self.image]);
    }
}

#[test]
fn fetches_from_a_registry() {
    if !has_docker() {
        return;
    }
    let system = docker(&["info", "--format", "{{.OperatingSystem}}"]);
    if system.trim() == "Docker Desktop" {
        println!("skipped: its Docker runs in a machine that does not reach a port of this one");
        return;
    }
    let registry = Registry::start();
    let image = registry.image.clone();
    let publish = |version: &str| {
        docker(&["tag", &format!("{REPOSITORY}:{version}"), &image]);
        docker(&["push", "--quiet", &image]);
    };
    publish("1");
    let lab = Lab::new("registry");
    lab.compose_file(&Lab::plain("1").replace(&format!("{REPOSITORY}:1"), &image));
    lab.up();
    let old = lab.image();
    publish("3");
    docker(&["tag", &format!("{REPOSITORY}:1"), &image]);
    let options = ["update", &lab.name, "--timeout", "6s", "--settle", "1s"];
    let bad = lab.run(&options);
    let after_bad = (lab.image(), lab.schema());
    publish("2");
    docker(&["tag", &format!("{REPOSITORY}:1"), &image]);
    let good = lab.run(&options);
    let schema = lab.schema();
    drop(lab);
    assert_eq!(bad.code, Some(1), "{bad:?}");
    assert_eq!(after_bad, (old, "1".into()));
    assert_eq!(good.code, Some(0), "{good:?}");
    assert_eq!(schema, "2");
}

#[test]
fn what_only_the_new_version_writes_to_comes_back() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("target");
    let volume = format!("{}-other", lab.name);
    let label = format!("volumeback.app={}", lab.name);
    docker(&["volume", "create", &volume]);
    std::fs::create_dir(lab.path("index")).unwrap();
    write(&lab.path("index/file"), "precious\n");
    let mount = format!("type=volume,source={volume},target=/x");
    let run = [
        "run",
        "--rm",
        "--label",
        &label,
        "--mount",
        &mount,
        "alpine:3.22",
        "sh",
        "-c",
    ];
    docker(&[&run[..], &["echo precious > /x/file"]].concat());
    write(&lab.path("old.yaml"), &Lab::plain("1"));
    // A service that is only reached through depends_on writes too.
    let limits = "cpus: 1\n    mem_limit: 256m\n    pids_limit: 200";
    lab.compose_file(
        &(Lab::plain("3")
            .replace("[data:/data]", "[data:/data, ./index:/index, ./new:/new]")
            .replace("    restart", "    depends_on: {filler: {condition: service_completed_successfully}}\n    restart")
            .replace(
                "volumes:\n  data: {}",
                &format!(
                    "  filler:\n    image: {REPOSITORY}:2\n    {limits}\n    profiles: [filler]\n    volumes: [other:/other, ./index:/index]\n    \
                     command: [sh, -c, echo destroyed > /other/file; echo destroyed > /index/file]\nvolumes:\n  data: {{}}\n  other: {{external: true, name: {volume}}}"
                ),
            )),
    );
    let started = lab.inspect("web", "{{.State.StartedAt}}");
    let undecided = lab.update(&["--previous", "old.yaml"]);
    let after_undecided = lab.inspect("web", "{{.State.StartedAt}}");
    let choice = [
        "--previous",
        "old.yaml",
        "--copy",
        "index",
        "--copy",
        "new",
        "--timeout",
        "6s",
    ];
    let dry = lab.update(&[&choice[..], &["--dry-run"]].concat());
    let answer = lab.update(&choice);
    let kept = docker(&[&run[..], &["cat /x/file"]].concat());
    let folder = std::fs::read_to_string(lab.path("index/file")).unwrap();
    lab.compose_file(&Lab::plain("1"));
    docker(&["volume", "rm", "--force", &volume]);

    assert_eq!(undecided.code, Some(1), "{undecided:?}");
    assert!(
        undecided.err.contains("only you can judge") && undecided.err.contains("/index"),
        "{undecided:?}"
    );
    assert_eq!(after_undecided, started);
    assert!(
        dry.out.contains(&format!("  {volume} (")) && dry.out.contains("/index ("),
        "{dry:?}"
    );
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.out.contains("is back on"), "{answer:?}");
    assert!(answer.out.contains("The copy is still there"), "{answer:?}");
    assert_eq!(
        (kept.as_str(), folder.as_str()),
        ("precious\n", "precious\n")
    );
}

#[test]
fn a_new_service_is_started_and_named() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("added");
    let limits = "cpus: 1\n    mem_limit: 256m\n    pids_limit: 200";
    let more = format!(
        "  search:\n    image: {REPOSITORY}:1\n    {limits}\n    volumes: [/data]\n  off:\n    image: {REPOSITORY}:1\n    scale: 0\n  \
         rare:\n    image: {REPOSITORY}:1\n    profiles: [rare]\nvolumes:"
    );
    lab.compose_file(&Lab::plain("2").replace("volumes:\n  data", &format!("{more}\n  data")));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.out.contains("search is new"), "{answer:?}");
    assert_eq!(lab.inspect("search", "{{.State.Status}}"), "running");
    let project = format!("label=com.docker.compose.project={}", lab.name);
    let names = docker(&[
        "ps",
        "--all",
        "--filter",
        &project,
        "--format",
        "{{.Names}}",
    ]);
    assert_eq!(names.lines().count(), 2, "{names}");
    let back = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(back.code, Some(0), "{back:?}");
    let names = docker(&[
        "ps",
        "--all",
        "--filter",
        &project,
        "--format",
        "{{.Names}}",
    ]);
    assert_eq!(names.lines().count(), 1, "{names}");
}

#[test]
fn builds_and_keeps_the_image_from_before() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("built");
    lab.compose_file(&Lab::plain("1").replace(&format!("image: {REPOSITORY}:1"), "build: ."));
    let source = |version: &str| {
        let text = format!(
            "FROM {REPOSITORY}:{version}\nLABEL volumeback.test={}\n",
            lab.name
        );
        write(&lab.path("Dockerfile"), &text);
    };
    source("1");
    lab.up();
    let before = (lab.image(), lab.fingerprint("data"));
    source("3");
    let bad = lab.update(&["--build", "--timeout", "6s"]);
    let after_bad = (lab.image(), lab.fingerprint("data"));
    source("2");
    let good = lab.update(&["--build"]);
    let schema = lab.schema();
    let cleaned = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    lab.compose(&["down", "--volumes", "--rmi", "local"]);
    assert_eq!(bad.code, Some(1), "{bad:?}");
    assert_eq!(after_bad, before, "{bad:?}");
    assert_eq!(good.code, Some(0), "{good:?}");
    assert_eq!(schema, "2");
    assert_eq!(cleaned.code, Some(0), "{cleaned:?}");
}

#[test]
fn small_things_are_said_once_and_right() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("small");
    std::fs::create_dir(lab.path("real")).unwrap();
    std::fs::create_dir(lab.path("real/folder")).unwrap();
    std::os::unix::fs::symlink(lab.path("real"), lab.path("link")).unwrap();
    let limits = "cpus: 1\n    mem_limit: 256m\n    pids_limit: 200";
    let file = |version: &str| {
        Lab::plain(version)
            .replace("[data:/data]", "[data:/data, ./link/folder:/folder]\n    configs: [note]")
            .replace(
                "volumes:\n  data: {}",
                &format!("  second:\n    image: {REPOSITORY}:{version}\n    {limits}\n    volumes: [/data]\nconfigs: {{note: {{content: text}}}}\nvolumes:\n  data: {{}}"),
            )
    };
    lab.compose_file(&file("1"));
    lab.up();
    lab.compose_file(&file("3"));
    let answer = lab
        .command(&[
            "update",
            &lab.name,
            "--no-pull",
            "--timeout",
            "6s",
            "--settle",
            "1s",
            "--copy",
            "./folder",
        ])
        .current_dir(lab.path("link"))
        .output()
        .unwrap();
    let (out, err) = (
        String::from_utf8_lossy(&answer.stdout),
        String::from_utf8_lossy(&answer.stderr),
    );
    assert_eq!(answer.status.code(), Some(1), "{out}{err}");
    assert!(
        out.contains(&format!("is back on {REPOSITORY}:1 (1.0) with the data")),
        "{out}{err}"
    );
    assert!(!err.contains("outside every volume"), "{out}{err}");
}
