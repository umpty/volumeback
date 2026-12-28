//! Stops a run at every docker command it gives, and lets the next one finish.

use crate::lab::{Answer, Lab, docker, has_docker, image_id};

/// Long enough for version 2 on a slow machine, and what version 3 costs.
const LIMIT: &str = "6s";

/// Every how many docker commands a run is interrupted. 1 in the full proof,
/// which is too much for a machine that somebody works on.
fn stride() -> usize {
    let asked = std::env::var("VOLUMEBACK_STRIDE")
        .ok()
        .and_then(|text| text.parse().ok());
    asked.unwrap_or(if std::env::var_os("CI").is_some() {
        9
    } else {
        40
    })
}

fn as_words(words: &[String]) -> Vec<&str> {
    words.iter().map(String::as_str).collect()
}

/// Runs what the messages say until one succeeds, as a user would.
fn recover(lab: &Lab, first: &Answer) -> Vec<Answer> {
    let mut next = vec!["back".to_owned(), lab.name.clone()];
    if first.code == Some(3) {
        next = first
            .advice()
            .unwrap_or_else(|| panic!("no advice in {first:?}"));
    }
    let mut answers = Vec::new();
    for _ in 0..4 {
        next.extend(["--settle", "1s", "--timeout", "30s"].map(str::to_owned));
        let answer = lab.run(&as_words(&next));
        let advice = answer.advice();
        let is_done = answer.code == Some(0) || answer.err.contains("no update");
        answers.push(answer);
        match advice {
            Some(advice) if !is_done => next = advice,
            _ => break,
        }
    }
    answers
}

/// The application is complete in one of the two versions.
fn assert_whole(lab: &Lab, before: &str, story: &dyn std::fmt::Debug) {
    let image = lab.image();
    assert!(lab.is_healthy(), "{story:#?}");
    if image == image_id("1") {
        assert_eq!(lab.fingerprint("data"), before, "{story:#?}");
    } else {
        assert_eq!(
            (image, lab.schema()),
            (image_id("2"), "2".into()),
            "{story:#?}"
        );
    }
    let busy: Vec<_> = lab
        .leftovers()
        .into_iter()
        .filter(|name| !name.starts_with("volumeback/kept:") && !name.ends_with("-0"))
        .collect();
    assert_eq!(busy, Vec::<String>::new(), "{story:#?}");
}

fn sweep(name: &str, version: &str, fault: &str) {
    if !has_docker() {
        return;
    }
    let lab = Lab::start(name);
    let before = lab.fingerprint("data");
    let arguments = lab.fast("update", &["--timeout", LIMIT]);
    lab.compose_file(&Lab::plain(version));
    let whole = lab.run_shimmed(&arguments, None);
    assert_eq!(whole.code, Some(i32::from(version != "2")), "{whole:?}");
    let calls = lab.calls();
    drop(lab);
    let offset = name.len() % stride();
    for at in (1 + offset..=calls.len()).step_by(stride()) {
        let lab = Lab::start(name);
        // Random content differs in every new application.
        let before = if lab.fingerprint("data") == before {
            before.clone()
        } else {
            lab.fingerprint("data")
        };
        let arguments = lab.fast("update", &["--timeout", LIMIT]);
        lab.compose_file(&Lab::plain(version));
        let hit = lab.run_shimmed(&arguments, Some((fault, &at.to_string())));
        let call = lab.calls().get(at - 1).cloned();
        let answers = if hit.code == Some(0) || is_settled(&lab, &hit) {
            Vec::new()
        } else {
            recover(&lab, &hit)
        };
        let story = (fault, at, call, &hit, &answers);
        if hit.code == Some(1) {
            assert!(
                answers.is_empty(),
                "exit code 1 says that all is well: {story:#?}"
            );
        }
        if let Some(last) = answers.last() {
            assert!(
                last.code == Some(0) || last.err.contains("no update"),
                "{story:#?}"
            );
        }
        if hit.code.is_none() || hit.err.contains("The next volumeback command") {
            lab.run(&["back", &lab.name]);
        }
        assert_whole(&lab, &before, &story);
    }
}

/// Whether the run itself says that the application is as it was.
fn is_settled(lab: &Lab, answer: &Answer) -> bool {
    let list = lab.run(&["list", &lab.name]);
    matches!(answer.code, Some(1 | 143)) && !list.out.contains("interrupted")
}

#[test]
fn killed_before_a_command_of_a_good_update() {
    sweep("kb2", "2", "KILL_BEFORE");
}

#[test]
fn killed_after_a_command_of_a_good_update() {
    sweep("kaf2", "2", "KILL_AFTER");
}

#[test]
fn killed_before_a_command_of_a_bad_update() {
    sweep("kbef3", "3", "KILL_BEFORE");
}

#[test]
fn killed_during_a_command_of_a_bad_update() {
    sweep("kd3", "3", "KILL_DURING");
}

#[test]
fn killed_after_a_command_of_a_bad_update() {
    sweep("kafter3", "3", "KILL_AFTER");
}

#[test]
fn a_command_that_fails() {
    sweep("fail3", "3", "FAIL_AT");
}

#[test]
fn docker_that_stops() {
    sweep("dead3", "3", "DEAD_FROM");
}

