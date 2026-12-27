use crate::lab::{Lab, docker, has_docker, image_id};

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
    let kept = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(kept.code, Some(1), "{kept:?}");
    let advice = kept.advice().expect("a command");
    assert!(advice.contains(&"--discard".to_owned()), "{kept:?}");
    std::fs::remove_file(lab.path("compose.yaml")).unwrap();
    let answer = lab.run(&advice.iter().map(String::as_str).collect::<Vec<_>>());
    lab.compose_file(&Lab::plain("1"));
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.err.contains("cannot be read any more"), "{answer:?}");
    assert_eq!(lab.fingerprint("data"), before);
    assert!(lab.is_healthy());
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
        kept.out.contains("but the one that going back needs"),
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
}
