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
    // Listens on every address of the machine that runs Docker.
    let port = 40_000 + std::process::id() % 20_000;
    let listener = format!("{}-listener", lab.name);
    let label = format!("volumeback.app={}", lab.name);
    let script = format!("while :; do echo here | nc -l -p {port}; done");
    docker(&[
        "run",
        "--detach",
        "--init",
        "--cpus",
        "1",
        "--memory",
        "64m",
        "--pids-limit",
        "50",
        "--network",
        "host",
        "--name",
        &listener,
        "--label",
        &label,
        "alpine:3.22",
        "sh",
        "-c",
        &script,
    ]);
    // Version 2 fails its health check when it reaches anything.
    let file = |version: &str| {
        format!(
            r#"services:
  web:
    image: {REPOSITORY}:{version}
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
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
          bridge=$$(hostname -i | sed 's/[0-9]*$$/1/')
          for address in host.docker.internal 172.17.0.1 10.213.77.1 "$$bridge" 1.1.1.1; do
            nc -w 1 $$address {port} < /dev/null | grep here && touch /tmp/reached
            nc -w 1 -z $$address 53 && touch /tmp/reached
          done
          getent hosts {name}-fixed || touch /tmp/reached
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
    let address = "$(hostname -i | sed 's/[0-9]*$/1/')";
    let script = format!("nc -w 2 {address} {port} < /dev/null");
    let heard = docker(&["exec", &format!("{}-fixed", lab.name), "sh", "-c", &script]);
    assert_eq!(
        heard, "here\n",
        "the application itself reaches the machine"
    );
    lab.compose_file(&file("2"));
    let answer = attempt(&lab, &["--skip", "photos", "--timeout", "40s"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.err.contains("the right to write to"), "{answer:?}");
    docker(&["rm", "--force", &listener]);
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn refuses_what_cannot_be_kept_apart() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("apart");
    let network = format!("{}-net", lab.name);
    let volume = format!("{}-lent", lab.name);
    docker(&["network", "create", &network]);
    docker(&["volume", "create", &volume]);
    let label = format!("volumeback.app={}", lab.name);
    let mount = format!("type=volume,source={volume},target=/x");
    let listen =
        "socat UNIX-LISTEN:/x/db.sock,unlink-close=0 - < /dev/null & sleep 1; test -S /x/db.sock";
    let image = format!("{REPOSITORY}:1");
    let run = [
        "run", "--rm", "--label", &label, "--mount", &mount, &image, "sh", "-c", listen,
    ];
    docker(&run);
    let cases = [
        ("network_mode: host".to_owned(), "network_mode host"),
        ("network_mode: default".to_owned(), "network_mode default"),
        ("network_mode: bridge".to_owned(), "network_mode bridge"),
        (format!("network_mode: {network}"), "network_mode"),
        ("privileged: true".to_owned(), "privileged"),
        ("cap_add: [NET_ADMIN]".to_owned(), "cap_add"),
        ("pid: host".to_owned(), "pid host"),
        ("ipc: host".to_owned(), "ipc host"),
        ("uts: host".to_owned(), "uts host"),
        (
            "volumes: [/var/run/docker.sock:/var/run/docker.sock]".to_owned(),
            "docker.sock",
        ),
        (
            "volumes: [lent:/lent:ro]".to_owned(),
            "db.sock, a socket, pipe, device",
        ),
    ];
    let mut wrong = Vec::new();
    for (extra, reason) in &cases {
        let file = |version: &str| {
            format!(
                "services:\n  web:\n    image: {REPOSITORY}:{version}\n    cpus: 1\n    mem_limit: 256m\n    pids_limit: 200\n    \
                 command: [sh, -c, mkdir /data; exec sh /run.sh]\n    {extra}\nvolumes:\n  lent: {{external: true, name: {volume}}}\n"
            )
        };
        lab.compose_file(&file("1"));
        lab.up();
        lab.compose_file(&file("2"));
        let answer = attempt(&lab, &[]);
        let is_refused =
            answer.code == Some(1) && answer.err.contains(reason) && answer.out.is_empty();
        if !is_refused || !lab.leftovers().is_empty() {
            wrong.push((extra.clone(), answer, lab.leftovers()));
        }
    }
    lab.compose(&["down"]);
    docker(&["network", "rm", &network]);
    docker(&["volume", "rm", &volume]);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn looks_at_what_docker_really_made() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("made");
    lab.compose_file(&Lab::plain("2"));
    let connect = format!(
        "\"$REAL_DOCKER\" network connect bridge volumeback-try-{}-web-1",
        lab.name
    );
    let output = lab
        .shimmed(&lab.fast("try", &[]))
        .env("RUN_BEFORE", "network inspect")
        .env("RUN", connect)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert!(
        said.contains("the network bridge, so it is not started"),
        "{said}"
    );
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn a_killed_trial_does_not_leave_the_application_frozen() {
    if !has_docker() {
        return;
    }
    let lab = Lab::start("frozen");
    lab.compose_file(&Lab::plain("2"));
    let arguments = lab.fast("try", &[]);
    for (fault, call) in [
        ("KILL_AFTER_CALL", "pause "),
        ("KILL_AT", "target=/from"),
        ("KILL_AT", "network inspect"),
    ] {
        let hit = lab.run_shimmed(&arguments, Some((fault, call)));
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

#[test]
fn a_trial_cannot_turn_on_ipv6_to_reach_the_machine() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("sysctl");
    let port = 40_000 + std::process::id() % 20_000;
    let listener = format!("{}-listener", lab.name);
    let label = format!("volumeback.app={}", lab.name);
    let script = format!("socat TCP6-LISTEN:{port},fork,reuseaddr SYSTEM:'echo here'");
    let image = format!("{REPOSITORY}:1");
    docker(&[
        "run",
        "--detach",
        "--init",
        "--cpus",
        "1",
        "--memory",
        "64m",
        "--pids-limit",
        "50",
        "--network",
        "host",
        "--name",
        &listener,
        "--label",
        &label,
        &image,
        "sh",
        "-c",
        &script,
    ]);
    // Version 2 fails its health check when it reaches anything.
    let file = |version: &str| {
        format!(
            r#"services:
  web:
    image: {REPOSITORY}:{version}
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
    volumes: [data:/data]
    sysctls: {{net.ipv6.conf.all.disable_ipv6: 0, net.ipv4.ip_local_port_range: "40000 40100"}}
    command:
      - sh
      - -c
      - |
        if [ "$$VERSION" = 2 ]; then
          for round in 1 2 3 4 5; do
            ping -6 -c 1 -W 1 ff02::1%eth0 > /dev/null 2>&1
            for address in $$(ip -6 neigh | cut -d' ' -f1); do
              socat -T 1 - "TCP6:[$$address%eth0]:{port}" < /dev/null | grep here && touch /tmp/reached
            done
            sleep 1
          done
          [ -f /tmp/reached ] && exit 1
        fi
        exec sh /run.sh
volumes: {{data: {{}}}}
"#
        )
    };
    lab.compose_file(&file("1"));
    lab.up();
    lab.compose_file(&file("2"));
    let answer = attempt(&lab, &["--timeout", "40s"]);
    docker(&["rm", "--force", &listener]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(
        answer.err.contains("sysctls of the network of web"),
        "{answer:?}"
    );
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}

#[test]
fn a_link_becomes_a_name_and_a_failure_says_what_was_missing() {
    if !has_docker() {
        return;
    }
    let lab = Lab::new("links");
    let file = |version: &str| {
        format!(
            r#"services:
  web:
    image: {REPOSITORY}:{version}
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
    volumes: [data:/data]
    links: ["cache:database"]
    extra_hosts: ["elsewhere:192.0.2.7"]
    command:
      - sh
      - -c
      - |
        if [ "$$VERSION" = 2 ]; then
          getent hosts database || exit 1
        fi
        exec sh /run.sh
  cache:
    image: {REPOSITORY}:1
    cpus: 1
    mem_limit: 256m
    pids_limit: 200
    volumes: [cache:/data]
volumes: {{data: {{}}, cache: {{}}}}
"#
        )
    };
    lab.compose_file(&file("1"));
    lab.up();
    lab.compose_file(&file("2"));
    let good = attempt(&lab, &[]);
    assert_eq!(good.code, Some(0), "{good:?}");
    lab.compose_file(&file("3"));
    let bad = attempt(&lab, &["--timeout", "3s"]);
    assert_eq!(bad.code, Some(1), "{bad:?}");
    assert!(
        bad.err
            .contains("The trial had no network and ran without extra_hosts of web"),
        "{bad:?}"
    );
    assert_eq!(lab.leftovers(), Vec::<String>::new());
}
