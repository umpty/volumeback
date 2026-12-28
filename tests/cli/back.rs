use crate::lab::{Lab, REPOSITORY, docker, has_docker, image_id};

fn updated(name: &str) -> (Lab, String) {
    let lab = Lab::start(name);
    let before = lab.fingerprint("data");
    lab.compose_file(&Lab::plain("2"));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let write = "echo later > /data/later";
    docker(&["exec", &format!("{}-web-1", lab.name), "sh", "-c", write]);
    (lab, before)
}

#[test]
fn goes_back_and_forth_without_losing_anything() {
    if !has_docker() {
        return;
    }
    let (lab, before) = updated("forth");
    let refused = lab.run(&["back", &lab.name]);
    assert_eq!(refused.code, Some(1));
    assert!(
        refused.err.contains("Nothing was changed yet"),
        "{refused:?}"
    );
    assert_eq!((lab.schema(), lab.image()), ("2".into(), image_id("2")));

    let advice = refused.advice().expect("a command");
    assert_eq!(advice, ["back", &lab.name, "--yes"]);
    let answer = lab.run(&advice.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.fingerprint("data"), before);
    assert_eq!(lab.image(), image_id("1"));

    let line = answer
        .out
        .lines()
        .find(|line| line.contains(" is kept: "))
        .expect("the way forth");
    let forth: Vec<_> = line
        .split("volumeback ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .chain(["--yes"])
        .collect();
    let answer = lab.run(&forth);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!((lab.schema(), lab.image()), ("2".into(), image_id("2")));
    let later = docker(&["exec", &format!("{}-web-1", lab.name), "cat", "/data/later"]);
    assert_eq!(later, "later\n");

    let listed = lab.run(&["list", &lab.name]);
    assert!(
        listed
            .out
            .contains(": volumeback-test/app:1, went back to it"),
        "{listed:?}"
    );
    assert!(
        listed
            .out
            .contains(": volumeback-test/app:2, went back to it"),
        "{listed:?}"
    );
    assert!(
        listed
            .out
            .contains(": volumeback-test/app:1, before going back"),
        "{listed:?}"
    );
    let overview = lab.run(&["list"]);
    let line = overview
        .out
        .lines()
        .find(|line| line.starts_with(&lab.name))
        .expect("a line");
    assert!(line.contains("3 copies, "), "{line}");
    let elsewhere = lab
        .command(&["list"])
        .env("XDG_STATE_HOME", lab.path("other"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&elsewhere.stderr).into_owned();
    assert!(
        said.contains("whose record is gone: ") && said.contains(&lab.name),
        "{said}"
    );
}

#[test]
fn goes_back_after_everything_was_taken_down() {
    if !has_docker() {
        return;
    }
    let (lab, before) = updated("down");
    lab.compose(&["down", "--volumes"]);
    std::fs::remove_file(lab.path("compose.yaml")).unwrap();
    let answer = lab.run(&["back", &lab.name, "--yes"]);
    lab.compose_file(&Lab::plain("1"));
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.err.contains("cannot be read any more"), "{answer:?}");
    assert_eq!(lab.fingerprint("data"), before);
    assert!(lab.is_healthy());
}

/// What is said to be kept of the present data, and whether it is.
fn assert_kept(answer: &crate::lab::Answer) {
    let line = answer
        .out
        .lines()
        .find(|line| line.starts_with("The data that was there until"));
    let line = line.unwrap_or_else(|| panic!("{answer:?}"));
    let volume = line
        .split(" is kept in ")
        .nth(1)
        .unwrap()
        .split(' ')
        .next()
        .unwrap();
    let mount = format!("type=volume,source={volume},target=/x,readonly");
    let run = ["run", "--rm", "--mount", &mount, "alpine:3.22"];
    let read = docker(&[&run[..], &["cat", "/x/later", "/x/schema"]].concat());
    assert_eq!(read, "later\n2\n");
}

#[test]
fn keeps_the_present_data_without_containers() {
    if !has_docker() {
        return;
    }
    let (lab, before) = updated("bare");
    lab.compose(&["down"]);
    let answer = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_kept(&answer);
    assert_eq!(
        (lab.fingerprint("data"), lab.image()),
        (before, image_id("1"))
    );
}

#[test]
fn keeps_the_present_data_when_the_file_was_edited() {
    if !has_docker() {
        return;
    }
    let (lab, before) = updated("edited");
    lab.compose_file(&Lab::plain("2").replace("    restart", "    hostname: other\n    restart"));
    let answer = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_kept(&answer);
    assert_eq!(
        (lab.fingerprint("data"), lab.image()),
        (before, image_id("1"))
    );

    let listed = lab.run(&["list", &lab.name, "--json"]);
    let value: serde_json::Value = serde_json::from_str(&listed.out).unwrap();
    let aside = value["copies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|copy| copy["reason"] == "back");
    let id = aside.unwrap()["id"].as_str().unwrap();
    let there = lab.run(&["back", &lab.name, "--to", id, "--yes"]);
    assert_eq!(there.code, Some(1), "{there:?}");
    assert!(there.err.contains("only the data is kept"), "{there:?}");

    let cleaned = lab.run(&["clean", &lab.name, "--yes"]);
    assert_eq!(cleaned.code, Some(0), "{cleaned:?}");
    assert_kept(&answer);
    let cleaned = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    assert_eq!(cleaned.code, Some(0), "{cleaned:?}");
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn cleans_beside_a_stopped_container_of_the_old_image() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("stopped");
    let tag = format!("{REPOSITORY}:only-{}", std::process::id());
    let text = format!("FROM {REPOSITORY}:1\nLABEL volumeback.test={}\n", lab.name);
    std::fs::write(lab.path("Dockerfile"), text).unwrap();
    let folder = lab.directory.path().display().to_string();
    docker(&["build", "--quiet", "--tag", &tag, &folder]);
    lab.compose_file(&Lab::plain(&format!("only-{}", std::process::id())));
    lab.up();
    lab.compose(&["run", "--no-deps", "web", "true"]);
    lab.compose_file(&Lab::plain("2"));
    let updated = lab.update(&[]);
    docker(&["rmi", &tag]);
    let answer = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    let again = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    assert_eq!(updated.code, Some(0), "{updated:?}");
    assert_eq!(
        (answer.code, again.code),
        (Some(0), Some(0)),
        "{answer:?} {again:?}"
    );
    assert!(again.out.contains("There are no copies"), "{again:?}");
}

#[test]
fn a_volume_of_somebody_else_is_never_removed() {
    if !has_docker() {
        return;
    }
    let (lab, _) = updated("foreign");
    let label = format!("label=volumeback.app={}", lab.name);
    let volume = docker(&["volume", "ls", "--quiet", "--filter", &label])
        .trim()
        .to_owned();
    docker(&["volume", "rm", &volume]);
    docker(&["volume", "create", &volume]);
    let answer = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    let left = docker(&[
        "volume",
        "ls",
        "--quiet",
        "--filter",
        &format!("name={volume}"),
    ]);
    docker(&["volume", "rm", "--force", &volume]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer
            .err
            .contains("was not made by volumeback, so it stays"),
        "{answer:?}"
    );
    assert_eq!(left.trim(), volume);
}

#[test]
fn refuses_a_copy_that_changed_or_is_gone() {
    if !has_docker() {
        return;
    }
    let (lab, _) = updated("copy");
    let label = format!("label=volumeback.app={}", lab.name);
    let volume = docker(&["volume", "ls", "--quiet", "--filter", &label]);
    let mount = format!("type=volume,source={},target=/x", volume.trim());
    docker(&[
        "run",
        "--rm",
        "--mount",
        &mount,
        "alpine:3.22",
        "sh",
        "-c",
        "echo x >> /x/row7",
    ]);
    let answer = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("is not what it was when it was made"),
        "{answer:?}"
    );
    docker(&["volume", "rm", volume.trim()]);
    let answer = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.err.contains("is gone"), "{answer:?}");
    assert_eq!((lab.schema(), lab.image()), ("2".into(), image_id("2")));
    assert_eq!(
        docker(&["volume", "ls", "--quiet", "--filter", &label]),
        "",
        "it makes no empty copy"
    );
}

