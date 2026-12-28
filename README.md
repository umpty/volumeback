<img src=".github/logo.svg" width="72" height="72" alt="">

# volumeback

Updates a Docker Compose application and brings back the old version with its data when the new one fails.

Not released yet.

## Install and update

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- volumeback
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/volumeback` and `brew upgrade`. It needs Docker with Compose 2.29 or newer, on Linux or macOS.

## Usage

Change the version in your Compose file, or use a tag that moves, such as `latest`. Then, instead of `docker compose pull` and `docker compose up`:

```sh
volumeback update shop
```

```
fetching the new images
212 kB to copy, 51 GB free
stopping shop
copying shop_data, 212 kB
starting the new version: web on app:3.0.0
waiting until the new version runs
the new version does not work: shop-web-1 keeps ending, last with exit code 1 after 2 min 0 s
going back to the version and the data of 2026-12-28 14:02:11
reading the copy of shop_data
bringing back shop_data, 212 kB
note: the other version is still asked for in /srv/shop/compose.yaml. Put app:1.0.0 back there before the next docker compose up
shop is back on app:1.0.0 with the data of 2026-12-28 14:02:11. Down for 2 min 4 s.
What was written in the 2 min 1 s since the new version was started is gone.
The copy is still there (212 kB): volumeback clean shop
```

It then names the file with the last output of the new version, for its owner only, because that may hold secrets.

`shop` is the name of the Compose project. `volumeback list` shows all of them. Nothing has to be registered or configured.

When the new version works, the old one and its data are kept until you remove them:

```sh
volumeback back shop
volumeback clean shop --all
```

For services that are built, say `volumeback update shop --build` instead of `docker compose build`: Docker can drop the old image as soon as there is a new one, and `--build` keeps it first.

`back` also works days later. It first says what will happen and asks for `--yes`, and it keeps what was written since as a copy that you can go back to as well.

### Try it first

```sh
volumeback try shop
```

This copies the data, starts the new version on the copy and tells whether it runs. The application goes on, and is only frozen while its data is copied. The copy has no way to the network, no ports, and none of the labels that proxies and schedulers look at, so it sends no mail and gets no visitors.

It is made only of settings that are known to stay inside. Devices, extra hosts, external links and the `net.` settings of `sysctls` are left out and named; `links` become names on the network. A trial that fails says what it ran without, and that it had no network. An application that uses the network, the processes or the rights of the machine or of another container is refused. So is one that mounts a socket, pipe or device that is not copied, because a program can talk through those even when they are read-only.

### Folders

Volumes are copied by themselves. Folders of the machine, such as `./data:/var/lib/data`, may hold a database or a million photos. For each one that the old or the new version can write to, say which it is:

```sh
volumeback update shop --copy ./data --skip /srv/photos
```

What is skipped keeps what the new version did to it, and cannot be inside a folder that is copied. `--skip` takes the name of a volume too. What is mounted read-only is not copied.

Not every file system keeps every owner, mode and attribute. So before the application stops, everything but the content of a folder is put beside it for a moment, as `.volumeback-` and a number, and compared. When something would not come back, the update is refused and the message names it.

### When is a version working

Every service has to become healthy, within two minutes or as long as its own health check needs. `--timeout 10m` sets another limit. A service without a health check has to stay up for ten seconds, and the output then says `Started, not checked`. Give a command of your own to be sure:

```sh
volumeback update shop --check 'curl -fsS http://localhost:8080/status'
```

### What makes it safe

- The application is stopped before the copy is made, and starts again only after both sides were read and compared: names, content, owners, modes, times, links, access lists and extended attributes.
- It can be interrupted at any moment, also by `kill -9` or a power failure. `volumeback back shop` then finishes or undoes what was going on, and `volumeback list` shows that it has to. When it cannot, because a copy was damaged for example, `volumeback close shop` ends the run and leaves everything as it is. The copy of a run that was closed while the data was written back is marked as closed halfway in `volumeback list`, and `volumeback clean` keeps it until `--all`.
- It stops before the first change when the copies do not fit on the disk, when the Compose file changed in more than its images, when another container writes to the same data, and when a new major version of PostgreSQL would not start on the data that is there.
- When only an owner, mode or time could not be written back, the old version is started all the same, and the message says what to look at.
- Values of the environment are never printed.

The exit code is 0 when the new version runs, 1 when the old one runs with its data, and 3 when you have to look, in which case the message says at what. `volumeback help update` has the rest.

### What to know

- The application is down while its data is copied and read twice. With 1 GB in 1000 files that was 7 to 9 seconds on a worker of GitHub, where `docker compose stop` and `up` alone take 6.
- The copies are on the same disk. They are a way back, not a backup. During an update they need their size and 128 MB more.
- What a container wrote outside every volume is lost with any update. A note says when there is such a file.
- Files that are mounted read-only, such as a configuration, are not kept. Put the old one back yourself when you changed it.
- After a failed version was fetched for a tag such as `latest`, the tag names the old image again on this machine. The next `docker compose pull` fetches the failed one again.
- `docker image prune --all` and `docker volume prune --all` remove the images and the copies that the way back needs.
- A trial copies a running database, which then starts as after a power failure. Sockets are not copied: without the program behind them they are of no use.
- On Docker Desktop for macOS a folder loses the parts of a second in some times. A volume does not.
- When the Compose file no longer shows what runs, `back` keeps the data of now and not its settings, and names the volumes it is in.
- Swarm and Podman are not supported.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/brief.md](docs/brief.md).

## License

[MIT](LICENSE)
