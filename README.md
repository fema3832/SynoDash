# syno-dl – Synology Download Station client (Rust)

A small native-window program for managing Download Station on your NAS:
submit links/magnets, list downloads, pause / resume / remove each one,
open the download's folder, light and dark theme (shadcn-style UI).
The interface is available in **English and Hungarian** – switch with the
language button (English / Magyar) in the top right corner; the choice is saved.

Windows, Linux and macOS builds are produced by GitHub Actions.

## Downloading a release
Download the archive for your platform from the latest release and extract it:

- `syno-dl-windows-x86_64.zip` → `syno-dl.exe`
- `syno-dl-linux-x86_64.tar.gz` → `syno-dl`
- `syno-dl-macos-aarch64.tar.gz` → `syno-dl` (Apple Silicon)

On macOS the binary is unsigned, so the first launch may need
right-click → Open, or `xattr -dr com.apple.quarantine syno-dl`.

## Building from source
1. Install Rust: https://rustup.rs
2. In the project folder: `cargo build --release`
3. The program is `target/release/syno-dl` (`syno-dl.exe` on Windows).

Linux extra packages (Debian/Ubuntu):

```sh
sudo apt-get install libssl-dev pkg-config libxkbcommon-dev libwayland-dev \
  libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libgl1-mesa-dev
```

macOS extra packages:

```sh
brew install openssl@3 pkg-config
export OPENSSL_DIR="$(brew --prefix openssl@3)"
export PKG_CONFIG_PATH="$(brew --prefix openssl@3)/lib/pkgconfig"
```

## Usage
- NAS address: `192.0.2.10:5000` (HTTP) or `https://nas.example.com:5001`
- For a self-signed HTTPS certificate, tick the certificate-error option.
- With 2-step verification, enter the code on the first sign-in; the program then
  receives a device token and won't ask for a code on later starts.
- With "Remember me" ticked, the password is stored in the Windows Credential Manager
  (not in config.json) and the program signs in automatically on startup.
  On macOS/Linux password persistence is not implemented yet; the password is not saved.
- Otherwise the program only stores the address, the username, the UI language and the device token.
  The config file lives in:
  - Windows: `%APPDATA%\syno-dl\config.json`
  - macOS: `~/Library/Application Support/syno-dl/config.json`
  - Linux: `$XDG_CONFIG_HOME/syno-dl/config.json` (or `~/.config/syno-dl/config.json`)

## Per-row actions
- ⏸ **Pause** / ▶ **Resume**: only enabled when it makes sense in the current state.
- ⏹ **Stop**: after confirmation it removes the task from Download Station;
  the already downloaded files stay on the NAS (you can optionally delete them too).
- 📁 **Open folder**: opens the download folder in the system file manager.
  - Windows: opens the `\\NAS\share\folder` path in Explorer.
    This requires SMB file sharing to be enabled on the NAS (DSM: Control Panel → File Services → SMB)
    and Windows must be able to reach the NAS. If you access the NAS for file sharing under a different name
    than the web interface, enter it in the "Network folder" field (at sign-in or later with the "Settings" button):
    a host name (`MYNAS`), a share (`\\MYNAS\homes`) or a network drive letter (`Z:`). Mapping the drive is not required.
  - macOS/Linux: enter an absolute mount path (for example `/Volumes/nas` or `/mnt/nas`);
    if left empty, an `smb://NAS/share/...` URL is opened by the system file manager.

## Other tabs
- **NAS status**: load, memory, network, disk and temperature history charts, volumes and disks,
  Docker containers and S.M.A.R.T. data (queried over SSH).
- **Maintenance (SSH)**: DSM update check/download/install, package updates, custom commands.
  SSH must be enabled in DSM (Control Panel → Terminal & SNMP) and the account must be an administrator.

## Note
In DSM the Download Station package must be installed and running,
and the user needs permission to use the application.
