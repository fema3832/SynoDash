# Project state — SynoDash

## Stack / build / test
- Rust 2021 + eframe/egui 0.27.2 (wgpu/DX12 on Windows, wgpu on Linux/macOS), reqwest blocking, ssh2, serde_json, rfd.
- Build: `cargo build --locked`
- Test: `cargo test --locked`
- Release: `cargo build --release --locked` (close running `synodash.exe` first; tray-only exit should be fixed, otherwise kill process).
- Main code: `src/main.rs` (monolithic; module split still planned).
- Embedded Jellyfin script: `assets/jellyfin/fix_series_metadata.py` (`include_str!`, part of the build).

## Architecture (short)
- Worker thread handles Synology Web API / qBittorrent API / SSH over mpsc channels with `Cmd` / `Event`.
- UI state lives in `App` in `src/main.rs`; config in `%APPDATA%\synodash\config.json`; chart history in `history.json` next to it.
- Windows tray icon (`tray-icon`) hides the window on close. **Important:** while the egui viewport is hidden (`ViewportCommand::Visible(false)`), eframe stops calling `App::update`, so tray events cannot be polled there. Tray thread handles native Win32 `ShowWindow`/`SetForegroundWindow` for Show and direct `std::process::exit(0)` for Quit; it still sends `Action::Show` so the next update resets `hidden=false`.
- Download clients use separate speed-history keys: `dl:ds:down/up` (Download Station) and `dl:qb:down/up` (qBittorrent); legacy shared `dl:down/up` keys are dropped on load.

## Decisions & pitfalls
- Torrent file upload uses `SYNO.DownloadStation2.Task` v2 on `entry.cgi` (multipart, file part named `torrent`); old v1 API is fallback.
- File Station folder browsing uses `SYNO.FileStation.List` v2 on `entry.cgi`.
- Changing DS task destination tries `SYNO.DownloadStation.Task` `edit` with version 3, then 2, then 1.
- qBittorrent 5.3 Web API 2.16: `login` sets cookie `QBT_SID_<port>` (store full `name=value` pair); `torrents/add` sends `autoTMM=false` with optional `savepath`; `torrents/setLocation` for batch move; states mapped in `qb_status` (`stalledUP`/`uploading`→seeding, `stalledDL`/`downloading`→downloading, `pausedDL`/`stoppedDL`→paused, `pausedUP`/`stoppedUP`→finished).
- Do not use `ctx.request_repaint_after` in this egui 0.27 setup for timers; a 1 s tick thread wakes the UI instead.
- Release artifact names in `README.md`, workflow and release body must stay in sync.
- Homelab/infrastructure details (NAS/Debian/Proxmox, auto subdomain sync, credentials locations) are kept outside this repo. Do not add NAS-specific paths/secrets or `docker/` configs back into SynoDash.

## Done (2026-12-27)
- Saved last destination folder; graphical destination picker with remembered path and typed-path validation.
- Multi-select batch actions, selection bar, select all/clear; DS task error reason parsing/localized display; mark finished (`SYNO.DownloadStation2.Task.Complete`) or delete keeping files.
- Metrics history saved to `history.json` (last hour; ephemeral per-task series excluded), roundtrip test.
- qBittorrent integration: Settings (checkbox, WebUI URL, username, password in Windows Credential Manager), worker `Cmd::SetQb`, `QbClient` (login SID cookie, torrents/info, files, trackers, add form/multipart, start/stop with resume/pause fallback, delete, setLocation), client tabs Download Station / qBittorrent (`TaskSource`, `Cmd::SetSource`).
- Jellyfin metadata integration: generic embedded `assets/jellyfin/fix_series_metadata.py`; Maintenance tab card installs script to NAS over SSH stdin (backup `.bak_pre_install`, chmod 755) and runs `--apply --nfo --images --only-new [--jellyfin-config ...]` with sudo; `SshJob.stdin_data` writes after password + EOF.
- Task filtering (`TaskFilter`: All/Done/Unfinished; seeding counts as done) and sorting (`TaskSort`: Added, Name, Size, Downloaded, Completed, Progress, Speed, Time left; ascending/descending toggle; default Added descending).
- Task rows redesigned: 112 px rows; title + action icons on top line (right aligned); second line fixed columns badge / size / speed / ETA or Completed (right aligned); progress bar + %; bottom muted `Hozzáadva: …`; detail labels Hozzáadva/Befejezve; qB `eta` in `Task.eta` with size/speed fallback.
- UI alignment polish: "Mutatás" filters left and "Rendezés" combo (34px styled ComboBox) + direction arrow right-aligned; `flat_label` used for "Letöltéskezelő:" and "Feladatok"; selection row unwrapped; "Új letöltés" left/right boxes equal height with aligned primary buttons; selection bar aligned.
- Separate per-client transfer statistics chart (`Összes letöltés – qBittorrent/Download Station`) with client-specific keys/title/subtitle; verified switching clients shows separate history.
- Tray fix: "Kilépés/Quit" exits directly (previously hidden viewport never processed the queued action); "Show" uses native Win32 `ShowWindow`/`BringWindowToTop`/`SetForegroundWindow` from the tray thread then wakes egui. Tests 16/16 pass; release build/relaunch done.
- 2026-12-27 (deployment side, no SynoDash code change): qBittorrent WebUI can be exposed behind a reverse proxy; keep credentials in Windows Credential Manager; container hardening (`no-new-privileges`, `cap_drop: ALL`, narrowed volumes, memory limit) is recommended.
- README updated for features (filtering, sorting, per-client stats, added/ETA/completed in rows). Local homelab files are kept outside this repo.

