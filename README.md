# Docker Sync server

The server for [Docker Sync](https://github.com/ReyArlena/obsidian-dockersync), a plugin that syncs
Obsidian vaults to a server you host yourself.

Work in progress. There is no release yet.

- One container, one data folder.
- End-to-end encrypted: the server stores ciphertext and never sees your notes, file names or keys.
- Several users, each with any number of vaults.
- Keeps old versions of every file, 30 days by default.
- Optional: share single notes as public web pages, served on a port of their own.

## Setup

Copy [`compose.yaml`](compose.yaml) to the machine that will run the server, then:

```sh
mkdir data
docker compose up -d
docker compose exec dockersync dockersync user add <name>
```

`user add` prints an account key. Enter the server address, the user name and the account key in the
plugin on each of your devices.

The server speaks plain HTTP on port 8470. Put it behind something that adds HTTPS before using it
from outside your home network, for example a Cloudflare Tunnel or a reverse proxy.

To use another port on the machine, change the first number of the mapping in `compose.yaml`, for
example `"9000:8470"`.

Proxies that limit the size of a request are fine (Cloudflare allows 100 MB on its free plan): the
plugin sends large files in parts.

### Settings

Set these under `environment` in `compose.yaml`.

| Variable | Default | Meaning |
|---|---|---|
| `DOCKERSYNC_HISTORY_DAYS` | `30` | Days of history a new vault keeps |
| `DOCKERSYNC_HISTORY_DAYS_MAX` | `365` | Most days of history a vault owner may choose |
| `DOCKERSYNC_MAX_FILE_MB` | `200` | Largest file, in MiB |
| `DOCKERSYNC_SHARE_URL` | not set | Public address of shared notes. Sharing is off without it |
| `DOCKERSYNC_MAX_CONNECTIONS` | `256` | Most connections open at once, on each port |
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

### On the internet

The server is meant to be reachable from outside, behind a proxy or tunnel that adds HTTPS. What it
does about strangers itself:

- **Guessing a key.** An account key is 256 random bits, so guessing one is hopeless. Wrong keys
  still lock sign-in for that user name: two are free, the third locks it for a minute, and every
  further one doubles that, up to an hour. The right key, or a day without a wrong one, starts
  over. Devices that are signed in are not affected, and neither are other users.
- **Slow and silent connections.** A connection has a minute to send its request, a minute to get
  it answered, and is closed after a minute of not being used. An upload may take as long as the
  file needs, but is given up after a minute in which nothing arrives. Each port serves 256
  connections at once and makes further ones wait.

What it leaves to the proxy in front:

- **HTTPS.** Without it, device tokens cross the network readable.
- **Floods.** The limits above keep the server standing and let it recover, but somebody who keeps
  opening connections can still crowd out your devices while they do. The server sees every visitor
  that comes through a proxy as that proxy, so it cannot tell one from another. Cloudflare, or a
  rate limit in your reverse proxy, can.

Somebody who knows your server's address and your user name can keep sign-in for that name locked
by sending wrong keys. It stops your next device from signing in, not the ones you have. Restarting
the server clears the locks.

If only you use the server, the quietest setup is not to publish port 8470 at all and reach it over
your home network or a VPN, with only the shared notes public.

### Sharing notes

The plugin can publish a note as a web page that anyone with the link can read. This is the one thing
that is not encrypted: the device renders the note and uploads the page, so the server holds it in
plain form, like any web page. Notes that are not shared stay encrypted as before.

Sharing is off until you give the server its public address:

```yaml
    ports:
      - "8470:8470"
      - "8471:8471"
    environment:
      DOCKERSYNC_SHARE_URL: "https://share.example.com"
```

Shared notes are served on port 8471 and nothing else is: the sync API is not reachable through it.
So the two ports can be exposed differently. A common setup with a Cloudflare Tunnel:

| Public address | Leads to | For |
|---|---|---|
| `share.example.com` | `http://dockersync:8471` | Anyone with a link |
| `sync.example.com` | `http://dockersync:8470` | Your devices. Or leave this one out and reach port 8470 over your home network or a VPN |

About the pages:

- A link is long and random, and pages ask search engines not to list them.
- Pages run no scripts and load nothing from other sites, except pictures a note itself links to.
- Links between notes work when both are shared. A link to a note that is not shared leads to a
  page that says so.
- Unsharing a note, or deleting it, takes the page down.

[`compose.hardened.yaml`](compose.hardened.yaml) runs the share pages in a second container that has
only the folder of published pages, read-only. Use it if the share address is open to the internet
and you want a fault in the public side to have nothing else within reach. It is used instead of
`compose.yaml`, not next to it, and holds both containers:

```sh
mkdir -p data/shares
docker compose -f compose.hardened.yaml up -d
docker compose -f compose.hardened.yaml exec dockersync dockersync user add <name>
```

Make `data/shares` before the first start. Docker would create a missing folder as root, and the
server could not write the pages into it. Set `DOCKERSYNC_SHARE_URL` in the file to your own address.

Saved as `compose.yaml` on the machine, the file needs no `-f compose.hardened.yaml` in any command.
Going from one file to the other later keeps everything: both use the same image and the same `data`
folder.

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
docker compose -f compose.dev.yaml up --build -d    # sync on http://127.0.0.1:8470, shares on :8471
docker compose -f compose.dev.yaml down
```

### Releasing

Set the version in `Cargo.toml`, run `cargo check` so `Cargo.lock` follows, move the changelog entries
under the new version, commit, and push a tag like `v0.1.0`. The release workflow builds the image for
amd64 and arm64, pushes it to `ghcr.io/reyarlena/obsidian-dockersync-server` as that version and as
`latest`, and publishes a release that lists the commits since the release before, grouped by type. It
stops before building when the tag is not the version in `Cargo.toml` or the changelog has no entries
under that version. `scripts/release-notes.sh HEAD` prints the notes a release of the current commit
would get.

## License

[MIT](LICENSE)

The share pages use the Geist typefaces, which come with the server under the
[SIL Open Font License](crates/server/assets/share/fonts/OFL.txt).
