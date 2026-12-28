//! Real databases that are written to all the time. Part of `make prove`.

use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::lab::{Lab, docker, has_docker};

#[derive(Clone, Copy)]
struct Database {
    image: &'static str,
    folder: &'static str,
    settings: &'static str,
    /// Creates a table, then adds a row again and again and prints its number.
    writer: &'static str,
    /// Prints the highest number that is there, after a check of the table.
    reader: &'static str,
    ready: &'static str,
}

const POSTGRES: Database = Database {
    image: "postgres:18",
    folder: "/var/lib/postgresql",
    settings: "POSTGRES_PASSWORD: s3cr3t-m4rk3r",
    writer: "psql -U postgres -qc 'create table if not exists t(id bigserial primary key, x text)'; \
             while psql -U postgres -qAtc \"insert into t(x) values(repeat('a',900)) returning id\"; do :; done",
    reader: "psql -U postgres -qAtc 'select max(id) from t'",
    ready: "psql -U postgres -h 127.0.0.1 -c 'select 1'",
};
const MYSQL_WRITER: &str = "$C -e 'create table if not exists d.t(id bigint auto_increment primary key, x text)'; \
     while $C -Ne \"insert into d.t(x) values(repeat('a',900)); select last_insert_id()\"; do :; done";
const MYSQL: Database = Database {
    image: "mysql:8.4",
    folder: "/var/lib/mysql",
    settings: "{MYSQL_ROOT_PASSWORD: s3cr3t-m4rk3r, MYSQL_DATABASE: d, C: mysql -uroot -ps3cr3t-m4rk3r}",
    writer: MYSQL_WRITER,
    reader: "$C -Ne 'check table d.t' | grep -q OK && $C -Ne 'select max(id) from d.t'",
    ready: "$C -h 127.0.0.1 -e 'select 1'",
};
const MARIADB: Database = Database {
    image: "mariadb:11.8",
    settings: "{MARIADB_ROOT_PASSWORD: s3cr3t-m4rk3r, MARIADB_DATABASE: d, C: mariadb -uroot -ps3cr3t-m4rk3r}",
    ..MYSQL
};
const REDIS: Database = Database {
    image: "redis:8-alpine",
    folder: "/data",
    settings: "{X: y}",
    writer: "while redis-cli incr n; do :; done",
    reader: "redis-cli get n",
    ready: "redis-cli ping | grep -q PONG",
};

fn is_asked() -> bool {
    std::env::var_os("VOLUMEBACK_DATABASES").is_some() && has_docker()
}

/// Every row that the database confirmed before it was stopped comes back, in
/// a database that starts and passes its own check.
fn keeps_every_confirmed_row(name: &str, database: &Database, is_folder: bool) {
    if !is_asked() {
        return;
    }
    docker(&["pull", "--quiet", database.image]);
    let lab = Lab::new(name);
    let other = format!("volumeback-test/{name}:other-{}", std::process::id());
    docker(&["tag", database.image, &other]);
    let file = |image: &str| {
        let command = if name == "redis" {
            "\n    command: [redis-server, --appendonly, \"yes\"]"
        } else {
            ""
        };
        format!(
            "services:\n  db:\n    image: {image}\n    cpus: 1\n    mem_limit: 1g\n    pids_limit: 200\n    environment: {settings}{command}\n    volumes: [{source}:{folder}]\n    \
             healthcheck: {{test: \"{ready}\", interval: 1s, retries: 60}}\nvolumes: {{data: {{}}}}\n",
            settings = if database.settings.starts_with('{') {
                database.settings.to_owned()
            } else {
                format!("{{{}}}", database.settings)
            },
            folder = database.folder,
            source = if is_folder { "./files" } else { "data" },
            ready = database.ready.replace('$', "$$").replace('"', "\\\"")
        )
    };
    lab.compose_file(&file(database.image));
    lab.up();
    let container = format!("{}-db-1", lab.name);
    let log = lab.path("written");
    let mut writer = Command::new("docker")
        .args(["exec", &container, "sh", "-c", database.writer])
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let highest = || {
        let text = std::fs::read_to_string(&log).unwrap();
        text.lines()
            .filter_map(|line| line.trim().parse::<u64>().ok())
            .max()
            .unwrap_or(0)
    };
    while highest() < 100 {
        thread::sleep(Duration::from_millis(100));
    }
    lab.compose_file(&file(&other));
    let copies: &[&str] = if is_folder { &["--copy", "files"] } else { &[] };
    let answer = lab.update(&[copies, &["--check", "exit 1", "--timeout", "15s"]].concat());
    writer.wait().unwrap();
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(!answer.err.contains("was killed"), "{answer:?}");
    let read: u64 = docker(&["exec", &container, "sh", "-c", database.reader])
        .trim()
        .parse()
        .unwrap();
    println!(
        "{name}: {} rows confirmed, {read} there after the way back",
        highest()
    );
    assert!(read >= highest(), "{read} of {}", highest());

    // A trial copies the files of a running database.
    let answer = lab.run(&lab.fast("try", &[copies, &["--timeout", "90s"]].concat()));
    assert_eq!(answer.code, Some(0), "{answer:?}");
    lab.compose(&["down", "--volumes"]);
    docker(&["rmi", &other]);
}

#[test]
fn postgres() {
    keeps_every_confirmed_row("postgres", &POSTGRES, false);
}

#[test]
fn postgres_in_a_folder() {
    keeps_every_confirmed_row("folder", &POSTGRES, true);
}

#[test]
fn mysql() {
    keeps_every_confirmed_row("mysql", &MYSQL, false);
}

#[test]
fn mariadb() {
    keeps_every_confirmed_row("mariadb", &MARIADB, false);
}

#[test]
fn redis() {
    keeps_every_confirmed_row("redis", &REDIS, false);
}

#[test]
fn a_new_major_version_of_postgres_is_refused() {
    if !is_asked() {
        return;
    }
    let lab = Lab::new("major");
    let file = |version: &str| {
        format!(
            "services:\n  db:\n    image: postgres:{version}-alpine\n    cpus: 1\n    mem_limit: 1g\n    pids_limit: 200\n    environment: {{POSTGRES_PASSWORD: x}}\n    volumes: [data:/var/lib/postgresql/data]\nvolumes: {{data: {{}}}}\n"
        )
    };
    docker(&["pull", "--quiet", "postgres:18-alpine"]);
    lab.compose_file(&file("16"));
    lab.up();
    let started = lab.inspect("db", "{{.State.StartedAt}}");
    lab.compose_file(&file("18"));
    let answer = lab.update(&[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer
            .err
            .contains("PostgreSQL 18 does not start on the data of PostgreSQL 16"),
        "{answer:?}"
    );
    assert_eq!(lab.inspect("db", "{{.State.StartedAt}}"), started);
}