#[test]
fn cleans_up_only_what_is_its_own() {
    if !has_docker() {
        return;
    }
    let (lab, _) = updated("clean");
    let kept = lab.run(&["clean", &lab.name]);
    assert_eq!(kept.code, Some(0));
    assert!(
        kept.out
            .contains("but those that going back and coming here again need"),
        "{kept:?}"
    );
    let asked = lab.run(&["clean", &lab.name, "--all"]);
    assert_eq!(asked.code, Some(1));
    assert_eq!(
        lab.run(&["clean", &lab.name, "--all", "--dry-run"]).code,
        Some(0)
    );
    assert_eq!(lab.leftovers().len(), 2);
    let advice = asked.advice().expect("a command");
    let answer = lab.run(&advice.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.leftovers(), Vec::<String>::new());
    assert_eq!((lab.schema(), lab.image()), ("2".into(), image_id("2")));
    assert!(
        !image_id("1").is_empty(),
        "an image with another name stays"
    );
    let none = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(none.code, Some(1));
    assert!(none.err.contains("no update"), "{none:?}");
}

#[test]
fn a_damaged_copy_never_replaces_the_data() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("damaged");
    lab.compose_file(&Lab::plain("3"));
    let label = format!("label=volumeback.app={}", lab.name);
    // The new version has failed by the time that its output is saved.
    let damage = format!(
        "for copy in $(\"$REAL_DOCKER\" volume ls -q --filter {label}); do \
         \"$REAL_DOCKER\" run --rm -v \"$copy:/x\" alpine:3.22 rm -f /x/row7; done"
    );
    let output = lab
        .shimmed(&lab.fast("update", &["--timeout", "6s"]))
        .env("RUN_BEFORE", "container logs")
        .env("RUN", damage)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(3), "{said}");
    assert!(
        said.contains("is not what it was when it was made, so it is not used"),
        "{said}"
    );
    assert_eq!(
        lab.schema(),
        "3",
        "the data is still there, as the new version left it"
    );

    // Nothing can finish this run, so there is a way to end it.
    let asked = lab.run(&["close", &lab.name]);
    assert_eq!(asked.code, Some(1), "{asked:?}");
    let advice = asked.advice().expect("a command");
    assert_eq!(advice, ["close", &lab.name, "--yes"]);
    let closed = lab.run(&advice.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(closed.code, Some(0), "{closed:?}");
    assert_eq!(lab.schema(), "3");
    let listed = lab.run(&["list", &lab.name]);
    assert!(!listed.out.contains("interrupted"), "{listed:?}");
    assert_eq!(
        lab.run(&["clean", &lab.name, "--all", "--yes"]).code,
        Some(0)
    );
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn an_update_can_follow_a_back_that_kept_only_the_data() {
    if !has_docker() {
        return;
    }
    let (lab, _) = updated("again");
    lab.compose_file(&Lab::plain("2").replace("    restart", "    hostname: other\n    restart"));
    let back = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(back.code, Some(0), "{back:?}");
    lab.compose_file(&Lab::plain("2"));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.image(), image_id("2"));
}
