# Contributing

This project follows the [umpty handbook](https://github.com/umpty/handbook). Read `process.md` there before the first change.

```sh
make check
```

runs the lint, tests and audit of CI. `make fmt` formats. A change is ready when `make check` passes.

## Requirements

- Rust through [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`
- make
- Docker with Linux containers and Compose, for the tests that update an application
- `make setup` installs the remaining tools

## Tests

Nearly all of this program only does something next to a real Docker, so the tests use one. They make Compose projects whose names start with `volumeback-test-`, and remove them. Without Docker, as on the workers with macOS, they are skipped, and `project.mk` asks for 25 percent coverage instead of 90. In CI on Linux they cannot be skipped. The test that fetches from a registry is skipped on Docker Desktop, which does not reach a port that only this machine has.

`tests/cli/interrupted.rs` puts `tests/cli/image/docker` in front of the real program. It counts the docker commands of a run and kills volumeback, fails or plays dead at one of them. `make check` does that at every ninth command in CI and at every fortieth elsewhere, one test at a time. The full proof does it at each command. It keeps Docker busy for an hour, so it belongs on a worker and not on a machine that somebody works on:

```sh
gh workflow run prove.yml --ref <branch>
```

It runs `make prove`, `make prove-databases`, which writes to real databases while they are updated, and `make prove-full-disk`, which needs root on Linux and starts a Docker of its own on a small disk. It also runs when a pull request is marked ready for review, and every week.

`cargo bench` measures the budgets in [docs/brief.md](docs/brief.md).

## Deviations

- There is no Windows build. The locks and signals that make an interrupted run safe work differently there.
