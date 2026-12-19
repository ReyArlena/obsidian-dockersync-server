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
| 404 | `sharing_off` | The server has no public address for shared notes |
| 409 | `conflict` | The id already exists |
| 409 | `device_name_taken` | Another device of the user is signed in with this name |
| 413 | `too_large` | Upload larger than the server allows |
| 429 | `rate_limited` | Too many wrong account keys for this user name. `retry_after` in the error, and the `Retry-After` header, say in how many seconds to try again |
| 503 | `busy` | Too many live connections are waiting to sign in: try again in a moment |
| 507 | `quota_exceeded` | The account's storage limit is reached |

A request that takes too long is answered with `408` and no body. See [Limits](#limits).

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

If another device of the user is signed in with the same name (upper and lower case count as the
same), the answer is `409 device_name_taken` and no device is created. The client should let the
person choose another name, since the name is how devices are told apart in the device list, the
history of a file and the names of conflict copies. To sign in with the name anyway, send
`"allow_same_name": true`. A device that was signed out does not hold on to its name.

Wrong keys lock sign-in for that user name, and only for that name. Two are free. The third locks
it for a minute, and every further one doubles that: 2, 4, 8, 16, 32 minutes, then an hour each
time. While a name is locked every sign-in for it is answered with `429 rate_limited`, the right key
included, and trying does not make the lock longer. The right key, or a day without a wrong one,
starts the name over. A name that does not exist locks the same way, so the answer does not tell
whether a user exists. Locks are kept in memory: restarting the server clears them.

| Request | Answer |
|---|---|
| `GET /me` | User name, device id, `used_bytes`, `quota_bytes`, `max_file_bytes`, `history_days_max`, `share_url` (`null` when sharing is off) |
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
returns the bytes, and answers `Range` requests.

A file too large for one request, for example behind a proxy that limits request size, goes up in parts:

| Request | Does |
|---|---|
| `POST /vaults/{vault}/uploads` | Starts an upload: `{ "id": "…", "max_part_bytes": 67108864 }` |
| `PUT /vaults/{vault}/uploads/{id}/{index}` | Stores part `index` (from 0), body: the bytes. Sending a part again replaces it |
| `GET /vaults/{vault}/uploads/{id}` | `{ "parts": [{ "index": 0, "size": 8388608 }, ...] }`, what has arrived |
| `POST /vaults/{vault}/uploads/{id}` | Body `{ "parts": 3, "hash": "…" }`: joins parts 0 to 2 into a blob and answers like a plain upload. Refused, with the parts kept, if a part is missing or the SHA-256 of the whole differs |
| `DELETE /vaults/{vault}/uploads/{id}` | Gives the upload up |

Parts may arrive in any order and have any size up to `max_part_bytes`. The whole is held to the same
size and storage limits as a plain upload. An upload that is not finished within a day is removed.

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
Each change is accepted or rejected on its own, in the order given, with one allowance for paths: a
path counts as free when the file that has it leaves it somewhere in the same request. So files may
take each other's paths, as two notes do that swap names, provided their changes arrive together.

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

## Sharing

A shared note is a public web page. It is not encrypted: the device renders the note to HTML and
uploads the result. Sharing is on when the server has a public address for it (`share_url` in
`GET /me` is not `null`), otherwise these requests answer `404 sharing_off`.

| Request | Does |
|---|---|
| `GET /vaults/{vault}/shares` | `{ "shares": [share, ...] }` |
| `POST /vaults/{vault}/shares` | Starts sharing a file. Body `{ "file": id, "link": token }`. Answers the share, with `assets`. Asking again returns the same share |
| `GET /vaults/{vault}/shares/{file}` | The share of a file, with `assets` |
| `PUT /vaults/{vault}/shares/{file}/assets/{name}` | Stores a file the page embeds. The body is the raw bytes |
| `PUT /vaults/{vault}/shares/{file}` | Publishes or replaces the page |
| `DELETE /vaults/{vault}/shares/{file}` | Stops sharing and takes the page down |

```json
{
  "id": "Zk3vT0sV1x8o2Qe5mB7c9A",
  "file": "…",
  "link": "…",
  "version": 4,
  "digest": "…",
  "created_at": 1797548958026,
  "updated_at": 1797549178362,
  "url": "https://share.example.com/Zk3vT0sV1x8o2Qe5mB7c9A",
  "assets": ["0f3c…9a.png"]
}
```

- `id` is chosen by the server: 16 random bytes in URL-safe base64.
- `link` is the file's link token (see [FORMAT.md](FORMAT.md)). Links between notes point at it, not
  at a share id, so they need no rewriting when a note is shared or unshared.
- `version` is the version of the note the page was made from, 0 while nothing is published. A share
  with nothing published is not public. It records that the note is meant to be shared, and any
  device that has the note may publish it.
- `assets` are the embedded files the share has. A name is 32 lowercase hex characters, a dot and an
  extension of a picture, sound, video or PDF. Clients use the start of the SHA-256 of the bytes, so
  a file that is there already need not be uploaded again.

Publishing:

```json
{ "version": 4, "title": "Garden plan", "html": "<p>…</p>", "assets": ["0f3c…9a.png"], "digest": "…" }
```

- `html` is a fragment, the server puts the page around it. Inside it, an embedded file is addressed
  as `<share id>/a/<name>` and another note as `l/<link token>`, both relative.
- Every name in `assets` must have been uploaded. Embedded files not in the list are removed.
- `version` lower than the published one is answered with `409`, so a device that was slow to render
  cannot replace a newer page. The same version is accepted: an embedded note may have changed.
- `digest` is free for the client, up to 64 letters and digits. It is returned with the share, so a
  device can tell that a page it would publish is the one that is there.

Deleting a file ends its share. So does deleting the vault.

### The share site

Served on its own port, without sign-in, to anyone. It reads the published files and nothing else.

| Address | Serves |
|---|---|
| `/<share id>` | The page |
| `/<share id>/a/<name>` | An embedded file |
| `/l/<link token>` | Redirects to the page of the note the token belongs to, or says that the note is not currently shared |

Every answer forbids scripts, frames and forms with a `Content-Security-Policy`, and asks search
engines not to list it.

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
| `{ "type": "shares" }` | The list of shared notes changed: fetch it again |
| `{ "type": "pong" }` | Answer to `{ "type": "ping" }` from the client |
| `{ "type": "error", "code": "unauthorized" }` | Followed by the connection closing |

The server sends a WebSocket ping every 30 seconds, so proxies that drop silent connections keep it
open. The connection only says that something changed. The data always comes from `changes`.

A connection has 10 seconds to send its token, and at most 32 may be waiting to do so at once. One
more is refused with `503 busy` before it is upgraded.

## Limits

Both ports speak HTTP/1.1 only, and keep slow or silent clients from holding on to the server:

| Limit | Value |
|---|---|
| Connections open at once, on each port | 256 (`DOCKERSYNC_MAX_CONNECTIONS`). Further ones wait until one closes |
| Time to send the head of a request | 60 seconds, then the connection is closed |
| Time a connection may stay open between requests | 60 seconds |
| Time to answer a request | 60 seconds, then `408`. Not for uploads |
| Time an upload may go without a byte arriving | 60 seconds, then `400` |

A client should expect a connection it kept open to be closed, and send the request again.
