use crate::lab::{Lab, REPOSITORY, docker, has_docker, image_id};

fn attempt(lab: &Lab, more: &[&str]) -> crate::lab::Answer {
    lab.run(&lab.fast("try", more))
}

#[test]
fn tries_on_a_copy_and_leaves_no_trace() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("try");
    let (container, before) = (
        lab.inspect("web", "{{.Id}} {{.State.StartedAt}}"),
        lab.fingerprint("data"),
    );
    lab.compose_file(&Lab::plain("2"));
    let good = attempt(&lab, &[]);
    assert_eq!(good.code, Some(0), "{good:?}");
    assert!(
        good.out
            .contains("runs on a copy of the data, and is healthy"),
        "{good:?}"
    );
    lab.compose_file(&Lab::plain("3"));
    let bad = attempt(&lab, &["--timeout", "3s"]);
    assert_eq!(bad.code, Some(1), "{bad:?}");
    assert!(
        bad.err.contains("does not run on a copy of the data"),
        "{bad:?}"
    );
    assert_eq!(
        lab.inspect("web", "{{.Id}} {{.State.StartedAt}}"),
        container
    );
    assert_eq!(lab.inspect("web", "{{.State.Status}}"), "running");
    assert_eq!(lab.fingerprint("data"), before);
    assert_eq!(lab.image(), image_id("1"));
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn a_trial_reaches_nothing_outside() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("reach");
    std::fs::create_dir(lab.path("photos")).unwrap();
    let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    // Version 2 fails its health check when it reaches anything.
    let file = |version: &str| {
        format!(
            r#"services:
  web:
    image: {REPOSITORY}:{version}
    container_name: {name}-fixed
    volumes: [data:/data, ./photos:/photos]
    ports: ["127.0.0.1::80"]
    labels: {{traefik.enable: "true"}}
    extra_hosts: ["host.docker.internal:host-gateway"]
    networks: {{front: {{ipv4_address: 10.213.77.9, aliases: [shop]}}}}
    command:
      - sh
      - -c
      - |
        if [ "$$VERSION" = 2 ]; then
          for address in host.docker.internal 172.17.0.1 10.213.77.1 1.1.1.1; do
            nc -w 1 $$address {port} < /dev/null && touch /tmp/reached
            nc -w 1 $$address 53 < /dev/null && touch /tmp/reached
          done
          touch /photos/x 2> /dev/null && touch /tmp/reached
          [ -f /tmp/reached ] && exit 1
        fi
        exec sh /run.sh
networks: {{front: {{ipam: {{config: [{{subnet: 10.213.77.0/24}}]}}}}}}
volumes: {{data: {{}}}}
"#,
            name = lab.name
        )
    };
    lab.compose_file(&file("1"));
    lab.up();
    let reaches = docker(&[
        "exec",
        &format!("{}-fixed", lab.name),
        "sh",
        "-c",
        &format!("nc -w 2 host.docker.internal {port} < /dev/null && echo yes || echo no"),
    ]);
    while listener.accept().is_ok() {}
    lab.compose_file(&file("2"));
    let answer = attempt(&lab, &["--skip", "photos", "--timeout", "40s"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.err.contains("the right to write to"), "{answer:?}");
    assert!(listener.accept().is_err(), "nothing knocked");
    println!("the application itself reaches the machine: {reaches}");
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn refuses_what_cannot_be_kept_apart() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("apart");
    for (extra, reason) in [
        ("network_mode: host", "network_mode host"),
        ("privileged: true", "privileged"),
        (
            "volumes: [/var/run/docker.sock:/var/run/docker.sock]",
            "controls Docker",
        ),
        ("pid: host", "pid host"),
    ] {
        let file = |version: &str| {
            format!(
                "services:\n  web:\n    image: {REPOSITORY}:{version}\n    command: [sh, -c, mkdir /data; exec sh /run.sh]\n    {extra}\n"
            )
        };
        lab.compose_file(&file("1"));
        lab.up();
        lab.compose_file(&file("2"));
        let answer = attempt(&lab, &[]);
        assert_eq!(answer.code, Some(1), "{extra}: {answer:?}");
        assert!(answer.err.contains(reason), "{extra}: {answer:?}");
        assert_eq!(lab.leftovers(), Vec::<String>::new());
    }
}

#[test]
fn a_killed_trial_does_not_leave_the_application_frozen() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("frozen");
    lab.compose_file(&Lab::plain("2"));
    let arguments = lab.fast("try", &[]);
    let whole = lab.run_shimmed(&arguments, None);
    assert_eq!(whole.code, Some(0), "{whole:?}");
    let pause = lab
        .calls()
        .iter()
        .position(|call| call.contains(" pause "))
        .expect("a freeze")
        + 1;
    for (fault, at) in [
        ("KILL_AFTER", pause),
        ("KILL_BEFORE", pause + 1),
        ("KILL_AFTER", pause + 6),
    ] {
        let hit = lab.run_shimmed(&arguments, Some((fault, at)));
        assert_eq!(hit.code, None, "{hit:?}");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while lab.inspect("web", "{{.State.Status}}") != "running" {
            assert!(std::time::Instant::now() < until, "it stays frozen");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let answer = lab.run(&["back", &lab.name]);
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert_eq!(lab.leftovers(), Vec::<String>::new());
    }
}
