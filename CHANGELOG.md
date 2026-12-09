# Changelog

All notable changes to mailbench are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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
