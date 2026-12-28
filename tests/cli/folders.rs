//! Folders of the machine, and what happens when a file system or a program does
//! not do what it is asked.

use crate::lab::{Answer, Lab, docker, has_docker, image_id, write};

/// Everything that a folder of a program can hold and that is hard to put back.
const AWKWARD: &str = "cd /data
  mkdir -p owned/inner locked
  echo a > owned/file; echo b > owned/inner/secret; chmod 400 owned/inner/secret
  chown -R 70:70 owned; chmod 700 owned
  echo c > setuid; chmod 4755 setuid
  ln -s /nowhere owned/link; chown -h 70:70 owned/link
  echo d > locked/file; chmod 500 locked
  socat UNIX-LISTEN:/data/leftover.sock,unlink-close=0 - < /dev/null & sleep 1; kill $!; test -S /data/leftover.sock";

fn in_folder(version: &str) -> String {
    Lab::plain(version).replace("[data:/data]", "[./data:/data]")
}

fn started(name: &str) -> Lab {
    let lab = Lab::new(name);
    std::fs::create_dir(lab.path("data")).unwrap();
    lab.compose_file(&in_folder("1"));
    lab.up();
    docker(&["exec", &format!("{}-web-1", lab.name), "sh", "-c", AWKWARD]);
    lab
}

#[test]
fn a_folder_comes_back_as_it_was() {
    if !has_docker() {
        return;
    }
    let lab = started("folder");
    let before = lab.folder("data");
    lab.compose_file(&in_folder("3"));
    let answer = lab.update(&["--copy", "data", "--timeout", "6s"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.out.contains("is back on"), "{answer:?}");
    assert_eq!((lab.folder("data"), lab.image()), (before, image_id("1")));
    let names: Vec<_> = std::fs::read_dir(lab.directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".volumeback"))
        .collect();
    assert_eq!(names, Vec::<String>::new());
    docker(&[
        "exec",
        &format!("{}-web-1", lab.name),
        "sh",
        "-c",
        "chmod -R u+rwx /data",
    ]);
}

/// Programs that a file system without owners and modes would look like.
const FORGETFUL: &str = "RUN mv /bin/cp /bin/cp.real && mv /usr/bin/perl /usr/bin/perl.real \\
  && printf '#!/bin/sh\\n/bin/cp.real \"$@\"\\nfor last; do :; done\\ncase \"$last\" in /tmp/*) ;; *) find \"$last\" -name row7 -exec chmod 777 {} + ;; esac\\n' > /bin/cp \\
  && printf '#!/bin/sh\\n' > /usr/bin/perl && chmod +x /bin/cp /usr/bin/perl";
/// Loses a file.
const LOSSY: &str = "RUN mv /bin/cp /bin/cp.real \\
  && printf '#!/bin/sh\\n/bin/cp.real \"$@\"\\nrm -f /to/row7\\n' > /bin/cp && chmod +x /bin/cp";
/// Leaves out attributes and access lists, and changes nothing else.
const PLAIN: &str = "RUN mv /bin/cp /bin/cp.real \\
  && printf '#!/bin/sh\\nexec /bin/cp.real \"$@\" --no-preserve=xattr\\n' > /bin/cp && chmod +x /bin/cp";

fn update_with(lab: &Lab, image: &str, more: &[&str]) -> Answer {
    let mut command = lab.command(&lab.fast("update", more));
    Answer::of(&command.env("VOLUMEBACK_IMAGE", image).output().unwrap())
}

/// Goes back with programs that got worse after the copy was made.
fn go_back_with(lab: &Lab, bad: &str, more: &[&str]) -> Answer {
    let image = lab.helper_image("good", "");
    let bad = lab.helper_image("bad", bad);
    let mut command = lab.shimmed(&lab.fast("update", more));
    command
        .env("VOLUMEBACK_IMAGE", &image)
        .env("RUN_BEFORE", "container logs")
        .env("RUN", format!("\"$REAL_DOCKER\" tag {bad} {image}"));
    Answer::of(&command.output().unwrap())
}