## Done (2027-01-01)
- Auto-seeding: finished torrents (Download Station `finished`, qBittorrent `pausedUP`/`stoppedUP` mapped to `finished`) automatically start seeding once per session when they transition from an active download state; manual pauses and error-marked tasks are not overridden. Fixed expanded task speed chart keys (`t:<client>:<id>:down/up`) via shared `task_series_key` helper + test.
- `Kijelölés:` row stays visible while tasks are selected; `Kész` / `Nem kész` / `Mind` presets toggle: clicking the exact active preset again clears the selection (`toggle_selection_preset` + `selection_matches` + test).
- Task row metrics: progress summary (`1.2 GB / 4.0 GB · 2.8 GB left` while active, total size when done), popularity, ratio, uploaded amount on the collapsed row; ETA hidden for done tasks in row and detail; qBittorrent `ratio`/`popularity` parsed (with fallbacks), Download Station ratio computed and popularity from ratio/active time; tests for formatting/status mapping.

- Single instance (Windows, 2027-01-01): named mutex `Local\SynoDashSingleInstance` acquired in `main`; a second launch signals the auto-reset event `Local\SynoDashShowEvent` and finds the existing `SynoDash` window (retries up to 3 s), restores it from hidden/tray/minimized state and exits. A listener thread in the running instance waits on that event, restores the native window, sets `SHOW_REQUESTED`, and `App::update` clears `hidden` so the tray-hidden window repaints. Tray Show / left-click reuse `single_instance::focus_existing`. Responsive task row layout avoids speed/ETA overlap at the 680 px minimum width; Download Station popularity requires >= 1 h task age (unknown popularity is omitted instead of showing 0.00).
- Tracker tag system (2027-01-01): `tracker_display_name` strips scheme/port and generic subdomains (`tracker.huntorrent.net:8880` → `HunTorrent`, known names + title-cased fallback, IPs unchanged); `task_tracker_tags` deduplicates per task. Collapsed rows show a chip (`First +N` if multiple) and colored stats (`Popularity` blue, `Ratio` green, `Uploaded` amber; plain in expanded detail). "Mutatás" row has a tracker ComboBox filter (`Minden tracker`, `Csak rejtett trackerek` and `Csak engedélyezett trackerek` when a blacklist exists, + current tags, width 180 with hover explanation; a selected tag filter is kept even if a refresh temporarily returns no trackers; `hidden_tracker_filter_matches` shows tasks with any blacklisted tag, `Csak engedélyezett trackerek` / `Allowed trackers only` shows tasks with at least one non-blacklisted tag; state is a single `TrackerChoice` enum) and clears the selection on change; selection presets use `Outline` when active to differ from the `Primary` status filter. Filter row uses `task_sort_controls` helper and wraps sort to a second row via `narrow` (`available_width < 740`, or `< 870` when the torrent-only `Arány > 1` toggle is visible) to avoid overlap at 680 px. Ratio > 1 shows an `(>1)` marker on the collapsed row and plain detail row (the `✓` glyph rendered as tofu in the bundled fonts); `Arány > 1` toggle filters via `ratio_filter_matches` and clears the selection. `tracker_display_name` also ignores ccTLD second-level labels (`co`, `com`, `net`, `org`, `ac`, `gov`, `edu`). Search (`task_matches_search`) covers title, destination, tracker tags and tracker URLs. `Config.tracker_blacklist` (checkbox list in Settings built from current task tags + hidden tags; `normalize_tracker_blacklist` / `set_tracker_hidden`, case-insensitive) hides tags from the tracker dropdown only; row chips and search still show/find them. Collapsed row Uploaded segment also shows downloaded size (`Feltöltve: X / Letöltve: Y`) for comparison. Batch selection targets are computed with `eligible_ids` (mixed selections keep buttons enabled and skip ineligible tasks; "Összes folytatása" / Resume all includes seedable finished torrents).

## Next steps
- Verify GitHub Actions Windows/Linux/macOS build on next release.
- Optional: remove dead-code warning for unused `Action::Quit` variant after tray direct-exit change.
- Consider longer/more history ranges if requested; possible module split of `src/main.rs`.
- Offline/hidden tray polling: currently background polling pauses while viewport hidden (eframe skips updates); revisit if tray notifications while hidden are required.
