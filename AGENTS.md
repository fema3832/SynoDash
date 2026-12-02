# AGENTS.md

Instructions for AI coding agents working on SynoDash.

Repository: <https://github.com/fema3832/SynoDash>

## What this is

SynoDash is a cross-platform Rust desktop client for Synology Download
Station. It uses eframe/egui for the UI, the Synology Web API over reqwest,
and SSH (ssh2) for DSM maintenance. License: MIT.

## Commands

- Build: `cargo build`
- Test: `cargo test --locked`
- Release build: `cargo build --release --locked`
- Run: `cargo run --release`

Linux build dependencies and the macOS OpenSSL setup are documented in
`README.md`.

## Project layout

- `src/main.rs` — everything today: config, API client, worker thread, SSH,
  UI and tests. Prefer small, focused changes; a module split is planned but
  not done yet.
- `build.rs` — embeds the Windows icon/resource only on Windows.
- `assets/icon.ico` — Windows icon.
- `assets/icon_128.rgba` — window icon.
- `assets/icon_preview.png` — README logo.
- `.github/workflows/deploy.yml` — builds Windows x86_64, Linux x86_64 and
  macOS aarch64, packages archives and publishes the `latest` release.
- `PLAN.md` — roadmap.
- `TODO.md` — actionable backlog.

## Platform rules

- Keep Windows-only code behind `#[cfg(windows)]`. Non-Windows stubs live in
  the `secret` module.
- Config directory: `config_dir()` handles `%APPDATA%`,
  `~/Library/Application Support` and `$XDG_CONFIG_HOME`.
- Folder opening: Explorer on Windows, `open` on macOS, `xdg-open` on Linux.
  Do not hardcode Windows paths in cross-platform code.
- Fonts: the app prefers Segoe UI on Windows and falls back to egui's default
  fonts elsewhere. Do not make font loading fatal.
- Password persistence is currently Windows Credential Manager only. Never
  write passwords to `config.json`.

## UI and i18n

- User-facing strings use `tr!` / `trf!` with both Hungarian and English text.
  Add both, never only one.
- Keep the light/dark palette in `Pal` and use the existing widget helpers.
- Match the existing shadcn-style visual language; do not introduce another
  UI framework.

## Security rules

- Never commit real NAS hostnames, usernames, IP addresses, tokens,
  credentials or personal identifiers.
- Use documentation IP ranges such as `192.0.2.10` and generic names such as
  `MYNAS` in examples.
- Never log passwords, session IDs, device tokens or SSH credentials.
- Keep self-signed certificate handling explicit; do not disable TLS
  verification by default.
- Host keys are verified after first use (`ssh_fp`); do not bypass this
  silently.

## Code style

- Rust 2021; match the surrounding style.
- Avoid large unrelated reformatting. Do not reformat `src/main.rs` wholesale.
- Add comments only where they explain non-obvious behavior.
- Keep worker-thread communication channel-based; do not block the UI thread
  with network or SSH calls.
- If artifact names change, update `README.md`, the workflow and the release
  body together.

## Definition of done

- `cargo test --locked` passes.
- The change builds on Windows locally or in CI.
- No secrets or personal data are added.
- User-facing changes are reflected in `README.md`, `PLAN.md` or `TODO.md`
  when relevant.
- Do not commit, push, rewrite history or force-push unless the user
  explicitly asks.
