# mailbench

A keyboard-first desktop mail client, part of the [bench suite](https://github.com/v0l/bench-suite). It is meant to replace Thunderbird for daily mail.

![Inbox](docs/screens/inbox.png)

- Every byte on disk is encrypted: messages, attachments, the search index, credentials and settings. The data key is unlocked by your OS keychain or a password. See [docs/storage.md](docs/storage.md).
- Messaging backends plug in behind one trait. IMAP (IDLE, CONDSTORE, STARTTLS and TLS) and SMTP (PLAIN, LOGIN and XOAUTH2) come first, and Nostr NIP-17 private DMs sit beside them. See [docs/backends.md](docs/backends.md).
- An IM style chat scaffold (rooms, groups, outbox, fake backend, a contract test for future backends) sits behind a developer setting. See [docs/chat.md](docs/chat.md).
- Three panes: accounts and folders, a dense message list, and a reader. Remote images are blocked until you load them.
- Paste or drop an image into the composer to send it inline. See [docs/inline-images.md](docs/inline-images.md).

## Running it

```
cargo run --release
./target/release/mailbench
./target/release/mailbench --demo
```

The first start asks how to protect your mail (system keychain, a password, or both), then asks for your first account. Type the address and press detect: settings come from the provider autoconfig, the Mozilla ISP database, DNS SRV records or a Google/Microsoft guess. Test the connection, then save and sync. `--demo` shows sample mail and touches nothing.

Sign in with Google or Microsoft needs an OAuth client id at build or run time (`MAILBENCH_GOOGLE_CLIENT_ID`, `MAILBENCH_MICROSOFT_CLIENT_ID`, optional `..._CLIENT_SECRET`). Without one, use an app password.

Data lives in one encrypted file, `~/.local/share/mailbench/mail.db` on Linux (the platform data dir elsewhere, or `$MAILBENCH_DATA/mail.db`). To reset everything, quit the app and delete that file. The keychain entry (service `mailbench`) is then unused and can be removed with your keychain tool.

## Command line

```
mailbench list --unread --json
mailbench read <id> --text
mailbench search "from:acme has:attachment" --json
mailbench send --to a@b.c --subject Hi --body-file note.txt
mailbench send --reply <id> --body-file answer.txt
mailbench send --forward <id> --to a@b.c
mailbench archive|flag|mark-read|unread <id>...
mailbench junk|not-junk <id>...
mailbench move <id>... --to FOLDER
mailbench delete [--forever] <id>...
mailbench save-attachments <id> --dir DIR
mailbench rules add --from TEXT --to TEXT --subject TEXT --move FOLDER --flag --mark-read
mailbench rules list
mailbench rules remove <rule-id>
mailbench log path|tail|export FILE|level NAME
mailbench config get|set KEY VALUE|export FILE|import FILE
mailbench contacts import THUNDERBIRD_PROFILE_DIR
mailbench share peers            # list machines waiting to receive on this network
mailbench share pair <name|ip:port>   # pair with a receiving machine
mailbench share receive          # on the new machine
mailbench share send <name|ip:port>   # on the old one, needs a store password
mailbench share open             # open a copy that has already arrived
```

The CLI opens the same encrypted store as the app (WAL, so both can run at once). It unlocks with the keychain, then `MAILBENCH_PASSWORD`, then a prompt. The agent skill is in `skills/mailbench/SKILL.md`.

## Logging

The log goes to `log.plain` in the data dir while the app runs and is sealed (XChaCha20Poly1305, key held in the encrypted store) on exit, appended to `log.sealed` and rotated into `log.N.sealed` when full. Writing and sealing hold a lock on `log.lock`, so running `mailbench` processes lose no lines to each other. A file that does not open is skipped with a warning. Files rotate at 8 measured syncs (one sync writes about 630 bytes, budgeted at 128 KiB) and the kept count is the `log.keep` setting, defaulting to 32 syncs of history. It is encrypted like everything else on disk because a mail client's diagnostics carry addresses and server names, and the non-goal list forbids plain text at rest. The level comes from `MAILBENCH_LOG` (error, warn, info, debug, trace) or `mailbench log level`, and the store overrides it at the next start. Message bodies, addresses beyond a hash, passwords, OAuth tokens and credential headers never reach a log line; `tests/log_canary.rs` and `tests/log_canary_nostr.rs` prove it over live IMAP, SMTP and nostr traffic, and async-imap's own wire tracing (which contains the LOGIN password) is switched off by target.

The file part uses log4rs, chosen over the alternatives below for size rotation with a kept count and a maintained release line. The `log` facade stays the interface, so the sink can change without touching call sites.

| crate | licence | last release | platforms | build cost |
|---|---|---|---|---|
| log4rs 1.4 | Apache-2.0/MIT | Sep 2025 | Linux, macOS, Windows, Android | medium, pulls serde and chrono |
| tracing-appender 0.2 | MIT | Dec 2026 | all, but time based rotation only | low, but needs the tracing tree |
| fern 0.7 | Apache-2.0/MIT | Dec 2024 | all | low, but no rotation at all |

log4rs wins on rotation by size with a kept count, which is what the rules ask for; tracing-appender rotates by time and fern does not rotate.

A `mailbench.toml` in the data dir seeds the store once: `log_level`, `[prefs]`, `[agents]` and `[[accounts]]` (id, address, hosts and ports; never a password). After it is applied the file is renamed `mailbench.toml.seeded` and the encrypted store is the only source of truth; the GUI never writes settings back to the file.

## Agents over MCP

mailbench can run a local MCP server (Streamable HTTP, 127.0.0.1 only, bearer token) so an agent can search, read and draft mail. It is off by default, you choose which accounts agents may see, and agents only create drafts unless you allow sending per account. Turn it on in Settings, agents, or run `mailbench mcp serve`. See [docs/mcp.md](docs/mcp.md).

## Keys

| key | does |
| --- | --- |
| `j` `k` | move through the list |
| `Enter` | open |
| `e` | archive |
| `r` / `a` / `f` | reply, reply all, forward |
| `s` | snooze |
| `x` | flag |
| `c` | compose |
| `/` | search |
| `g a`, `g i` | go to archive, go to inbox |
| `Esc` | back |

## Build

```
cargo run --release
```

The backend tests start Greenmail and Dovecot in Docker:

```
cargo test
```

## Design

The design plan and the three concepts it was chosen from are in [docs/design.md](docs/design.md) and [docs/concepts/](docs/concepts/).

## Licence

GPL-3.0-only. The fonts in `assets/` (IBM Plex Sans, and Noto CJK and Noto Emoji subsets used as fallbacks) are under the SIL Open Font License, see `assets/FONTS.md`.

## Releasing

A release is a pushed `v*` tag. `.github/workflows/release.yml` checks the tag against the Cargo version and `CHANGELOG.md`, then builds:

- Linux x86_64 and arm64: `.tar.gz` and `.deb`
- macOS arm64: `.tar.gz` and an ad-hoc signed `.dmg`
- Windows x86_64: `.zip` and `.msi`
- Android arm64: a signed `.apk`, built by the `android` job

Each archive holds the `mailbench` binary (GUI and CLI are the same binary), `README.md`, `LICENSE` and `skills/`. Every artifact has a `.sha256` file, and the release also carries a source archive and `SHA256SUMS`. A `workflow_dispatch` run with a `tag` input builds everything and publishes nothing. On a tag push the release job also publishes the `.deb` files to apt.v0l.io and the Arch package to the AUR as mailbench-bin. Settings has a check for updates button that reads the GitHub releases.

`.github/workflows/ci.yml` runs on pushes to main and on pull requests: build and unit tests on Linux, macOS and Windows, then `cargo fmt --check`, clippy and the full test suite on Linux, and a `cargo ndk check` of the Android target.
