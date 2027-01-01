<a id="readme-top"></a>

<div align="center">
  <img src="assets/icon_preview.png" alt="SynoDash icon" width="96" height="96">

  <h1>SynoDash</h1>

  <p>
    A native, cross-platform Synology Download Station client.
    <br />
    Manage downloads, watch NAS health and run DSM maintenance from one desktop app.
  </p>

  <p>
    <a href="../../releases/latest"><strong>Download the latest release »</strong></a>
    <br />
    <br />
    <a href="../../issues">Report a bug</a>
    ·
    <a href="../../issues">Request a feature</a>
    ·
    <a href="#usage">Usage</a>
  </p>

  <p>
    <img src="https://github.com/fema3832/SynoDash/actions/workflows/deploy.yml/badge.svg" alt="Build status" />
    <img src="https://img.shields.io/github/v/release/fema3832/SynoDash?style=flat-square" alt="Latest release" />
    <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-blue?style=flat-square" alt="Platforms" />
    <img src="https://img.shields.io/badge/Rust-2021-orange?style=flat-square&logo=rust" alt="Rust 2021" />
    <img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT License" />
  </p>
</div>

> **Project status:** early (0.1.x). Windows is the primary development target.
> Linux and macOS builds and tests pass in CI, but password persistence is currently Windows-only.

<details>
  <summary>Table of Contents</summary>
  <ol>
    <li><a href="#about-the-project">About The Project</a></li>
    <li><a href="#features">Features</a></li>
    <li><a href="#built-with">Built With</a></li>
    <li><a href="#download">Download</a></li>
    <li><a href="#getting-started">Getting Started</a></li>
    <li><a href="#usage">Usage</a></li>
    <li><a href="#configuration">Configuration</a></li>
    <li><a href="#roadmap">Roadmap</a></li>
    <li><a href="#contributing">Contributing</a></li>
    <li><a href="#license">License</a></li>
    <li><a href="#disclaimer">Disclaimer</a></li>
    <li><a href="#acknowledgments">Acknowledgments</a></li>
  </ol>
</details>

## About The Project

SynoDash is an unofficial desktop client for **Synology Download Station**. It gives you a native window instead of a browser tab for the everyday tasks around your NAS: adding downloads, pausing or removing them, checking the NAS health, and running DSM maintenance commands over SSH.

The UI is built with Rust and [egui/eframe], works on Windows, Linux and macOS, and is available in **English and Hungarian**.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Features

