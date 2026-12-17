# Docker Sync server

The server for [Docker Sync](https://github.com/ReyArlena/obsidian-dockersync), a plugin that syncs
Obsidian vaults to a server you host yourself.

Work in progress. There is no release yet.

- One container, one data folder.
- End-to-end encrypted: the server stores ciphertext and never sees your notes, file names or keys.
- Several users, each with any number of vaults.
- Keeps old versions of every file, 30 days by default.

## Setup

Copy [`compose.yaml`](compose.yaml) to the machine that will run the server, then:

```sh
mkdir data
docker compose up -d
docker compose exec dockersync dockersync user add <name>
```

`user add` prints an account key. Enter the server address, the user name and the account key in the
plugin on each of your devices.

The server speaks plain HTTP on port 8080. Put it behind something that adds HTTPS before using it
from outside your home network, for example a Cloudflare Tunnel or a reverse proxy.

### Settings

Set these under `environment` in `compose.yaml`.

| Variable | Default | Meaning |
|---|---|---|
| `DOCKERSYNC_HISTORY_DAYS` | `30` | Days of history a new vault keeps |
| `DOCKERSYNC_HISTORY_DAYS_MAX` | `365` | Most days of history a vault owner may choose |
| `DOCKERSYNC_MAX_FILE_MB` | `200` | Largest file, in MiB |
| `DOCKERSYNC_LOG` | `info` | Log level: `error`, `warn`, `info`, `debug` |

### Users

Users are managed from the command line. There is no sign-up and no admin page.

```sh
docker compose exec dockersync dockersync user add <name> [--quota-mb 5000]
docker compose exec dockersync dockersync user list
docker compose exec dockersync dockersync user reset-key <name>
docker compose exec dockersync dockersync user devices <name>
docker compose exec dockersync dockersync user revoke <name> --device <id>
docker compose exec dockersync dockersync user remove <name>
```

A user has two secrets with different jobs:

- The **account key** comes from whoever runs the server and lets a device sign in.
- The **vault passphrase** is made by the plugin and protects the contents. It never reaches the server,
  so the person running the server cannot read another user's notes.

### Moving to another machine

Everything the server stores is in the `data` folder.

1. `docker compose down`
2. Copy `compose.yaml` and `data` to the new machine.
3. `docker compose up -d`

Stop the server before copying. The database keeps a write-ahead log next to the main file, and a copy
taken while it is running can catch the two out of step.

### Getting your notes out without Obsidian

```sh
docker compose exec dockersync dockersync export --user <name> --vault <label> --out /data/export
```

This asks for the vault's passphrase and writes the decrypted files to `data/export`.

`dockersync check` verifies that every stored file is present and undamaged.

## Documentation

- [Encryption format](docs/FORMAT.md)
- [Sync protocol](docs/PROTOCOL.md)

## Development

```sh
cargo test

mkdir -p dev-data
docker compose -f compose.dev.yaml up --build -d    # http://127.0.0.1:8470
docker compose -f compose.dev.yaml down
```

## License

[MIT](LICENSE)
