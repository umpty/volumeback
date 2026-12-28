use crate::lab::{Lab, REPOSITORY, docker, has_docker, write};

#[test]
fn refuses_data_that_others_use() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("shared");
    lab.compose_file(&Lab::plain("2"));
    let mount = format!("type=volume,source={}_data,target=/x", lab.name);
    let other = format!("{}-other", lab.name);
    let begin = |mount: &str| {
        docker(&[
            "run",
            "--detach",
            "--init",
            "--name",
            &other,
            "--mount",
            mount,
            "alpine:3.22",
            "sleep",
            "600",
        ]);
    };
    begin(&mount);
    let answer = lab.update(&[]);
    docker(&["rm", "--force", &other]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer
            .err
            .contains(&format!("the container {other} is not part of")),
        "{answer:?}"
    );
    begin(&format!("{mount},readonly"));
    let answer = lab.update(&[]);
    docker(&["rm", "--force", &other]);
    assert_eq!(
        answer.code,
        Some(0),
        "who only reads is no reason to refuse: {answer:?}"
    );
}

#[test]
fn refuses_a_volume_of_another_application() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("borrowed");
    let volume = format!("{}-theirs", lab.name);
    docker(&[
        "volume",
        "create",
        "--label",
        "com.docker.compose.project=theirs",
        &volume,
    ]);
    let file = |version: &str| {
        format!(
            "services:\n  web:\n    image: {REPOSITORY}:{version}\n    cpus: 1\n    mem_limit: 256m\n    pids_limit: 200\n    volumes: [data:/data]\nvolumes:\n  data: {{external: true, name: {volume}}}\n"
        )
    };
    lab.compose_file(&file("1"));
    lab.up();
    lab.compose_file(&file("2"));
    let refused = lab.update(&[]);
    let skipped = lab.update(&["--skip", &volume]);
    lab.compose(&["down"]);
    docker(&["volume", "rm", &volume]);
    assert_eq!(refused.code, Some(1), "{refused:?}");
    assert!(
        refused.err.contains("belongs to the application theirs"),
        "{refused:?}"
    );
    assert_eq!(skipped.code, Some(0), "{skipped:?}");
    assert!(
        skipped.err.contains(&format!("not copied: {volume}")),
        "{skipped:?}"
    );
}

#[test]
fn refuses_what_it_could_not_undo() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("undo");
    let old = Lab::plain("1");
    let new = Lab::plain("2").replace("    restart", "    hostname: other\n    restart");
    lab.compose_file(&new);
    let refused = lab.update(&[]);
    assert_eq!(refused.code, Some(1), "{refused:?}");
    assert!(
        refused.err.contains("asks for more than other images"),
        "{refused:?}"
    );
    write(&lab.path("old.yaml"), &old.replace(":1\n", ":2\n"));
    assert_eq!(
        lab.update(&["--previous", "old.yaml"]).code,
        Some(0),
        "the image of the old file does not matter"
    );
    let back = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(back.code, Some(0), "{back:?}");
    assert_eq!(lab.schema(), "1");
    assert_eq!(lab.inspect("web", "{{.Config.Hostname}}").len(), 12);
}

#[test]
fn refuses_wrong_wishes() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("wishes");
    lab.compose_file(&Lab::plain("2"));
    let answer = lab.update(&["--copy", "/no/such"]);
    assert_eq!(answer.code, Some(2), "{answer:?}");
    let volume = format!("{}_data", lab.name);
    let answer = lab.update(&["--copy", &volume, "--skip", &volume]);
    assert_eq!(answer.code, Some(2), "{answer:?}");
    let answer = lab.update(&["--file", "nowhere.yaml"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.err.contains("nowhere.yaml"), "{answer:?}");
    lab.compose_file("services: [\u{1b}[31m");
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(!answer.err.contains('\u{1b}'), "{answer:?}");
    lab.compose_file(&Lab::plain("404"));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("app:404 of web is not on this machine"),
        "{answer:?}"
    );
    assert_eq!(lab.leftovers(), Vec::<String>::new());
    lab.compose(&["stop"]);
    lab.compose_file(&Lab::plain("2"));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.err.contains("does not run"), "{answer:?}");
}

#[test]
fn one_run_at_a_time() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("twice");
    lab.compose_file(&Lab::plain("2"));
    let mut first = lab
        .command(&["update", &lab.name, "--no-pull", "--quiet"])
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let second = loop {
        let answer = lab.run(&["clean", &lab.name]);
        if answer.code == Some(1) || std::time::Instant::now() > until {
            break answer;
        }
    };
    assert!(
        second.err.contains("another volumeback is working on"),
        "{second:?}"
    );
    assert!(first.wait().unwrap().success());

    // Somebody else, with a state directory of their own.
    docker(&[
        "create",
        "--name",
        &format!("volumeback-lock-{}", lab.name),
        "--label",
        "volumeback.state=/elsewhere",
        "--label",
        &format!("volumeback.app={}", lab.name),
        "alpine:3.22",
        "true",
    ]);
    lab.compose_file(&Lab::plain("1"));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("Its record is in /elsewhere"),
        "{answer:?}"
    );
}

#[test]
fn a_copy_that_lost_something_is_noticed() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("lossy");
    let before = lab.fingerprint("data");
    let image = format!("volumeback-test/lossy:{}", std::process::id());
    let folder = lab.path("lossy");
    std::fs::create_dir(&folder).unwrap();
    write(
        &folder.join("Dockerfile"),
        "FROM debian:trixie-slim\nRUN printf '#!/bin/sh\\n/bin/cp.real \"$@\"\\nrm -f /to/row7\\n' > /tmp/cp \\\n  && mv /bin/cp /bin/cp.real && mv /tmp/cp /bin/cp && chmod +x /bin/cp\n",
    );
    docker(&[
        "build",
        "--quiet",
        "--tag",
        &image,
        &folder.display().to_string(),
    ]);
    lab.compose_file(&Lab::plain("2"));
    let output = lab
        .command(&lab.fast("update", &[]))
        .env("VOLUMEBACK_IMAGE", &image)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    docker(&["rmi", "--force", &image]);
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert!(said.contains("is not equal to it"), "{said}");
    assert!(lab.is_healthy());
    assert_eq!(lab.fingerprint("data"), before);
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn nothing_inside_a_copied_folder_can_be_left_out() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("inside");
    std::fs::create_dir_all(lab.path("data/photos")).unwrap();
    let file = |version: &str| {
        Lab::plain(version).replace("[data:/data]", "[./data:/data, ./data/photos:/photos]")
    };
    lab.compose_file(&file("1"));
    lab.up();
    let started = lab.inspect("web", "{{.State.StartedAt}}");
    lab.compose_file(&file("3"));
    let answer = lab.update(&["--copy", "data", "--skip", "data/photos"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("so it cannot be left out"),
        "{answer:?}"
    );
    assert_eq!(lab.inspect("web", "{{.State.StartedAt}}"), started);
}