#[test]
fn a_request_to_stop() {
    sweep("term2", "2", "SIGNAL_AT");
}

#[test]
fn asks_before_it_drops_what_a_started_version_wrote() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("asks");
    let before = lab.fingerprint("data");
    lab.compose_file(&Lab::plain("3"));
    let arguments = lab.fast("update", &["--timeout", LIMIT]);
    // The new version is on, and the run dies when it looks at it.
    let hit = lab.run_shimmed(&arguments, Some(("KILL_AFTER_CALL", " up --detach")));
    assert_eq!(hit.code, None, "{hit:?}");
    let again = lab.update(&["--timeout", LIMIT]);
    assert_eq!(again.code, Some(3), "{again:?}");
    let listed = lab.run(&["list", &lab.name]);
    assert!(listed.out.contains("A run was interrupted"), "{listed:?}");
    let refused = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    assert!(refused.err.contains("needs its copies"), "{refused:?}");
    let advice = again.advice().expect("a command");
    let answer = lab.run(&as_words(&advice));
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.out.contains("is kept: "), "{answer:?}");
    assert_whole(&lab, &before, &answer);
}

#[test]
fn a_complete_update_is_recognized() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("complete");
    lab.compose_file(&Lab::plain("2"));
    let arguments = lab.fast("update", &["--timeout", LIMIT]);
    let hit = lab.run_shimmed(&arguments, Some(("KILL_AFTER_CALL", " up --detach")));
    assert_eq!(hit.code, None, "{hit:?}");
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.out.contains("is complete"), "{answer:?}");
    assert_eq!((lab.image(), lab.schema()), (image_id("2"), "2".into()));
    let back = lab.run(&["back", &lab.name, "--yes"]);
    assert_eq!(back.code, Some(0), "{back:?}");
    assert_eq!(lab.schema(), "1");
}

#[test]
fn the_mark_of_a_killed_run_goes_with_the_next_one() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("mark");
    lab.compose_file(&Lab::plain("2"));
    let removal = format!("rm --force volumeback-lock-{}", lab.name);
    let hit = lab.run_shimmed(&lab.fast("update", &[]), Some(("KILL_AT", &removal)));
    assert_eq!(hit.code, None, "{hit:?}");
    let has_mark = || {
        lab.leftovers()
            .iter()
            .any(|name| name.starts_with("volumeback-lock"))
    };
    assert!(has_mark());
    let answer = lab.run(&["back", &lab.name]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(!has_mark());
}

#[test]
fn a_way_back_whose_last_start_fails_can_go_on() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("start");
    let before = lab.fingerprint("data");
    lab.compose_file(&Lab::plain("3"));
    let arguments = lab.fast("update", &["--timeout", LIMIT]);
    let hit = lab.run_shimmed(
        &arguments,
        Some(("FAIL_AT_CALL", "images.json up --detach")),
    );
    assert_eq!(hit.code, Some(3), "{hit:?}");
    let advice = hit.advice().expect("a command");
    assert_eq!(advice, ["back", &lab.name]);
    let answer = lab.run(&as_words(&advice));
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_whole(&lab, &before, &answer);
}

#[test]
fn a_request_to_stop_after_the_last_step_changes_nothing() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("late");
    lab.compose_file(&Lab::plain("2"));
    let output = lab
        .shimmed(&lab.fast("update", &[]))
        .env("TERM_AT_CALL", "volume inspect")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "{said}");
    assert!(!said.contains("could not be given back"), "{said}");
    assert!(
        !lab.leftovers().iter().any(|name| name.ends_with("-room")),
        "{said}"
    );
}

/// A way back that is interrupted ends in the old version, or in the new one
/// with what was written since.
#[test]
fn killed_during_a_way_back() {
    if !has_docker() {
        return;
    }
    let make = || {
        let lab = Lab::start("way");
        let before = lab.fingerprint("data");
        lab.compose_file(&Lab::plain("2"));
        assert_eq!(lab.update(&[]).code, Some(0));
        let write = "echo later > /data/later";
        docker(&["exec", &format!("{}-web-1", lab.name), "sh", "-c", write]);
        (lab, before)
    };
    let (lab, _) = make();
    let whole = lab.run_shimmed(&lab.fast_back(), None);
    assert_eq!(whole.code, Some(0), "{whole:?}");
    let calls = lab.calls().len();
    drop(lab);
    for at in (3..=calls).step_by(stride()) {
        let (lab, before) = make();
        let hit = lab.run_shimmed(&lab.fast_back(), Some(("KILL_DURING", &at.to_string())));
        let call = lab.calls().get(at - 1).cloned();
        let list = lab.run(&["list", &lab.name]);
        let is_open = list.out.contains("interrupted");
        let answers = if is_open {
            recover(&lab, &hit)
        } else {
            Vec::new()
        };
        let story = (at, call, &hit, &answers);
        if lab.image() == image_id("2") {
            let later = docker(&["exec", &format!("{}-web-1", lab.name), "cat", "/data/later"]);
            assert_eq!(later, "later\n", "{story:#?}");
        }
        lab.run(&["back", &lab.name]);
        assert_whole(&lab, &before, &story);
    }
}
