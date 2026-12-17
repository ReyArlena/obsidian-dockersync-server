# Docker Sync server

The server for [Docker Sync](https://github.com/ReyArlena/obsidian-dockersync), a plugin that syncs
Obsidian vaults to a server you host yourself.

Work in progress. There is no release yet.

- One container, one data folder.
- End-to-end encrypted: the server stores ciphertext and never sees your notes, file names or keys.
- Can publish single notes as public web pages, on a separate port.

## Documentation

- [Encryption format](docs/FORMAT.md)
- [Sync protocol](docs/PROTOCOL.md)

## Development

```sh
cargo test
```

## License

[MIT](LICENSE)
