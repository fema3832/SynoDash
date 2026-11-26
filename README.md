# syno-dl – Synology Download Station client (Rust, Windows)

A small native-window program for managing Download Station on your NAS:
submit links/magnets, list downloads, pause / resume / remove each one,
open the download's folder, light and dark theme (shadcn-style UI).
The interface is available in **English and Hungarian** – switch with the
language button (English / Magyar) in the top right corner; the choice is saved.

## Building on Windows
1. Install Rust: https://rustup.rs  (the Visual Studio Build Tools are required, the installer tells you)
2. In the project folder:  `cargo build --release`
3. The program: `target\release\syno-dl.exe`  (a single exe, runs without installation)

## Usage
- NAS address: `192.0.2.10:5000` (HTTP) or `https://nas.example.com:5001`
- For a self-signed HTTPS certificate, tick the certificate-error option.
- With 2-step verification, enter the code on the first sign-in; the program then
  receives a device token and won't ask for a code on later starts.
- With "Remember me" ticked, the password is stored in the Windows Credential Manager (not in config.json)
  and the program signs in automatically on startup. If unticked, the password is not saved.
- Otherwise the program only stores the address, the username, the UI language and the device token
  (`%APPDATA%\syno-dl\config.json`).

## Per-row actions
- ⏸ **Pause** / ▶ **Resume**: only enabled when it makes sense in the current state.
- ⏹ **Stop**: after confirmation it removes the task from Download Station;
  the already downloaded files stay on the NAS (you can optionally delete them too).
- 📁 **Open folder**: opens the `\\NAS\share\folder` path in Explorer.
  This requires SMB file sharing to be enabled on the NAS (DSM: Control Panel → File Services → SMB)
  and Windows must be able to reach the NAS. If you access the NAS for file sharing under a different name
  than the web interface, enter it in the "Network folder" field (at sign-in or later with the "Settings" button):
  a host name (`MYNAS`), a share (`\\MYNAS\homes`) or a network drive letter (`Z:`). Mapping the drive is not required.

## Other tabs
- **NAS status**: load, memory, network, disk and temperature history charts, volumes and disks,
  Docker containers and S.M.A.R.T. data (queried over SSH).
- **Maintenance (SSH)**: DSM update check/download/install, package updates, custom commands.
  SSH must be enabled in DSM (Control Panel → Terminal & SNMP) and the account must be an administrator.

## Note
In DSM the Download Station package must be installed and running,
and the user needs permission to use the application.
