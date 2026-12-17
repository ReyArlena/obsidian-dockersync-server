# Encryption format, version 1

How a Docker Sync vault is encrypted. The plugin (TypeScript) and this repository (Rust, `crates/format`)
implement the same format. Both are checked against the test vectors in `spec/vectors/v1.json`.

The server never holds a key. Everything below happens on the user's devices, or in the `export`
command when the user gives it the passphrase.

## What is protected

- File contents and file paths.
- The vault key, by a passphrase the server never receives.

The server can see: how many files a vault has, their encrypted sizes, when they change, which files
change together, and everything in notes the user chose to share publicly.

Not covered:

- A server that withholds changes or serves an older version of a file. Versions are not bound into
  the ciphertext.
- A compromised device, which holds the vault key.

## Building blocks

| Purpose | Algorithm |
|---|---|
| Key from passphrase | Argon2id, version 0x13 |
| Key derivation | HKDF-SHA256, empty salt |
| Encryption | AES-256-GCM, 12 byte nonce, 16 byte tag |
| Tags | HMAC-SHA256 |

Ids (vault id, file id) are 16 random bytes, written as 32 lowercase hex characters. Where an id is
used in a derivation or as associated data, it is the 16 raw bytes.

Base64 is the standard alphabet with padding.

## Keys

The **vault key** is 32 random bytes, made on the first device.

Sub-keys are `HKDF-SHA256(ikm = vault key, salt = empty, info = "dockersync/v1/" + label)`, 32 bytes each:

| Label | Use |
|---|---|
| `meta` | Encrypts file metadata |
| `content` | Parent of the per-file content keys |
| `tag` | HMAC key for content tags |
| `path` | HMAC key for path tags |
| `link` | HMAC key for share link tokens |

The **content key of a file** is
`HKDF-SHA256(ikm = content sub-key, salt = empty, info = "dockersync/v1/file/" + file id bytes)`.

## Passphrase and envelope

The passphrase is six words chosen at random by the plugin from the EFF large wordlist (7776 words,
about 77 bits). Before use it is normalised: split on every character that is not an ASCII letter,
lowercase the words, join them with single spaces.

The wrapping key is `Argon2id(password = normalised passphrase, salt, m, t, p)`, 32 bytes. The default
cost is 32 MiB, 3 passes, 1 lane. The cost and the 16 byte salt are stored in the envelope, so they can
be raised later.

The vault key is encrypted with the wrapping key. Associated data: `"dockersync/v1/vault-key"` followed
by the vault id bytes.

The result is the **envelope**, the only key material the server stores:

```json
{
  "v": 1,
  "kdf": { "alg": "argon2id", "m": 32768, "t": 3, "p": 1, "salt": "<base64>" },
  "wrap": { "alg": "aes-256-gcm", "nonce": "<base64>", "ct": "<base64 of ciphertext and tag>" }
}
```

A wrong passphrase fails the tag check. The server only hands the envelope to a signed-in device of the
vault's owner.

## File content (blob)

```
"DSB1"                4 bytes
chunk size            4 bytes, little endian, plaintext bytes per chunk (default 1048576)
chunk 0, chunk 1, ...
```

Each chunk is `nonce (12) | ciphertext | tag (16)`, encrypted with the file's content key and a random
nonce. Every chunk but the last holds exactly `chunk size` bytes of plaintext. The last holds the rest,
which may be a full chunk. An empty file is one chunk with no plaintext.

Associated data of a chunk: `file id (16) | chunk index (4, little endian) | last (1)`, where `last` is
1 for the final chunk and 0 otherwise. A reader treats the chunk that ends the blob as the last one, so a
blob with chunks removed from the end, reordered, or taken from another file fails the tag check.

The server stores a blob under the SHA-256 of these bytes.

## Metadata

```json
{ "path": "Folder/Note.md", "mtime": 1765000000000, "size": 19, "tag": "<content tag>" }
```

- `path`: path inside the vault, `/` separators.
- `mtime`: modified time, milliseconds since the Unix epoch.
- `size`: plaintext size in bytes.
- `tag`: content tag.

Readers keep fields they do not know.

The JSON is encrypted with the `meta` sub-key. Associated data: `"dockersync/v1/meta"` followed by the
file id bytes. On the wire it is `base64(nonce | ciphertext | tag)`.

## Tags and tokens

- **Content tag**: `HMAC-SHA256(tag sub-key, plaintext)`, lowercase hex. Two versions with the same tag
  have the same content.
- **Path tag**: `HMAC-SHA256(path sub-key, UTF-8 of the normalised path)`, lowercase hex. The path is
  normalised to Unicode NFC and lowercased first. The server stores the tag and refuses a second live
  file with the same one. It learns that two versions share a path, and nothing else. Only clients
  compute path tags.
- **Link token**: the first 16 bytes of `HMAC-SHA256(link sub-key, file id bytes)`, lowercase hex. Share
  pages link to other notes through it.
