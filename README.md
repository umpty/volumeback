<img src=".github/logo.svg" width="72" height="72" alt="">

# volumeback

Updates a Docker Compose application and brings back the old version with its data when the new one fails.

Not released yet.

## Install and update

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- volumeback
```

Windows:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/umpty/install/main/install.ps1))) -Name volumeback
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/volumeback` and `brew upgrade`.

## Usage

```sh
volumeback
```

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