#[test]
fn a_folder_that_could_not_come_back_is_refused_before_anything_stops() {
    if !has_docker() {
        return;
    }
    let lab = started("forgetful");
    let image = lab.helper_image("forgetful", FORGETFUL);
    let begun = lab.inspect("web", "{{.State.StartedAt}}");
    lab.compose_file(&in_folder("2"));
    let answer = update_with(&lab, &image, &["--copy", "data"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("could not be put back as it is"),
        "{answer:?}"
    );
    assert!(answer.err.contains("of ./row"), "{answer:?}");
    assert_eq!(lab.inspect("web", "{{.State.StartedAt}}"), begun);
    assert_eq!(lab.leftovers(), Vec::<String>::new());
    let beside = std::fs::read_dir(lab.directory.path()).unwrap();
    let mut names = beside.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned());
    assert!(!names.any(|name| name.starts_with(".volumeback")));
    docker(&[
        "exec",
        &format!("{}-web-1", lab.name),
        "sh",
        "-c",
        "chmod -R u+rwx /data",
    ]);
}

#[test]
fn wrong_metadata_does_not_keep_the_application_down() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("metadata");
    lab.compose_file(&Lab::plain("3"));
    let answer = go_back_with(&lab, FORGETFUL, &["--timeout", "6s"]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(
        answer.err.contains("every byte is back") && answer.err.contains("row7"),
        "{answer:?}"
    );
    assert_eq!((lab.image(), lab.schema()), (image_id("1"), "1".into()));
    assert!(lab.is_healthy());
    let listed = lab.run(&["list", &lab.name]);
    assert!(!listed.out.contains("interrupted"), "{listed:?}");
}

#[test]
fn what_is_written_back_is_compared() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("written");
    lab.compose_file(&Lab::plain("3"));
    let answer = go_back_with(&lab, LOSSY, &["--timeout", "6s"]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(
        answer.err.contains("is not equal to its copy"),
        "{answer:?}"
    );
    assert_ne!(lab.inspect("web", "{{.State.Status}}"), "running");
    let closed = lab.run(&["close", &lab.name, "--yes"]);
    assert_eq!(closed.code, Some(0), "{closed:?}");
    assert!(closed.out.contains("The copy of"), "{closed:?}");
}

#[test]
fn a_copy_without_attributes_is_noticed() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("attributes");
    let before = lab.fingerprint("data");
    assert!(
        before.contains("user.note=\"precious\"") && before.contains("user:1234:r--"),
        "{before}"
    );
    let image = lab.helper_image("plain", PLAIN);
    lab.compose_file(&Lab::plain("2"));
    let answer = update_with(&lab, &image, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.err.contains("an attribute of"), "{answer:?}");
    assert!(lab.is_healthy());
    assert_eq!(
        (lab.fingerprint("data"), lab.image()),
        (before, image_id("1"))
    );
}

#[test]
fn a_killed_rehearsal_leaves_nothing_beside_the_folder() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("rehearsal");
    std::fs::create_dir(lab.path("data")).unwrap();
    lab.compose_file(&in_folder("1"));
    lab.up();
    lab.compose_file(&in_folder("2"));
    let arguments = lab.fast("update", &["--copy", "data"]);
    let hit = lab.run_shimmed(
        &arguments,
        Some(("KILL_AT", "ONLY_ATTRIBUTES=yes copy_tree")),
    );
    assert_eq!(hit.code, None, "{hit:?}");
    let listed = lab.run(&["list", &lab.name, "--json"]);
    let value: serde_json::Value = serde_json::from_str(&listed.out).unwrap();
    let left = lab.path(&format!(
        ".volumeback-{}",
        value["copies"][0]["id"].as_str().unwrap()
    ));
    std::fs::create_dir(&left).unwrap();
    write(&left.join("row1"), "");
    let answer = lab.run(&["back", &lab.name]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(!left.exists());
}

