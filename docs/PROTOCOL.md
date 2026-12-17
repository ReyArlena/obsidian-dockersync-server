# Sync protocol, version 1

How the plugin talks to the server. All paths are below `/api/v1` on the sync port.

The server stores and orders encrypted data. It never merges and never picks a winner: a push is
accepted if it is based on the version the server has, and rejected otherwise. Clients resolve
conflicts. See [FORMAT.md](FORMAT.md) for what the encrypted values contain.

## Basics

- JSON bodies, UTF-8. Times are milliseconds since the Unix epoch.
- Ids (vault, file) are 32 lowercase hex characters. Blob hashes and path tags are 64.
- Every request except `GET /info` and `POST /devices` needs `Authorization: Bearer <device token>`.
- A vault that belongs to another user is answered with `404`, the same as one that does not exist.

Errors:

```json
{ "error": { "code": "not_found", "message": "vault not found" } }
```

| Status | Code | Meaning |
|---|---|---|
| 400 | `bad_request` | The request is not valid |
| 401 | `unauthorized` | Token missing, unknown or revoked: sign in again |
| 401 | `bad_credentials` | Wrong user name or account key |
| 404 | `not_found` | |
| 409 | `conflict` | The id already exists |
| 413 | `too_large` | Upload larger than the server allows |
| 429 | `rate_limited` | Too many failed sign-ins |
| 507 | `quota_exceeded` | The account's storage limit is reached |

## Versions of the protocol

`GET /info` (no sign-in):

```json
{ "name": "dockersync", "version": "0.1.0", "protocol": { "min": 1, "max": 1 } }
```

A client that speaks a version outside `min` to `max` must not sync, and should tell the user which
side to update.

## Signing in

Users are created on the server with `dockersync user add <name>`, which prints an account key.

`POST /devices`

```json
{ "user": "rey", "account_key": "dsk_...", "device_name": "Laptop" }
```

```json
{ "user": "rey", "device_id": 3, "token": "dsd_..." }
```

The device keeps the token and uses it from then on. The account key is not stored on the device.
After five wrong keys for a user name, sign-in for that name is refused for 15 minutes.

| Request | Answer |
|---|---|
| `GET /me` | User name, device id, `used_bytes`, `quota_bytes`, `max_file_bytes`, `history_days_max` |
| `GET /devices` | `{ "devices": [{ id, name, created_at, last_seen_at, revoked }], "current": 3 }`. Devices that were signed out are listed with `revoked: true` |
| `DELETE /devices/{id}` | Signs a device of the same user out. A device may sign itself out |

## Vaults

A vault belongs to one user. Its id is chosen by the client, because the id is part of what the
envelope is encrypted with.

| Request | Body | Answer |
|---|---|---|
| `POST /vaults` | `{ id, label, envelope }` | The vault |
| `GET /vaults` | | `{ "vaults": [...] }` |
| `GET /vaults/{vault}` | | The vault |
| `PATCH /vaults/{vault}` | `{ label?, history_days? }` | The vault |
| `DELETE /vaults/{vault}` | | Deletes the vault and its files |
| `GET /vaults/{vault}/key` | | `{ "envelope": {...} }` |
| `PUT /vaults/{vault}/key` | `{ envelope }` | Replaces the envelope (new passphrase) |

A vault:

```json
{ "id": "…", "label": "Notes", "seq": 42, "history_days": 30, "created_at": 1765000000000 }
```

`seq` is the vault's sequence number. Every accepted change raises it by one.

## File records

The server keeps the current version of every file, including deleted ones:

```json
{
  "id": "…",
  "version": 3,
  "seq": 42,
  "deleted": false,
  "path_tag": "…",
  "meta": "<base64, encrypted>",
  "blob": "<sha-256 of the encrypted content, null when deleted>",
  "size": 1234,
  "device": 3,
  "time": 1765000000000
}
```

- `version` counts the versions of this file, from 1.
- `seq` is the vault sequence number at which this version was accepted.
- `size` is the size of the blob.

## Pulling

`GET /vaults/{vault}/changes?since=<seq>&limit=<n>`

```json
{ "changes": [ record, ... ], "next": 42, "head": 57, "more": true }
```

Returns the files whose current version has `seq > since`, oldest first, at most `limit` (default and
maximum 1000). Call again with `since = next` while `more` is true.

A file that changes while a client is paging moves to a later page, so each file is seen in its newest
state. Records of deleted files are returned like any other.

Calling with `since = N` also tells the server that this device has everything up to `N`. The server
uses that to keep the versions a device may still need as the base of a merge.

## Pushing

Content first, then the change that refers to it.

`POST /vaults/{vault}/blobs`, body: the encrypted bytes.

```json
{ "hash": "…", "size": 1234 }
```

With an `X-Blob-Hash` header the upload is refused if its SHA-256 differs. `GET /vaults/{vault}/blobs/{hash}`
returns the bytes.

`POST /vaults/{vault}/batch`

```json
{
  "changes": [
    { "id": "…", "base_version": 2, "path_tag": "…", "meta": "…", "blob": "…", "size": 1234 },
    { "id": "…", "base_version": 5, "deleted": true, "path_tag": "…", "meta": "…" }
  ]
}
```

At most 500 changes. `base_version` is the version the client last saw, or 0 for a file that is new.
Each change is accepted or rejected on its own:

```json
{
  "results": [
    { "status": "ok", "id": "…", "version": 3, "seq": 43 },
    { "status": "conflict", "id": "…", "current": record },
    { "status": "path_taken", "id": "…", "other": record },
    { "status": "invalid", "id": "…", "message": "blob has not been uploaded" }
  ],
  "seq": 43
}
```

| Status | Meaning | What the client does |
|---|---|---|
| `ok` | Accepted as `version` | Remember the new base version |
| `conflict` | The file is not at `base_version`. `current` is the server's record, or `null` if it has none | Fetch `current`, merge or keep both, push again on the new base |
| `path_taken` | Another live file has this path tag | Treat as two files created at the same path |
| `invalid` | The change is malformed, or its blob was never uploaded | A bug or a lost upload: upload again |

Rules:

- A change with `deleted: true` has no blob. It is rejected like any other if the file has changed, so
  a delete never wins over an edit it has not seen.
- A change without `deleted` on a deleted file brings the file back.
- A rename is a change with a new `path_tag` and `meta`. The blob may stay the same.

If the answer to a push is lost, the client pushes again and gets `conflict`. When `current` has the
blob and metadata it just sent, the first push went through.

## History

| Request | Answer |
|---|---|
| `GET /vaults/{vault}/files/{file}/versions` | `{ "versions": [record, ...] }`, newest first, the kept versions of one file |
| `GET /vaults/{vault}/deleted` | `{ "files": [record, ...] }`, deleted files, most recent first |

Restoring is a normal push of the old content on the current base.

## Live updates

`GET /vaults/{vault}/live` upgrades to a WebSocket. Browsers cannot send headers with a WebSocket, so
the first message from the client carries the token:

```json
{ "type": "auth", "token": "dsd_..." }
```

| From the server | Meaning |
|---|---|
| `{ "type": "ready", "seq": 42 }` | Signed in. `seq` is where the vault is now |
| `{ "type": "change", "seq": 43 }` | The vault changed: pull. `seq` may be `null` if messages were dropped |
| `{ "type": "pong" }` | Answer to `{ "type": "ping" }` from the client |
| `{ "type": "error", "code": "unauthorized" }` | Followed by the connection closing |

The server sends a WebSocket ping every 30 seconds, so proxies that drop silent connections keep it
open. The connection only says that something changed. The data always comes from `changes`.
