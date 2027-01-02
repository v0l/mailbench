# Changelog

All notable changes to mailbench are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.3.1] - 2027-01-02

### Added
- `mailbench read <id> --png FILE` paints the HTML view of a message without a window.

### Fixed
- Tables in HTML mail are shown, including cells styled as blocks. A table with a crafted huge colspan, or many empty columns, no longer crashes or stretches the page.
- A full or lost GPU no longer crashes mailbench. The window is rebuilt, then drawn in software, and if that fails too a notification says why.
- A send the server rejects is not resent on the next sync.
- Log lines are no longer lost when the app closes or seals its log while another mailbench process, such as `mcp serve` or a CLI command, is writing it. Sealed log history is kept.
- HTML mail no longer loses everything below the logo when the page sets a full height, names a blocked tag inside a comment or style, or is split into several parts.

## [0.3.0] - 2026-12-30

### Added
- Copy accounts, settings and mail to another machine, from Settings, or with `mailbench share` (peers, pair, send, receive, open). The copy opens there with your password, and the pairing is sealed and remembered in the encrypted store.
- Import Thunderbird address books with `mailbench contacts import`.
- Mail rules and junk: `mailbench rules add`, list and remove, and `junk` and `not-junk` for a message.
- The CLI can delete, move and junk mail, reply to and forward a message with `send`, and save attachments with `save-attachments`.
- mailto: links open the composer with the address, subject and body filled in.
- Start at login and close to tray, both in Settings.
- A fault card on a sign in or fetch failure that retries and takes you back to the account.
- Right click a link in a message to copy it.

### Changed
- The app shows the real sync state instead of sample mail.
- Arriving mail no longer takes the selection away from you.
- Compose and reply put the cursor in the first field when they open.

### Fixed
- The window redraws as soon as mail syncs.
- Opening a message marks it read again, off the UI thread, and selection is much faster on a large mailbox.
- Opening a new or just sent mail shows the message instead of "Could not load this message".
- HTML only mail is quoted without stray blocks and spaces.
- Mail that carries no date now sorts and displays correctly.
- Mail removed by another client leaves the list as soon as the sync sees it.
- A dropped IMAP connection is retried and the message is fetched again.
- Sending refuses a recipient that has no address.
- The footer status stays on one line.
- Copying and opening a link work on Android.
- Opening an attachment on Android hands it to another app.

## [0.2.1] - 2026-12-22

### Added
- Debian packages are published to apt.v0l.io, and an Arch package is published to the AUR as mailbench-bin, which depends on the window libraries so a clean Arch install starts.
- The Linux archive now includes the desktop file and icon.
- The app keeps an encrypted rolling log in its data directory, with sync results, a resource line every minute and a marker for each run.
- Panics are logged with a backtrace, and `mailbench log since-crash` prints the log from the last panic or unclean exit, or says none is on record.
- `mailbench log path`, `tail`, `export FILE` and `level NAME` read and control the log.
- The number of log files kept is the `log.keep` setting, and the size at which files rotate is worked out from a measured sync.

## [0.2.0] - 2026-12-11

### Added
- Optional Nostr profile avatars, off by default and switched on in settings.
- Bundled CJK and emoji fonts, so Chinese, Japanese, Korean and emoji text shows correctly on every platform.
- Continuous integration now builds and tests every push and pull request on Linux, macOS and Windows, and checks the Android build.

### Changed
- Sends that the server rejects are now kept as failed, and you can edit, retry or discard them.
- The large mailbox view stays smooth in debug builds.

### Security
- The MCP audit log is now encrypted on disk.
- URLs that a mail asks the app to fetch are only fetched when they point to public addresses.
- Refreshing an OAuth login is now done once at a time, even when several backend processes need a new token.

### Fixed
- OAuth refresh failures are now reported with a clearer kind of error.

## [0.1.0] - 2026-12-02

### Added
- Encrypted mail client with IMAP and SMTP, threads, search, unified inbox, CLI and agent skill.
- Release builds for Linux (tar.gz and deb), macOS (ad-hoc signed dmg) and Windows (zip and msi), each with the CLI and the agent skill.
- Update checker in settings, reading GitHub releases.
- Android: attach files and save attachments through the system document picker, and new-mail notifications from a foreground sync service with a per-account switch.
