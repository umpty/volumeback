# Brief

| Field | Value |
|---|---|
| Size | tool |
| Blueprint | [cli.md](https://github.com/umpty/handbook/blob/main/blueprints/cli.md), with its part on changing files |
| Stack | rust |
| Owner | ssl |

## Problem

A new version of a self hosted application often changes its database on the first start. When that version then does not work, putting the old image back is not enough: the old program refuses the new data, or damages it. The way out is a copy of every volume, made while nothing writes, that is known to be good, and steps that nobody wants to work out while the application is down.

## Users

People who run applications with Docker Compose on a server or at home and are at home in a terminal. They change a version in a Compose file, or use a tag that moves, and type `docker compose pull` and `docker compose up`.

## Prior art

The tools that were used ran in Docker 29.10 on one application with a volume, a version that works, and a version that changes the data and then fails.

| Tool | Used or read | Gets right | Gets wrong | We take |
|---|---|---|---|---|
| srvr 0.2.0 | Used | Stops, copies, starts, checks the health, and puts the version and the data back. It worked | Needs Debian, Python and a registration of every application with the names of its data, and explicit versions. `latest` is refused. Its manual says that an update that is killed has to be worked out by hand | The order of the steps |
| arcave 0.1.0 | Used | Saves and restores volumes, images and the writable layer of a whole project, in small increments. The data came back equal | A tool for development environments, without an update or a judgement of the new version. A rollback leaves the containers on images of its own, which the next `docker compose up` replaces. Its manual says that an interrupted rollback is not finished for you | Images get a name of our own, so that nobody cleans them up |
| palier 0.9.5 | Started, its copying read in the source | Reads release notes, plans the steps between versions, moves databases to a new major version | A service that runs all the time. It starts the old version again after the copy, so what is written until the update is not in it. The copy is not compared. What is too large is left out, and only the log says so. The copy is removed at the end, so there is no way back a day later. An image from a plain local registry was not found | Refusing a new major version of PostgreSQL |
| freshdock 1.2.1 | Read | Brings the old container back when the new one is not healthy | The image only | |
| Tugtainer 2.1.2, Docksentry, dockcheck 0.8.4 | Read | The same, with approval and notifications | The image only. The author of Tugtainer keeps data out of scope | |
| Watchtower 1.7.1 | Read | Was the standard | Archived in December 2025. No way back | |

## What makes this one worth using

1. After a failed update the application runs as before, **including the content of every volume it can write to**, for an application as it is: nothing is registered, labelled or configured. The copy is made while everything stands still, and both sides are read and compared before the new version starts.
2. **It can be stopped at any moment.** The steps are in a journal, and the next command finishes or undoes them. The tests do this at every docker command of a run: killed before, during and after it, with a command that fails and with a Docker that is gone.
3. `try` starts the new version **on a copy of the real data first**, cut off from the network, while the application goes on.

## Stack

Rust: one binary for people without a toolchain, on servers where nothing should be installed ([stack.md](https://github.com/umpty/handbook/blob/main/stack.md), step 3). It calls the `docker` program instead of the API of the daemon. Compose has to make the containers anyway, or details of them get lost, and contexts, remote machines and versions of the API are then no concern of ours. Go would have made it possible to link Compose itself, a dependency tree of hundreds of modules that has to follow every release.

## Scope

- `list`: applications, their data and their copies, also as JSON.
- `try`: the new version on a copy.
- `update`: the new version, and the old one with its data when it does not work.
- `back`: the same way back by hand, later. What was written since is kept as a copy.
- `clean`: removes copies.
- `close`: ends an interrupted run that cannot be finished, and leaves everything as it is.

## Non goals

- A daemon, a schedule, notifications, a web page.
- Choosing a version, or editing Compose files.
- Moving a database to a new major version.
- Backups to another machine. The copies are on the same disk.
- Swarm, Kubernetes and Podman.

## Updates

One command installs and updates it on Linux and macOS, with the umpty installer or Homebrew. It keeps a directory for every copy in the state directory of the user: `record.json`, the resolved Compose file and the journal. There is no earlier format yet. From the first release on the upgrade test in `make test` opens the records of every released version.

## Budgets

Measured on a worker of GitHub, which the prove workflow does every week. On 2026-12-28 the start took 1 ms and the update 7 to 9 s.

| Budget | Target | Measured by |
|---|---|---|
| Start, 99th percentile of 200 runs of `--version` | under 50 ms | `cargo bench` |
| Time that an application with 1 GB in 1000 files is down for an update | under 10 s | `cargo bench` |

## Entry points

| Input | Defended against |
|---|---|
| Arguments | Parsed into types. The name of an application has only the characters that Compose allows, because it becomes part of a path. Commands get their arguments as a list, never through a shell. Only `--check` runs in a shell, which is its purpose |
| Compose files | Read by Compose itself. Values are never printed |
| Names of volumes, folders, images and containers | Any text. Written with control characters escaped, and quoted in every command that is printed |
| Output of docker and of other programs | Shown only after every value of the environment of the application is hidden in it. The output of a failed version may hold secrets that nobody knows, so it goes into a file for the owner, and only its path is shown |
| Content of volumes | Copied and hashed by a container without a network, which sees its source read-only |
| Record and journal | In a directory only the owner can read, because the resolved Compose file holds the secrets of the application. Whoever can write there can already use Docker |
| Other programs at the same time | A lock for each application, inherited by every docker command, so that also a command of a killed run is waited for. A stopped container with a fixed name keeps out other users of the same Docker |

## Decisions about what it changes

- **It is killed.** Every phase is on the disk before the work that it names begins, in room that was reserved for it, so a full disk does not stop the journal. Data is only touched after the copy was compared. Putting data back can be repeated from any point.
- **Data that somebody wrote.** Going back right after a failure drops what the new version wrote, and says so with the time. Going back later, or after an interruption, needs `--yes` and first keeps the present state as a copy of its own.
- **Which data.** Every volume that a container of the running version or a service of the new one can write to, also anonymous ones and those of services that only start because others need them. A folder of the machine may hold a million photos, so for each one that can be written to `--copy` or `--skip` has to be said. A volume or folder that another container can write to is refused, and so is a skipped folder inside a copied one.
- **What a file system cannot keep.** Docker Desktop shares a folder of the Mac without modes of symbolic links and without parts of a second in some times, and forgets an owner that is set through an open file. So owners are set by name, and before the application stops everything but the content of a folder is put beside it and compared. If only metadata is wrong after the real way back, the old version is started and the exit code is 3.
- **A trial starts from nothing.** Only settings that are known to stay inside a container go into its model, and an unknown one is refused. An internal network of Docker still reaches the machine through the address of its bridge, and with it every open port. So that address is taken away too. What is lent read-only may hold no socket, pipe, device or other file system, before the start and at the end. Then the containers that Docker made are read and judged once more.
- **The old configuration.** The Compose file may already name the new version. The hash that Compose put on the containers proves whether the file with the old images is what they were started with. When it is not, the update is refused, and `--previous` takes the old file. Going back days later does not need the present settings, so then only the data of now is kept. When another version of Compose started them the hash can differ by itself. Then environment, command, volumes and ports are compared, and a note says so.
- **Room.** The copies have to fit with something to spare before the application is stopped. Each copy comes with 64 MB of reserved room, which is given back first when going back: on a disk that the new version filled Docker could not even make a container.
- **Owners, modes, times, links, extended attributes, access lists and sparse files** are kept, and are part of the comparison, except whether a file is sparse, the mode of a symbolic link and the label of SELinux. Sockets are left out.

## Deviations

- **No Windows build.** The locks and signals this rests on work differently there. It runs inside WSL.
- **Coverage without Docker is 25 percent.** See `CONTRIBUTING.md`.

## Done

- A version that fails after it changed the data leaves the old one running, with volumes and folders equal in content, owner, mode, time and links.
- The same after `kill -9` before, during and after every docker command of an update, during every one of a way back, and after every one of them failed.
- PostgreSQL, MySQL, MariaDB and Redis, written to all the time, come back with every row they confirmed.
- A trial changes nothing about the running application, and reaches nothing: not the machine, not another container, not a socket in what is lent to it.
- Data that only the new version mounts comes back too.
- A full disk stops the update before the first change, and one that fills up later leaves the old version running.
- No value of the environment shows up in any output of the tests.
