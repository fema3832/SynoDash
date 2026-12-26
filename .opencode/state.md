# Project state — SynoDash

## Stack / build / test
- Rust 2021 + eframe/egui 0.27.2 (wgpu/DX12 on Windows, wgpu on Linux/macOS), reqwest blocking, ssh2, serde_json, rfd.
- Build: `cargo build --locked`
- Test: `cargo test --locked`
- Release: `cargo build --release --locked` (may fail if `target\release\synodash.exe` is running; quit from tray or close it first).
- Main code: `src/main.rs` (monolithic; module split still planned).

## Architecture (short)
- Worker thread handles Synology Web API calls + SSH over mpsc channels with `Cmd` / `Event`.
- UI state lives in `App` in `src/main.rs`; config in `%APPDATA%\synodash\config.json`; chart history in `history.json` next to it.
- Windows tray icon (`tray-icon`) keeps app alive after window close; tray Quit exits. Non-Windows uses a stub.

## Decisions & pitfalls
- Torrent file upload uses `SYNO.DownloadStation2.Task` v2 on `entry.cgi` (multipart with file part named `torrent`); old v1 API is fallback.
- File Station folder browsing uses `SYNO.FileStation.List` v2 on `entry.cgi`.
- Changing task destination tries `SYNO.DownloadStation.Task` `edit` with version 3, then 2, then 1.
- Background polling runs slower (10 s) when unfocused so tray status/notifications still work; periodic metrics save every 15 s.
- Do not use `ctx.request_repaint_after` in this egui 0.27 setup for timers; a 1 s tick thread wakes the UI instead.
- Release artifact names in `README.md`, workflow and release body must stay in sync.

## Done (2026-12-26)
- Saved last destination folder in `config.json`; destination picker remembers last/opened folder and validates typed path with fallback notice.
- Added graphical destination folder picker; link/magnet + Add links boxed like torrent panel; torrent button renamed "Torrentek hozzáadása" / "Add torrents".
- Added edit destination for one task (expanded details) or selected tasks (selection bar).
- Persisted chart/metrics history to `history.json` (last hour, excluding per-task ephemeral series) with load on startup and unit test roundtrip.
- Added QoL: Enter submits login from any login field; Ctrl+Enter adds links; localized hint fix.
- Added Download Station `status_extra.error_detail` parsing/localized reason display; error tasks can be marked finished (`SYNO.DownloadStation2.Task.Complete`) or deleted keeping files.
- Note: renamed/moved torrent files cannot seed unless original paths/names are restored (or hardlinked); changing destination alone does not fix that.

## Next steps
- Release build after closing running `synodash.exe`; verify GitHub Actions Windows/Linux/macOS build.
- Consider longer/more history ranges if requested.
