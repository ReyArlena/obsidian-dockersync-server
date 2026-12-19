# Changelog

All notable changes to the Docker Sync server are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-19

### Added

- Sync API version 1 (`docs/PROTOCOL.md`) and encryption format version 1 (`docs/FORMAT.md`, with
  test vectors in `spec/vectors/v1.json`). Changes are announced to devices over a WebSocket.
- `dockersync user` commands to add, list and remove users, replace account keys, set storage limits,
  and list devices or sign them out.
- History: older versions and deleted files are kept for the vault's history period and thinned out
  as they age.
- `dockersync export` decrypts a vault to a plain folder without Obsidian, and `dockersync check`
  verifies that every stored file is present and undamaged.
- Sharing: published notes are served as web pages on a port of their own (8471) that has no access
  to the sync API, once `DOCKERSYNC_SHARE_URL` is set. Links between shared notes work.
  `dockersync serve-share` and `compose.hardened.yaml` run that side in a container of its own.
- Large files are uploaded in parts, and an interrupted upload carries on where it stopped. Downloads
  answer range requests.
- Wrong account keys lock sign-in for that user name only, for longer each time, up to an hour.
- Limits for a port that strangers can reach: timeouts for slow requests and unused connections, and
  a cap on open connections (`DOCKERSYNC_MAX_CONNECTIONS`). Both ports speak HTTP/1.1 only.
- Docker image for `linux/amd64` and `linux/arm64`, with `compose.yaml` as a starting point.