/// Runs a way back or an update in which the copying container has less room in
/// /tmp than it needs, from the call that holds `when` on.
fn starved(lab: &Lab, image: &str, bad: Option<&str>, when: &str, more: &[&str]) -> Answer {
    let mut command = lab.shimmed(&lab.fast("update", more));
    command
        .env("VOLUMEBACK_IMAGE", image)
        .env("HELPER_WHEN", when)
        .env("HELPER_ARGS", "--tmpfs /tmp:nr_inodes=3");
    if let Some(bad) = bad {
        command
            .env("RUN_BEFORE", "container logs")
            .env("RUN", format!("\"$REAL_DOCKER\" tag {bad} {image}"));
    }
    Answer::of(&command.output().unwrap())
}

#[test]
fn a_digest_that_could_not_be_made_is_never_equal_to_anything() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("nodigest");
    let before = lab.fingerprint("data");
    lab.compose_file(&Lab::plain("3"));
    let image = lab.helper_image("good", "");
    let bad = lab.helper_image("bad", LOSSY);
    let good_id = docker(&["image", "inspect", "--format", "{{.Id}}", &image])
        .trim()
        .to_owned();
    let answer = starved(
        &lab,
        &image,
        Some(&bad),
        "clear_folder /to",
        &["--timeout", "6s"],
    );
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(answer.err.contains("could not be made"), "{answer:?}");
    assert_ne!(lab.fingerprint("data"), before, "the file is missing now");
    let listed = lab.run(&["list", &lab.name]);
    assert!(listed.out.contains("interrupted"), "{listed:?}");
    let cleaned = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    assert_eq!(cleaned.code, Some(1), "{cleaned:?}");
    docker(&["tag", &good_id, &image]);
    let again = lab.run(&lab.fast_back());
    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(
        (lab.fingerprint("data"), lab.image(), lab.schema()),
        (before, image_id("1"), "1".into())
    );
}

#[test]
fn a_rehearsal_whose_digest_failed_stops_everything_before_it_starts() {
    if !has_docker() {
        return;
    }
    let lab = started("blind");
    let image = lab.helper_image("forgetful", FORGETFUL);
    let begun = lab.inspect("web", "{{.State.StartedAt}}");
    lab.compose_file(&in_folder("2"));
    let answer = starved(&lab, &image, None, "trap tidy EXIT", &["--copy", "data"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.err.contains("could not be made"), "{answer:?}");
    assert_eq!(lab.inspect("web", "{{.State.StartedAt}}"), begun);
    assert_eq!(lab.leftovers(), Vec::<String>::new());
    docker(&[
        "exec",
        &format!("{}-web-1", lab.name),
        "sh",
        "-c",
        "chmod -R u+rwx /data",
    ]);
}

#[test]
fn what_close_ended_halfway_stays_until_it_is_asked_for() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("halfway");
    lab.compose_file(&Lab::plain("3"));
    let answer = go_back_with(&lab, LOSSY, &["--timeout", "6s"]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    let closed = lab.run(&["close", &lab.name, "--yes"]);
    assert_eq!(closed.code, Some(0), "{closed:?}");
    let listed = lab.run(&["list", &lab.name]);
    assert!(
        listed.out.contains("closed halfway") && listed.out.contains("may be incomplete"),
        "{listed:?}"
    );
    let plain = lab.run(&["clean", &lab.name, "--yes"]);
    assert_eq!(plain.code, Some(0), "{plain:?}");
    assert!(plain.out.contains("There are no copies"), "{plain:?}");
    assert_ne!(lab.leftovers(), Vec::<String>::new());
    let all = lab.run(&["clean", &lab.name, "--all", "--yes"]);
    assert_eq!(all.code, Some(0), "{all:?}");
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}
