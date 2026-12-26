# SynoDash Plan

## Vision

Make SynoDash the default lightweight desktop client for Synology Download
Station on Windows, macOS and Linux: native, fast, no browser tab and no
telemetry.

## Current state (0.1.x)

- Rust + eframe/egui desktop app with an English/Hungarian UI.
- Windows x86_64, Linux x86_64 and macOS Apple Silicon builds in CI.
- Download Station task management: add links/magnets, upload `.torrent` files,
  list, pause, resume, stop and delete tasks with optional files, open downloaded
  files, multi-select batch actions, completion notifications and a Windows tray
  icon; expandable task details (destination, username, URL, timestamps, ETA,
  files, trackers), editable task destination, saved destination folder, persistent
  chart history (`history.json`).
- NAS dashboard: load, memory, network, disk and temperature charts, volumes,
  disks, Docker containers and S.M.A.R.T. data.
- DSM maintenance over SSH: update checks, package upgrades, container
  actions and custom commands.
- Cross-platform config directories and folder opening.
- MIT licensed.

Known gaps:

- Password persistence is Windows-only.
- No Intel macOS build yet.
- macOS binary is unsigned.
- No package-manager distribution.
- `src/main.rs` is still monolithic.

## Milestones

### 0.1.x — distribution polish

- Add screenshots or a short demo GIF to the README.
- Publish SHA-256 checksums with each release.
- Decide whether to keep only the moving `latest` release or also publish
  versioned tags.
- Verify the Windows, Linux and macOS archives manually on clean systems.

### 0.2 — platform parity

- Password storage on macOS (Keychain) and Linux (Secret Service).
- Universal macOS binary (aarch64 + x86_64).
- Signed/notarized macOS build and optional Windows signing.
- Native packaging: AppImage, `.dmg`, winget and Homebrew.

### 0.3 — maintainability

- Split `src/main.rs` into modules: API, SSH, config, platform and UI.
- Add unit tests for path resolution, config paths and API parsing.
- Add integration tests against a mock DSM HTTP server.
- Improve error messages and retry behavior.

## Architecture direction

- Keep the UI thread responsive: network and SSH work stays on worker threads
  and communicates through channels.
- Keep platform-specific behavior behind `#[cfg(...)]` with a shared interface.
- Never store passwords in `config.json`.
- Keep the single-binary release model.

## Risks

- Synology API/DSM changes can break endpoints.
- SSH maintenance depends on DSM shell commands and administrator permissions.
- Unsigned macOS/Windows binaries trigger operating-system warnings.
- Self-signed certificate handling must stay explicit and user-controlled.

## Non-goals

- Replacing every DSM feature in the Download Station web UI.
- Cloud sync, accounts, telemetry or a hosted service.
- Bundling a browser engine.
