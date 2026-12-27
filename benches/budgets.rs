//! Measures the budgets in docs/brief.md.
#![expect(clippy::print_stdout, reason = "a benchmark prints its result")]

use std::path::Path;
use std::process::Command;
use std::time::Instant;

const PROGRAM: &str = env!("CARGO_BIN_EXE_volumeback");
const RUNS: usize = 200;
const ROUNDS: usize = 5;
const NAME: &str = "volumeback-bench";

fn run(program: &str, arguments: &[&str], directory: &Path) -> String {
    let output = Command::new(program)
        .args(arguments)
        .current_dir(directory)
        .env("XDG_STATE_HOME", directory.join("state"))
        .output()
        .expect("the program runs");
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{program} {arguments:?}: {said}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn start() {
    let mut times: Vec<_> = (0..RUNS)
        .map(|_| {
            let begun = Instant::now();
            run(PROGRAM, &["--version"], Path::new("/"));
            begun.elapsed()
        })
        .collect();
    times.sort();
    println!(
        "start, 99th percentile of {RUNS}: {:?}",
        times[RUNS * 99 / 100]
    );
}

/// The time an application with a gigabyte in a thousand files is down, and the
/// time that Docker needs to stop and start it.
fn downtime() {
    let directory = std::env::temp_dir().join(NAME);
    std::fs::create_dir_all(&directory).expect("a directory");
    let file = |name: &str| {
        let text = format!(
            "services:\n  web:\n    image: volumeback-bench:{name}\n    init: true\n    command: [sleep, infinity]\n    volumes: [data:/data]\n    healthcheck: {{test: 'true', interval: 1s}}\nvolumes: {{data: {{}}}}\n"
        );
        std::fs::write(directory.join("compose.yaml"), text).expect("a Compose file");
    };
    run("docker", &["pull", "--quiet", "alpine:3.22"], &directory);
    for name in ["a", "b"] {
        run(
            "docker",
            &["tag", "alpine:3.22", &format!("volumeback-bench:{name}")],
            &directory,
        );
    }
    file("a");
    let compose = |arguments: &[&str]| {
        run(
            "docker",
            &[&["compose", "--project-name", NAME], arguments].concat(),
            &directory,
        )
    };
    compose(&["up", "--detach", "--wait"]);
    let content = "for n in $(seq 1000); do head -c 1000000 /dev/urandom > /data/$n; done";
    compose(&["exec", "web", "sh", "-c", content]);
    let begun = Instant::now();
    compose(&["stop"]);
    compose(&["up", "--detach", "--wait"]);
    println!("docker compose stop and up: {:?}", begun.elapsed());
    let mut times = Vec::new();
    for round in 0..ROUNDS {
        file(if round % 2 == 0 { "b" } else { "a" });
        let answer = run(PROGRAM, &["update", NAME, "--no-pull"], &directory);
        let down = answer
            .split("Down for ")
            .nth(1)
            .and_then(|rest| rest.split('.').next());
        times.push(down.unwrap_or("").to_owned());
        run(PROGRAM, &["clean", NAME, "--all", "--yes"], &directory);
    }
    println!(
        "down for an update with 1 GB in 1000 files: {}",
        times.join(", ")
    );
    compose(&["down", "--volumes", "--timeout", "1"]);
    for name in ["a", "b"] {
        run(
            "docker",
            &["rmi", &format!("volumeback-bench:{name}")],
            &directory,
        );
    }
    std::fs::remove_dir_all(&directory).expect("the directory goes");
}

fn main() {
    start();
    downtime();
}
