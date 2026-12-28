use serde_json::Value;

use crate::lab::{Lab, has_docker, image_id};

#[test]
fn shows_an_application() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("list");
    let all = lab.run(&["list"]);
    assert_eq!(all.code, Some(0), "{all:?}");
    let line = all
        .out
        .lines()
        .find(|line| line.starts_with(&lab.name))
        .expect("a line");
    let words: Vec<_> = line.split_whitespace().skip(1).collect();
    assert_eq!(
        words.join(" "),
        "running 1 container 1 writable place no copies"
    );

    let one = lab.run(&["list", &lab.name]);
    assert!(
        one.out
            .contains("volumeback-test/app:1 (1.0), running, healthy"),
        "{one:?}"
    );
    assert!(
        one.out.contains(&format!("volume {}_data, ", lab.name)),
        "{one:?}"
    );

    let json = lab.run(&["list", &lab.name, "--json"]);
    assert_eq!(json.code, Some(0), "{json:?}");
    let value: Value = serde_json::from_str(&json.out).unwrap();
    assert_eq!(value["application"], lab.name);
    assert_eq!(value["state"], "running");
    assert_eq!(value["interrupted"], false);
    assert_eq!(value["services"][0]["image_id"], image_id("1"));
    assert_eq!(value["services"][0]["version"], "1.0");
    assert_eq!(value["places"][0]["kind"], "volume");
    assert_eq!(value["places"][0]["writable"], true);
    assert_eq!(value["copies"], Value::Array(Vec::new()));
}

#[test]
fn an_unknown_application_is_refused() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("unknown");
    for command in ["list", "update", "try", "back", "clean"] {
        let answer = lab.run(&[command, &lab.name]);
        let is_clean = command == "clean";
        assert_eq!(
            answer.code,
            Some(i32::from(!is_clean)),
            "{command}: {answer:?}"
        );
        assert!(
            answer.err.contains(&lab.name) || is_clean,
            "{command}: {answer:?}"
        );
    }
}

#[test]
fn sizes_that_docker_does_not_tell_are_no_failure() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("sizes");
    let answer = lab.run_shimmed(
        &["list", &lab.name, "--json"],
        Some(("FAIL_AT_CALL", "system df")),
    );
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(
        answer
            .err
            .contains("the sizes of the volumes are not known"),
        "{answer:?}"
    );
    let value: Value = serde_json::from_str(&answer.out).unwrap();
    assert_eq!(value["places"][0]["name"], format!("{}_data", lab.name));
    assert!(value["places"][0].get("size").is_none());
}
