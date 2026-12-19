# Changelog

All notable changes to the Docker Sync server are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Encryption format version 1 (`docs/FORMAT.md`) with test vectors in `spec/vectors/v1.json`.
- Sync API version 1 (`docs/PROTOCOL.md`): users and devices, vaults, a change feed, pushes checked
  against the version the client saw, encrypted blobs, and a WebSocket that announces changes.
- `dockersync user` commands to add, list and remove users, replace account keys, set storage limits
  and sign devices out.
- Old versions are thinned out every hour: one per ten minutes for the last day, one per hour before
  that, until they are older than the vault's history period. Versions a device still needs to merge
  its changes are kept. Stored files nothing refers to are removed.
- `dockersync export` decrypts a vault to a plain folder without Obsidian.
- `dockersync check` verifies that every stored file is present and undamaged.
- Docker image for `linux/amd64` and `linux/arm64`, with `compose.yaml` as a starting point.
- The device list includes devices that were signed out, so the history of a file can name them.
- Sharing: a note can be published as a public page. Pages are served on a port of their own
  (8081) that has no access to the sync API, and only once `DOCKERSYNC_SHARE_URL` is set.
  `dockersync serve-share` and `compose.hardened.yaml` run that side in a container with nothing
  but the published pages.
- Links between shared notes, with a page for links to notes that are not shared.
- Files can trade paths in one push, so two notes can swap names.
- Large files can be uploaded in parts, so a proxy that limits request size is not in the way, and
  an interrupted upload carries on where it stopped. Downloads answer range requests.
- Wrong account keys lock sign-in for that user name only, for longer each time: two are free, the
  third locks it for a minute, and every further one doubles that, up to an hour. The answer says how
  long to wait. Wrong keys for one name, or for names that do not exist, never lock another user out.
- Signing in with the name of a device that is already signed in is answered with
  `device_name_taken`, so the plugin can ask for another name. The device can insist.
- Limits for a port that strangers can reach: a minute to send a request, a minute to get it
  answered, a minute a connection may sit unused, a minute an upload may stall, 256 connections at
  once on each port (`DOCKERSYNC_MAX_CONNECTIONS`), and 32 live connections waiting to sign in.
  Both ports speak HTTP/1.1 only.

### Fixed

- Container logs no longer contain terminal colour codes.