- **Download management** - add links and magnet URIs, upload `.torrent` files (file picker or drag and drop), list tasks with filtering (All / Done / Unfinished, an **Arány > 1** / **Ratio > 1** toggle for well-seeded torrents, plus a tracker tag dropdown built from the current tasks' tracker domains, e.g. `tracker.huntorrent.net:8880` → **HunTorrent**; in Settings a checkbox list lets you choose which trackers appear in that dropdown, the dropdown also offers **Hidden trackers only** / **Allowed trackers only** to show just tasks whose trackers are on the hidden list or only tasks with an enabled tracker, and the search box matches tracker tags and URLs too) and sorting (added, name, size, downloaded, completed, progress, speed, time left), pause / resume / stop, delete tasks with or without their files, move selected tasks (batch destination change), open downloaded files directly from the task's file list, and multi-select tasks for batch actions. Works with **Download Station** by default, or with **qBittorrent** (Web API) when enabled in Settings.
- **qBittorrent mode** - enter the qBittorrent WebUI URL, username and password in Settings (the password is stored in the Windows Credential Manager, not `config.json`). Destinations are mapped to `/volume1/<share>/...` paths for the qBittorrent container; the NAS path mapping must match the container volumes. Download Station and qBittorrent keep separate transfer-speed statistics/history (`dl:ds:*` / `dl:qb:*` keys in `history.json`).
- **Notifications and tray icon** — a desktop notification appears with the name of each finished download, and the Windows system tray icon shows active download counts/speeds plus quick show / pause all / resume all / quit actions. Closing the window keeps SynoDash running in the tray; use the tray's **Quit** action to exit. On Windows only one instance can run: launching SynoDash again brings the existing window back from the tray instead of opening a second copy.
- **Live progress and task details** — each task row shows the title with action buttons, status badge, progress summary (`1.2 GB / 4.0 GB · 2.8 GB left` while downloading, total size once finished), speed, ETA (hidden when the task is done), popularity, ratio (with an `(>1)` marker once it exceeds 1.0) and uploaded amount paired with the downloaded size (`Feltöltve: … / Letöltve: …`) for quick comparison (color-coded in the collapsed row with WCAG AA contrast; the expanded details show the values in plain text, with the `(>1)` ratio marker kept), a tracker tag chip derived from the tracker domain, a progress bar and the added date, so you can scan the list without expanding; expand any task to see its destination folder, username, source URL, torrent files and tracker statuses with domain tags (with a per-task speed chart). Finished torrents start seeding automatically once per session when they transition to finished (Download Station or a completed-but-stopped qBittorrent torrent). The `Kijelölés` (Select) row stays visible while a selection exists: clicking the active `Kész` / `Nem kész` / `Mind` preset again clears the selection. The last hour of chart history is saved to `history.json` and restored on the next launch.
- **Destination management** — the destination folder for new downloads is remembered in `config.json`; existing tasks (one or several) can have their destination changed from the task details or the multi-select bar, with the graphical NAS folder picker.
- **NAS dashboard** — load, memory, network, disk and temperature history charts, volumes, disks, Docker containers and S.M.A.R.T. data.
- **DSM maintenance** - DSM update check / download / install, package upgrades, container actions and custom SSH commands (the last custom command is remembered in `config.json`).
- **Jellyfin metadata** - the Maintenance tab can install the bundled `fix_series_metadata.py` (renames movies/series to Jellyfin names, creates NFO/images, and updates qBittorrent via its APIs while seeding) into a configured NAS library folder and run it there with `--apply --nfo --images --only-new`.
- **2-step verification support** — a device token is stored after the first sign-in, so you do not need to enter a code every time.
- **Native theme** — light and dark shadcn-style UI.
- **English / Hungarian** UI, switchable at runtime.
- **Open download folders** — in Explorer on Windows, Finder on macOS, or the default file manager on Linux (over SMB or a mounted path).
- **Single-file binaries** — no installer required; releases are clean `.zip` / `.tar.gz` archives.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Built With

| Technology | Used for |
|---|---|
| [Rust] | Application language |
| [eframe / egui] | Native window and UI |
| [reqwest] | Synology Web API calls |
| [serde] + [serde_json] | Config and API data |
| [ssh2] | DSM maintenance over SSH |
| [chrono] | Timestamps and charts |

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Download

Grab the archive for your platform from the [latest release](../../releases/latest):

| Platform | Architecture | Archive |
|---|---|---|
| Windows | x86_64 | `synodash-windows-x86_64.zip` |
| Linux | x86_64 | `synodash-linux-x86_64.tar.gz` |
| macOS | Apple Silicon | `synodash-macos-aarch64.tar.gz` |

Extract the archive and run the `synodash` binary (`synodash.exe` on Windows).

> **macOS note:** the binary is not signed yet. If macOS blocks the first launch, use
> right-click → Open, or run `xattr -dr com.apple.quarantine synodash`.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Getting Started

### Prerequisites

- A Synology NAS with **Download Station** installed and running.
- A DSM account with permission to use Download Station.
- Optional: SSH enabled in DSM (Control Panel → Terminal & SNMP) for the Maintenance tab.
- Optional: SMB file sharing enabled if you want to open download folders.
- For building: [Rust](https://rustup.rs).

### Build from source

```sh
git clone https://github.com/fema3832/SynoDash.git
cd SynoDash
cargo build --release
```

The binary is `target/release/synodash` (`synodash.exe` on Windows).

**Linux extra packages (Debian/Ubuntu):**

```sh
sudo apt-get install libssl-dev pkg-config libxkbcommon-dev libwayland-dev \
  libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libgl1-mesa-dev
```

**macOS extra packages:**

```sh
brew install openssl@3 pkg-config
export OPENSSL_DIR="$(brew --prefix openssl@3)"
export PKG_CONFIG_PATH="$(brew --prefix openssl@3)/lib/pkgconfig"
```

Then run it directly:

```sh
cargo run --release
```

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Usage

1. Enter the NAS address, username and password, then sign in.
   - HTTP example: `192.0.2.10:5000`
   - HTTPS example: `https://nas.example.com:5001`
   - For a self-signed HTTPS certificate, enable the certificate-error option.
2. With 2-step verification, enter the code on the first sign-in. SynoDash stores the returned device token and will not ask again.
3. Use the **Downloads** tab to manage tasks:

   - **Add** — paste links or magnet URIs and click **Add links**, or choose `.torrent` files (or drag them onto the window) and click **Upload torrents**. The destination folder can be typed or chosen with the graphical **Browse…** folder picker (NAS shared folders and subfolders). The picker remembers the last opened/selected folder during the session, and if a typed destination exists it opens directly in that folder; otherwise it falls back to the last/root folder with a notice.
   - **Details** — click a task row to expand its destination folder, username, URL, timestamps, estimated time left, contained files, tracker statuses and the exact Download Station error reason when a task has failed (plus the live speed chart while active). Errored torrents whose files were renamed/moved can be marked finished or deleted while keeping the files.
   - **Multi-select** - tick the checkbox on several tasks (or use the quick **Finished** / **Unfinished** / **All** selectors) to pause, resume/seed ("Feltöltés") or delete them together. Mixed selections work: each batch button stays enabled while at least one selected task is eligible and the action is applied only to those eligible tasks (e.g. finished torrents start seeding while already seeding or unfinished ones are skipped).
   - ⏸ **Pause** / ▶ **Resume** — only enabled when valid for the current task state.
   - ⏹ **Stop** — removes the task from Download Station after confirmation. Downloaded files stay on the NAS unless you choose to delete them.
   - 📁 **Open folder** — opens the download folder in the system file manager.
   - ↗ **Open file** — in the expanded task details, every already-downloaded file row has an open button that launches it in its default application.
   - **Tray icon (Windows)** — hover for a compact active-download/speed summary; left click shows the window, right click offers pause all / resume all / quit. Closing the main window hides it to the tray instead of exiting; use **Quit** in the tray menu to fully exit.

4. Use the **NAS status** tab for load, memory, network, disk and temperature charts, volumes, disks, Docker containers and S.M.A.R.T. data.
5. Use the **Maintenance** tab for DSM update checks, package upgrades, container actions and custom SSH commands.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Configuration

SynoDash stores only non-secret settings (address, username, language, theme, SSH port, host-key fingerprint, the last destination folder and the optional qBittorrent WebUI URL/username) in `config.json`, plus the last hour of chart history in `history.json` next to it:

| Platform | Config file |
|---|---|
| Windows | `%APPDATA%\synodash\config.json` |
| macOS | `~/Library/Application Support/synodash/config.json` |
| Linux | `$XDG_CONFIG_HOME/synodash/config.json` (or `~/.config/synodash/config.json`) |

With **Remember me** ticked on Windows, the password is stored in the Windows Credential Manager, not in `config.json`. The 2-step verification device token (if the NAS issued one) is also stored in the Windows Credential Manager; a legacy `did` field in an existing `config.json` is migrated automatically on startup. Secret persistence is not implemented on macOS/Linux yet; passwords and device tokens are not saved there.

### Opening folders

- **Windows:** enter a host name (`MYNAS`), a share (`\\MYNAS\homes`) or a network drive letter (`Z:`). Mapping the drive is not required.
- **macOS/Linux:** enter an absolute mount path such as `/Volumes/nas` or `/mnt/nas`. If left empty, an `smb://NAS/share/...` URL is opened by the system file manager.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Roadmap

- [x] Windows, Linux and macOS CI builds
- [x] English / Hungarian UI
- [x] Light and dark themes
- [x] Download Station task management
- [x] NAS status dashboard, Docker and S.M.A.R.T.
- [x] SSH-based DSM maintenance
- [ ] Password storage on macOS and Linux
- [ ] Universal macOS binary (Apple Silicon + Intel)
- [ ] Signed / notarized macOS builds
- [ ] Packaging: AppImage, `.dmg`, winget
- [ ] Screenshots and short demo GIF
- [ ] Automated integration tests against a DSM test instance

See the [open issues](../../issues) for a full list of proposed features and known issues.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Contributing

Contributions are welcome. If you have an idea, open an issue first so we can discuss the approach.
See [PLAN.md](PLAN.md) for the roadmap and [TODO.md](TODO.md) for the current backlog.

1. Fork the project.
2. Create a feature branch: `git checkout -b feature/amazing-feature`.
3. Make your changes and run `cargo test`.
4. Commit: `git commit -m "Add amazing feature"`.
5. Push and open a pull request.

Please keep changes focused and follow the existing code style. Do not commit credentials, NAS hostnames or personal config files.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## License

Distributed under the MIT License. See [`LICENSE`](LICENSE) for the full text.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Disclaimer

SynoDash is an unofficial community project. It is not affiliated with, endorsed by or supported by Synology Inc. “Synology”, “DSM” and “Download Station” are trademarks of Synology Inc.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Acknowledgments

- [Synology Download Station](https://www.synology.com/en-global/dsm/packages/DownloadStation) for the API this client talks to.
- [egui / eframe](https://github.com/emilk/egui) for the immediate-mode GUI toolkit.
- [othneildrew/Best-README-Template](https://github.com/othneildrew/Best-README-Template) and [matiassingers/awesome-readme](https://github.com/matiassingers/awesome-readme) for README structure and inspiration.
- Everyone who reports bugs and tests SynoDash on their own NAS.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

<!-- Links -->
[Rust]: https://www.rust-lang.org/
[eframe / egui]: https://github.com/emilk/egui
[reqwest]: https://github.com/seanmonstar/reqwest
[serde]: https://serde.rs/
[serde_json]: https://github.com/serde-rs/json
[ssh2]: https://github.com/alexcrichton/ssh2-rs
[chrono]: https://github.com/chronotope/chrono
