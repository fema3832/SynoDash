#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, Ordering};
use std::path::{Path, PathBuf};
use chrono::TimeZone;

const JELLYFIN_SCRIPT: &str = include_str!("../assets/jellyfin/fix_series_metadata.py");

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

// ───────────────────────── Language (Hungarian / English) ─────────────────────────

/// Current UI language: `false` = Hungarian (default), `true` = English
static LANG_EN: AtomicBool = AtomicBool::new(false);

fn is_en() -> bool {
    LANG_EN.load(Ordering::Relaxed)
}

fn set_lang_en(en: bool) {
    LANG_EN.store(en, Ordering::Relaxed);
}

/// Picks the Hungarian or the English text depending on the current language
macro_rules! tr {
    ($hu:expr, $en:expr) => {
        (if is_en() { $en } else { $hu })
    };
}

/// Like `format!`, with a separate Hungarian and English format string (same arguments)
macro_rules! trf {
    ($hu:literal, $en:literal $(, $($rest:tt)*)?) => {
        if is_en() { format!($en $(, $($rest)*)?) } else { format!($hu $(, $($rest)*)?) }
    };
}

// ───────────────────────── Configuration ─────────────────────────

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct Config {
    host: String,
    user: String,
    insecure: bool,
    /// Address of the file share (SMB) used to open folders; empty means the NAS address
    smb_host: String,
    /// Dark theme
    dark: bool,
    /// UI language: "en" for English, anything else (or empty) is Hungarian
    lang: String,
    /// Remember the password (Windows Credential Manager) and sign in automatically
    remember: bool,
    /// SSH port for maintenance (empty: 22)
    ssh_port: String,
    /// Last custom SSH command entered on the Maintenance tab
    ssh_cmd: String,
    /// NAS folder containing FILMEK/SOROZATOK and the installed metadata script
    jellyfin_dir: String,
    /// Optional Jellyfin metadata config path on the NAS (--jellyfin-config)
    jellyfin_config: String,
    /// Fingerprint of the NAS's SSH key (saved on first connection, verified afterwards)
    ssh_fp: String,
    /// Last destination folder entered/selected for new downloads
    dest: String,
    /// Use qBittorrent (Web API) for download management instead of Download Station
    qb_use: bool,
    /// qBittorrent WebUI URL, e.g. "http://192.0.2.10:8080"
    qb_url: String,
    /// qBittorrent WebUI username
    qb_user: String,
    /// Tracker tags hidden from the "Show" tracker dropdown (case-insensitive)
    tracker_blacklist: Vec<String>,
}

fn config_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("APPDATA") {
            return std::path::PathBuf::from(base).join("synodash");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("synodash");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return std::path::PathBuf::from(xdg).join("synodash");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home).join(".config").join("synodash");
        }
    }
    std::path::PathBuf::from(".")
}

fn config_path() -> std::path::PathBuf {
    config_dir().join("config.json")
}

fn history_path() -> std::path::PathBuf {
    config_dir().join("history.json")
}

fn load_config() -> Config {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(cfg: &Config) {
    let p = config_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(s) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(p, s);
    }
}

/// Moves a legacy 2FA device token from config.json into the Windows Credential Manager
#[cfg(windows)]
fn migrate_legacy_did(cfg: &Config, did_key: &str) {
    let Ok(raw) = std::fs::read_to_string(config_path()) else {
        return;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    if v.get("did").is_none() {
        return;
    }
    if let Some(legacy) = v
        .get("did")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if secret::load(did_key).is_none() {
            secret::save(did_key, legacy);
        }
    }
    save_config(cfg);
}

// ───────────────────────── Password storage ─────────────────────────
// On Windows in the Credential Manager, not in config.json.

#[cfg(windows)]
mod secret {
    fn entry(key: &str) -> Option<keyring::Entry> {
        keyring::Entry::new("synodash", key).ok()
    }
    pub fn load(key: &str) -> Option<String> {
        entry(key)?.get_password().ok()
    }
    pub fn save(key: &str, pw: &str) {
        if let Some(e) = entry(key) {
            let _ = e.set_password(pw);
        }
    }
    pub fn delete(key: &str) {
        if let Some(e) = entry(key) {
            let _ = e.delete_credential();
        }
    }
}

#[cfg(not(windows))]
mod secret {
    pub fn load(_key: &str) -> Option<String> {
        None
    }
    pub fn save(_key: &str, _pw: &str) {}
    pub fn delete(_key: &str) {}
}

// ───────────────────────── System tray (Windows; no-op elsewhere) ─────────────────────────

mod tray {
    #[derive(Clone, Copy, PartialEq)]
    pub enum Action {
        None,
        Show,
        PauseAll,
        ResumeAll,
        Quit,
    }

    #[cfg(windows)]
    mod imp {
        use super::Action;
        use crate::is_en;
        use std::sync::mpsc::{channel, Receiver};
        use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
        use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

        pub struct Tray {
            icon: TrayIcon,
            rx: Receiver<Action>,
            status_item: MenuItem,
            last_status: String,
        }

        impl Tray {
            pub fn new(ctx: &eframe::egui::Context) -> Option<Self> {
                let menu = Menu::new();
                let show = MenuItem::with_id("show", tr!("SynoDash megjelenítése", "Show SynoDash"), true, None);
                let status = MenuItem::with_id("status", "SynoDash", true, None);
                let pause = MenuItem::with_id(
                    "pause_all",
                    tr!("Összes szüneteltetése", "Pause all"),
                    true,
                    None,
                );
                let resume = MenuItem::with_id(
                    "resume_all",
                    tr!("Összes folytatása", "Resume all"),
                    true,
                    None,
                );
                let quit = MenuItem::with_id("quit", tr!("Kilépés", "Quit"), true, None);
                menu.append_items(&[
                    &show,
                    &status,
                    &PredefinedMenuItem::separator(),
                    &pause,
                    &resume,
                    &PredefinedMenuItem::separator(),
                    &quit,
                ])
                .ok()?;

                let icon = Icon::from_rgba(
                    include_bytes!("../assets/icon_128.rgba").to_vec(),
                    128,
                    128,
                )
                .ok()?;
                let icon = TrayIconBuilder::new()
                    .with_menu(Box::new(menu))
                    .with_icon(icon)
                    .with_tooltip("SynoDash")
                    .with_menu_on_left_click(false)
                    .build()
                    .ok()?;

                let (tx, rx) = channel();
                let click_tx = tx.clone();
                let click_ctx = ctx.clone();
                std::thread::spawn(move || {
                    while let Ok(ev) = TrayIconEvent::receiver().recv() {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = ev
                        {
                            // The egui update loop can be paused while the window is hidden, so
                            // restore the native window before waking the UI thread.
                            crate::single_instance::focus_existing();
                            let _ = click_tx.send(Action::Show);
                            click_ctx.request_repaint();
                        }
                    }
                });

                let menu_tx = tx;
                let menu_ctx = ctx.clone();
                std::thread::spawn(move || {
                    while let Ok(ev) = MenuEvent::receiver().recv() {
                        // Quit must work even when the hidden viewport is not being updated.
                        if ev.id.0.as_str() == "quit" {
                            std::process::exit(0);
                        }
                        let action = match ev.id.0.as_str() {
                            "show" => {
                                crate::single_instance::focus_existing();
                                Action::Show
                            }
                            "pause_all" => Action::PauseAll,
                            "resume_all" => Action::ResumeAll,
                            _ => Action::None,
                        };
                        if action != Action::None {
                            let _ = menu_tx.send(action);
                            menu_ctx.request_repaint();
                        }
                    }
                });

                Some(Tray {
                    icon,
                    rx,
                    status_item: status,
                    last_status: String::new(),
                })
            }

            pub fn poll(&mut self) -> Action {
                let mut out = Action::None;
                while let Ok(a) = self.rx.try_recv() {
                    if a != Action::None {
                        out = a;
                    }
                }
                out
            }

            pub fn set_status(&mut self, text: &str) {
                if text != self.last_status {
                    self.last_status = text.to_string();
                    // Windows tray tooltips are limited in length; keep the first two lines
                    let tip: String = text.lines().take(2).collect::<Vec<_>>().join("\n");
                    let _ = self.icon.set_tooltip(Some(&tip));
                    let first = text.lines().next().unwrap_or("SynoDash");
                    self.status_item.set_text(first);
                }
            }
        }
    }

    #[cfg(not(windows))]
    pub struct Tray;
    #[cfg(not(windows))]
    impl Tray {
        pub fn new(_ctx: &eframe::egui::Context) -> Option<Self> {
            None
        }
        pub fn poll(&mut self) -> Action {
            Action::None
        }
        pub fn set_status(&mut self, _text: &str) {}
    }

    #[cfg(windows)]
    pub use imp::Tray;
}

// ───────────────────────── Single instance ─────────────────────────

mod single_instance {
    #[cfg(windows)]
    static SHOW_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    #[cfg(windows)]
    const SHOW_EVENT_NAME: &str = "Local\\SynoDashShowEvent";

    #[cfg(windows)]
    fn wide(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Keeps the single-instance mutex and cross-process show event alive.
    #[cfg(windows)]
    pub struct Guard {
        handle: isize,
        show_event: isize,
    }

    #[cfg(windows)]
    impl Drop for Guard {
        fn drop(&mut self) {
            #[link(name = "kernel32")]
            extern "system" {
                fn CloseHandle(handle: isize) -> i32;
            }
            unsafe {
                if self.handle != 0 {
                    CloseHandle(self.handle);
                }
                if self.show_event != 0 {
                    CloseHandle(self.show_event);
                }
            }
        }
    }

    #[cfg(windows)]
    impl Guard {
        /// Returns `None` if another SynoDash instance already owns the mutex.
        pub fn acquire() -> Option<Self> {
            const ERROR_ALREADY_EXISTS: u32 = 183;
            #[link(name = "kernel32")]
            extern "system" {
                fn CreateMutexW(attrs: *const std::ffi::c_void, initial_owner: i32, name: *const u16) -> isize;
                fn CreateEventW(attrs: *const std::ffi::c_void, manual_reset: i32, initial_state: i32, name: *const u16) -> isize;
                fn GetLastError() -> u32;
                fn CloseHandle(handle: isize) -> i32;
            }
            let name = wide("Local\\SynoDashSingleInstance");
            unsafe {
                let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
                if handle == 0 {
                    // Never block startup if the mutex cannot be created.
                    return Some(Guard { handle: 0, show_event: 0 });
                }
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    CloseHandle(handle);
                    return None;
                }
                // Auto-reset event used to wake this instance when a second launch asks it to show.
                let event_name = wide(SHOW_EVENT_NAME);
                let show_event = CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr());
                Some(Guard { handle, show_event })
            }
        }
    }

    #[cfg(not(windows))]
    pub struct Guard;

    #[cfg(not(windows))]
    impl Guard {
        pub fn acquire() -> Option<Self> {
            Some(Guard)
        }
    }

    /// Signals the running instance to leave hidden/tray state and repaint its UI.
    /// Returns false if the event does not exist (e.g. old instance or non-Windows).
    #[cfg(windows)]
    pub fn signal_show() -> bool {
        const EVENT_MODIFY_STATE: u32 = 0x0002;
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
            fn SetEvent(handle: isize) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }
        let name = wide(SHOW_EVENT_NAME);
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if h == 0 {
                return false;
            }
            let ok = SetEvent(h) != 0;
            CloseHandle(h);
            ok
        }
    }

    #[cfg(not(windows))]
    pub fn signal_show() -> bool {
        false
    }

    /// Spawns the Windows listener thread that waits for a second launch / show
    /// request, restores the native window and asks the UI thread to clear `hidden`.
    #[cfg(windows)]
    pub fn start_show_listener(ctx: eframe::egui::Context) {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
            fn WaitForSingleObject(handle: isize, milliseconds: u32) -> u32;
        }
        let name = wide(SHOW_EVENT_NAME);
        std::thread::spawn(move || unsafe {
            let h = OpenEventW(SYNCHRONIZE, 0, name.as_ptr());
            if h == 0 {
                return;
            }
            loop {
                // 0 = WAIT_OBJECT_0 (auto-reset event consumed by this wait)
                if WaitForSingleObject(h, 0xFFFF_FFFF) == 0 {
                    focus_existing();
                    SHOW_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
                    ctx.request_repaint();
                }
            }
        });
    }

    #[cfg(not(windows))]
    pub fn start_show_listener(_ctx: eframe::egui::Context) {}

    /// True once after a cross-process show request arrived.
    pub fn take_show_request() -> bool {
        #[cfg(windows)]
        {
            SHOW_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Brings the existing SynoDash window back from hidden/tray/minimized state.
    #[cfg(windows)]
    pub fn focus_existing() {
        use std::os::windows::ffi::OsStrExt;
        const SW_SHOW: i32 = 5;
        const SW_RESTORE: i32 = 9;
        #[link(name = "user32")]
        extern "system" {
            fn FindWindowW(class_name: *const u16, window_name: *const u16) -> isize;
            fn ShowWindow(hwnd: isize, cmd_show: i32) -> i32;
            fn SetForegroundWindow(hwnd: isize) -> i32;
            fn BringWindowToTop(hwnd: isize) -> i32;
            fn IsIconic(hwnd: isize) -> i32;
        }
        let title: Vec<u16> = std::ffi::OsStr::new("SynoDash")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            // A second launch can race with first-time window creation: retry briefly.
            let mut hwnd = 0isize;
            for _ in 0..30 {
                hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
                if hwnd != 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if hwnd != 0 {
                let cmd = if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW };
                ShowWindow(hwnd, cmd);
                BringWindowToTop(hwnd);
                SetForegroundWindow(hwnd);
            }
        }
    }

    #[cfg(not(windows))]
    pub fn focus_existing() {}
}

// ───────────────────────── Synology API ─────────────────────────

#[derive(Clone)]
struct Creds {
    base: String,
    user: String,
    pass: String,
    otp: String,
    did: String,
    insecure: bool,
}

#[derive(Clone)]
struct QbCreds {
    enabled: bool,
    url: String,
    user: String,
    pass: String,
    insecure: bool,
}

#[derive(Clone, Debug)]
struct FolderEntry {
    name: String,
    path: String,
}

#[derive(Clone, Debug)]
struct TaskFile {
    filename: String,
    size: u64,
    downloaded: u64,
}

#[derive(Clone, Debug)]
struct TaskTracker {
    url: String,
    status: String,
    seeds: u64,
    peers: u64,
}

#[derive(Clone, Debug)]
struct Task {
    id: String,
    title: String,
    status: String,
    size: u64,
    downloaded: u64,
    speed_down: u64,
    speed_up: u64,
    /// Download destination folder on the NAS (shared folder/subfolder), e.g. "downloads/movies"
    dest: String,
    /// Task type in Download Station ("bt", "http", "ftp", …)
    kind: String,
    /// Source URL or magnet URI
    uri: String,
    /// Owner of the task in Download Station
    username: String,
    /// Creation time (Unix seconds)
    create_time: i64,
    /// Completion time (Unix seconds; 0 if not finished)
    completed_time: i64,
    /// Estimated seconds left (qBittorrent "eta"; 8640000 or <= 0 means unknown)
    eta: i64,
    /// Total uploaded bytes
    uploaded: u64,
    /// Share ratio (uploaded / downloaded; qBittorrent API value when available)
    ratio: f64,
    /// Popularity metric: ratio / active months (qBittorrent API value or computed)
    popularity: f64,
    /// Files contained by the task (torrent contents)
    files: Vec<TaskFile>,
    /// Trackers with the last announce status (BT tasks)
    trackers: Vec<TaskTracker>,
    /// Download Station error detail code when status is "error"
    error_detail: String,
}

#[derive(Debug)]
enum ApiErr {
    Code(i64),
    Other(String),
}

fn describe(e: &ApiErr, auth: bool) -> String {
    match e {
        ApiErr::Other(s) => s.clone(),
        ApiErr::Code(c) => {
            let txt = if auth {
                match c {
                    400 => tr!("Hibás felhasználónév vagy jelszó", "Wrong username or password"),
                    401 => tr!("A fiók le van tiltva", "The account is disabled"),
                    402 => tr!("Nincs jogosultság", "Permission denied"),
                    403 => tr!("2 lépcsős azonosítási kód szükséges", "A 2-step verification code is required"),
                    404 => tr!("A 2 lépcsős kód hibás", "The 2-step verification code is wrong"),
                    _ => "",
                }
            } else {
                match c {
                    400 => tr!("Fájlfeltöltés sikertelen", "File upload failed"),
                    401 => tr!("Elérted a maximális feladatszámot", "Maximum number of tasks reached"),
                    402 => tr!("A célmappa nem elérhető (jogosultság)", "The destination folder is not accessible (permissions)"),
                    403 => tr!("A célmappa nem létezik", "The destination folder does not exist"),
                    404 => tr!("Érvénytelen feladat-azonosító", "Invalid task ID"),
                    406 => tr!("Nincs alapértelmezett célmappa beállítva a Download Stationben", "No default destination folder is set in Download Station"),
                    _ => "",
                }
            };
            let generic = match c {
                101 => tr!("Érvénytelen paraméter", "Invalid parameter"),
                102 => tr!("A kért API nem létezik (be van kapcsolva a Download Station?)", "The requested API does not exist (is Download Station enabled?)"),
                105 => tr!("Nincs jogosultság", "Permission denied"),
                106 | 119 => tr!("A munkamenet lejárt", "The session has expired"),
                _ => "",
            };
            let t = if !txt.is_empty() { txt } else { generic };
            if t.is_empty() {
                trf!("Synology hibakód: {}", "Synology error code: {}", c)
            } else {
                trf!("{} (kód: {})", "{} (code: {})", t, c)
            }
        }
    }
}

fn describe_fs(e: &ApiErr) -> String {
    match e {
        ApiErr::Other(s) => s.clone(),
        ApiErr::Code(c) => {
            let t = match c {
                105 => tr!("Nincs File Station jogosultság ehhez a mappához", "No File Station permission for this folder"),
                106 | 119 => tr!("A munkamenet lejárt", "The session has expired"),
                400 => tr!("Érvénytelen paraméter", "Invalid parameter"),
                407 => tr!("A művelet nem engedélyezett", "The operation is not permitted"),
                408 => tr!("A fájl vagy mappa nem létezik", "The file or folder does not exist"),
                411 => tr!("Csak olvasható fájlrendszer", "Read-only file system"),
                418 | 419 => tr!("Érvénytelen fájlnév vagy útvonal", "Invalid file name or path"),
                421 => tr!("A fájl éppen használatban van", "The file is currently in use"),
                599 => tr!("A törlési feladat nem található", "The delete task was not found"),
                _ => "",
            };
            if t.is_empty() {
                trf!("File Station hibakód: {}", "File Station error code: {}", c)
            } else {
                trf!("{} (kód: {})", "{} (code: {})", t, c)
            }
        }
    }
}

fn describe_core(e: &ApiErr) -> String {
    match e {
        ApiErr::Other(s) => s.clone(),
        ApiErr::Code(105) => tr!("Nincs jogosultság (a rendszerinformációkhoz adminisztrátori fiók kell)", "Permission denied (an administrator account is required for system information)").into(),
        ApiErr::Code(102) => tr!("Ez az API nem érhető el ezen a DSM-verzión", "This API is not available on this DSM version").into(),
        ApiErr::Code(c) => trf!("Synology hibakód: {}", "Synology error code: {}", c),
    }
}

/// Safety check of a file or folder name fragment before deletion
fn safe_segment(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t != "." && t != ".." && !t.contains('/') && !t.contains('\\') && !t.contains('\0')
}

fn num(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

#[derive(Clone, Debug, Default)]
struct VolumeInfo {
    name: String,
    status: String,
    total: u64,
    used: u64,
}

#[derive(Clone, Debug, Default)]
struct DiskInfo {
    name: String,
    model: String,
    temp: Option<i64>,
    status: String,
}

#[derive(Clone, Debug, Default)]
struct SysInfo {
    model: String,
    firmware: String,
    uptime: String,
    temp: Option<i64>,
    ram_mb: Option<u64>,
    cpu: Option<f32>,
    mem: Option<f32>,
    rx: u64,
    tx: u64,
    swap: Option<f32>,
    /// 1, 5 and 15 minute load average
    load: Option<(f32, f32, f32)>,
    disk_r: Option<u64>,
    disk_w: Option<u64>,
    disk_util: Option<f32>,
    volumes: Vec<VolumeInfo>,
    disks: Vec<DiskInfo>,
    warnings: Vec<String>,
}

fn fmt_uptime(v: &Value) -> String {
    if let Some(secs) = v.as_u64() {
        return fmt_secs_long(secs);
    }
    let Some(s) = v.as_str() else { return "–".into() };
    // "hh:mm:ss" format (the hour count can exceed 24)
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() == 3 {
        if let (Ok(h), Ok(m), Ok(sec)) = (parts[0].parse::<u64>(), parts[1].parse::<u64>(), parts[2].parse::<u64>()) {
            return fmt_secs_long(h * 3600 + m * 60 + sec);
        }
    }
    s.to_string()
}

fn fmt_secs_long(secs: u64) -> String {
    let d = secs / 86400;
    let h = (secs % 86400) / 3600;
    let m = (secs % 3600) / 60;
    if d > 0 {
        trf!("{} nap {} ó {} p", "{}d {}h {}m", d, h, m)
    } else {
        trf!("{} ó {} p", "{}h {}m", h, m)
    }
}

fn parse_tasks(data: &Value) -> Vec<Task> {
    let mut out = Vec::new();
    if let Some(arr) = data["tasks"].as_array() {
        for t in arr {
            let det = &t["additional"]["detail"];
            let tr = &t["additional"]["transfer"];
            let mut files = Vec::new();
            if let Some(arr) = t["additional"]["file"].as_array() {
                for f in arr {
                    files.push(TaskFile {
                        filename: f["filename"].as_str().unwrap_or("").to_string(),
                        size: num(&f["size"]).unwrap_or(0),
                        downloaded: num(&f["size_downloaded"]).unwrap_or(0),
                    });
                }
            }
            let mut trackers = Vec::new();
            if let Some(arr) = t["additional"]["tracker"].as_array() {
                for k in arr {
                    trackers.push(TaskTracker {
                        url: k["url"].as_str().unwrap_or("").to_string(),
                        status: k["status"].as_str().unwrap_or("").to_string(),
                        seeds: num(&k["seeds"]).unwrap_or(0),
                        peers: num(&k["peers"]).unwrap_or(0),
                    });
                }
            }
            let downloaded = num(&tr["size_downloaded"]).unwrap_or(0);
            let uploaded = num(&tr["size_uploaded"]).unwrap_or(0);
            let ratio = if downloaded > 0 && uploaded > 0 {
                uploaded as f64 / downloaded as f64
            } else {
                0.0
            };
            let create_secs = num(&det["create_time"]).unwrap_or(0) as i64;
            let active_secs = if create_secs > 0 {
                (chrono::Utc::now().timestamp() - create_secs).max(0) as f64
            } else {
                0.0
            };
            // Download Station only exposes task age, not seeding time: require at
            // least an hour of age so a fresh upload does not report 9999.00.
            let popularity = if ratio > 0.0 && active_secs >= 3600.0 {
                (ratio / (active_secs / 2_592_000.0)).min(9999.0)
            } else {
                0.0
            };
            out.push(Task {
                id: t["id"].as_str().unwrap_or("").to_string(),
                title: t["title"].as_str().unwrap_or("").to_string(),
                status: t["status"].as_str().unwrap_or("").to_string(),
                kind: t["type"].as_str().unwrap_or("").to_lowercase(),
                size: num(&t["size"]).unwrap_or(0),
                downloaded,
                speed_down: num(&tr["speed_download"]).unwrap_or(0),
                speed_up: num(&tr["speed_upload"]).unwrap_or(0),
                uploaded,
                ratio,
                popularity,
                dest: det["destination"].as_str().unwrap_or("").to_string(),
                uri: det["uri"].as_str().unwrap_or("").to_string(),
                username: det["username"].as_str().unwrap_or("").to_string(),
                create_time: num(&det["create_time"]).unwrap_or(0) as i64,
                completed_time: num(&det["completed_time"]).unwrap_or(0) as i64,
                eta: -1,
                files,
                trackers,
                error_detail: t["status_extra"]["error_detail"].as_str().unwrap_or("").to_string(),
            });
        }
    }
    out
}

struct Session {
    http: Client,
    creds: Creds,
    sid: String,
    did: Option<String>,
}

fn build_http(insecure: bool) -> Result<Client, String> {
    Client::builder()
        .danger_accept_invalid_certs(insecure)
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

fn parse_response_body(body: &str) -> Result<Value, ApiErr> {
    let v: Value = serde_json::from_str(body)
        .map_err(|e| ApiErr::Other(trf!("Érvénytelen válasz a NAS-tól: {}", "Invalid response from the NAS: {}", e)))?;
    if v["success"].as_bool().unwrap_or(false) {
        Ok(v["data"].clone())
    } else {
        Err(ApiErr::Code(v["error"]["code"].as_i64().unwrap_or(100)))
    }
}

fn read_reply(http: &Client, url: &str, params: &[(&str, String)]) -> Result<Value, ApiErr> {
    let resp = http
        .post(url)
        .form(params)
        .send()
        .map_err(|e| ApiErr::Other(trf!("Kapcsolódási hiba: {}", "Connection error: {}", e)))?;
    let body = resp
        .text()
        .map_err(|e| ApiErr::Other(trf!("Hiba a válasz olvasásakor: {}", "Error reading the response: {}", e)))?;
    parse_response_body(&body)
}

fn post_json(
    http: &Client,
    url: &str,
    params: &[(&str, String)],
) -> Result<Value, ApiErr> {
    read_reply(http, url, params)
}

fn do_login(
    http: &Client,
    c: &Creds,
    use_otp: bool,
) -> Result<(String, Option<String>), ApiErr> {
    let mut p: Vec<(&str, String)> = vec![
        ("api", "SYNO.API.Auth".into()),
        ("version", "6".into()),
        ("method", "login".into()),
        ("account", c.user.clone()),
        ("passwd", c.pass.clone()),
        ("session", "DownloadStation".into()),
        ("format", "sid".into()),
    ];
    if use_otp && !c.otp.trim().is_empty() {
        p.push(("otp_code", c.otp.trim().to_string()));
        p.push(("enable_device_token", "yes".into()));
        p.push(("device_name", "synodash".into()));
    }
    if !c.did.is_empty() {
        p.push(("device_id", c.did.clone()));
    }
    let data = post_json(http, &format!("{}/webapi/auth.cgi", c.base), &p)?;
    let sid = data["sid"]
        .as_str()
        .ok_or_else(|| ApiErr::Other(tr!("A NAS nem adott munkamenet-azonosítót", "The NAS did not return a session ID").into()))?
        .to_string();
    let did = data["did"].as_str().map(|s| s.to_string());
    Ok((sid, did))
}

impl Session {
    fn login(c: Creds) -> Result<Session, String> {
        let http = build_http(c.insecure)?;
        let (sid, did) = do_login(&http, &c, true).map_err(|e| describe(&e, true))?;
        Ok(Session { http, creds: c, sid, did })
    }

    fn relogin(&mut self) -> Result<(), ApiErr> {
        // The OTP can't be reused; use the device token if we have one
        if let Some(d) = &self.did {
            self.creds.did = d.clone();
        }
        let (sid, _) = do_login(&self.http, &self.creds, false)?;
        self.sid = sid;
        Ok(())
    }

    fn call_once(&self, cgi: &str, mut params: Vec<(&str, String)>) -> Result<Value, ApiErr> {
        params.push(("_sid", self.sid.clone()));
        post_json(
            &self.http,
            &format!("{}/webapi/{}", self.creds.base, cgi),
            &params,
        )
    }

    /// Call with re-login if one of the given error codes is returned
    fn call_with(
        &mut self,
        cgi: &str,
        params: Vec<(&str, String)>,
        desc: fn(&ApiErr) -> String,
        relogin_on: &[i64],
    ) -> Result<Value, String> {
        match self.call_once(cgi, params.clone()) {
            Err(ApiErr::Code(c)) if relogin_on.contains(&c) => {
                self.relogin().map_err(|e| describe(&e, true))?;
                self.call_once(cgi, params).map_err(|e| desc(&e))
            }
            Err(e) => Err(desc(&e)),
            Ok(v) => Ok(v),
        }
    }

    fn call(&mut self, cgi: &str, params: Vec<(&str, String)>) -> Result<Value, String> {
        self.call_with(cgi, params, |e| describe(e, false), &[105, 106, 119])
    }

    fn list(&mut self) -> Result<Vec<Task>, String> {
        let data = self.call(
            "DownloadStation/task.cgi",
            vec![
                ("api", "SYNO.DownloadStation.Task".into()),
                ("version", "1".into()),
                ("method", "list".into()),
                ("additional", "detail,transfer,file,tracker".into()),
            ],
        )?;
        Ok(parse_tasks(&data))
    }

    fn create(&mut self, uris: &[String], dest: &str) -> Result<(), String> {
        let mut p: Vec<(&str, String)> = vec![
            ("api", "SYNO.DownloadStation.Task".into()),
            ("version", "1".into()),
            ("method", "create".into()),
            ("uri", uris.join(",")),
        ];
        if !dest.trim().is_empty() {
            p.push(("destination", dest.trim().to_string()));
        }
        self.call("DownloadStation/task.cgi", p).map(|_| ())
    }

    /// Default download destination from Download Station settings (if available)
    fn default_destination(&mut self) -> Option<String> {
        let data = self
            .call(
                "DownloadStation/info.cgi",
                vec![
                    ("api", "SYNO.DownloadStation.Info".into()),
                    ("version", "2".into()),
                    ("method", "getconfig".into()),
                ],
            )
            .ok()?;
        data["default_destination"]
            .as_str()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn torrent_part(filename: &str, bytes: &[u8]) -> Result<reqwest::blocking::multipart::Part, ApiErr> {
        reqwest::blocking::multipart::Part::bytes(bytes.to_vec())
            .file_name(filename.to_string())
            .mime_str("application/octet-stream")
            .map_err(|e| ApiErr::Other(e.to_string()))
    }

    fn send_multipart(&self, url: &str, form: reqwest::blocking::multipart::Form, sid_in_query: bool) -> Result<Value, ApiErr> {
        let mut req = self.http.post(url);
        if sid_in_query {
            req = req.query(&[("_sid", self.sid.as_str())]);
        }
        let resp = req
            .multipart(form)
            .send()
            .map_err(|e| ApiErr::Other(trf!("Kapcsolódási hiba: {}", "Connection error: {}", e)))?;
        let body = resp
            .text()
            .map_err(|e| ApiErr::Other(trf!("Hiba a válasz olvasásakor: {}", "Error reading the response: {}", e)))?;
        parse_response_body(&body)
    }

    /// Modern DownloadStation2 API (DSM 7+), matching what DSM's own Download Station UI sends
    fn create_torrent_v2_once(&self, filename: &str, bytes: &[u8], dest: &str) -> Result<Value, ApiErr> {
        let dest = dest.trim();
        let mut form = reqwest::blocking::multipart::Form::new()
            .text("api", "SYNO.DownloadStation2.Task")
            .text("version", "2")
            .text("method", "create")
            .text("type", "\"file\"")
            .text("file", r#"["torrent"]"#)
            .text("create_list", "false");
        if !dest.is_empty() {
            let quoted = serde_json::to_string(dest).map_err(|e| ApiErr::Other(e.to_string()))?;
            form = form.text("destination", quoted);
        }
        form = form.part("torrent", Self::torrent_part(filename, bytes)?);
        self.send_multipart(
            &format!("{}/webapi/entry.cgi", self.creds.base),
            form,
            true,
        )
    }

    /// Older DownloadStation API (DSM 6 and earlier fallback)
    fn create_torrent_v1_once(&self, filename: &str, bytes: &[u8], dest: &str) -> Result<Value, ApiErr> {
        let dest = dest.trim();
        let mut form = reqwest::blocking::multipart::Form::new()
            .text("api", "SYNO.DownloadStation.Task")
            .text("version", "1")
            .text("method", "create")
            .text("_sid", self.sid.clone());
        if !dest.is_empty() {
            form = form.text("destination", dest.to_string());
        }
        form = form.part("file", Self::torrent_part(filename, bytes)?);
        self.send_multipart(
            &format!("{}/webapi/DownloadStation/task.cgi", self.creds.base),
            form,
            false,
        )
    }

    fn create_torrent_once(&self, filename: &str, bytes: &[u8], dest: &str) -> Result<Value, ApiErr> {
        match self.create_torrent_v2_once(filename, bytes, dest) {
            // If the newer API is not available on this DSM/Download Station, fall back to the old one
            Err(ApiErr::Code(c)) if matches!(c, 102 | 103 | 104) => self.create_torrent_v1_once(filename, bytes, dest),
            other => other,
        }
    }

    /// Upload a local .torrent file to Download Station
    fn create_file(&mut self, path: &Path, dest: &str) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| {
            trf!(
                "A torrent fájl olvasása nem sikerült ({}): {}",
                "Could not read the torrent file ({}): {}",
                path.display(),
                e
            )
        })?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("upload.torrent")
            .to_string();
        let dest = if dest.trim().is_empty() {
            self.default_destination().unwrap_or_default()
        } else {
            dest.trim().to_string()
        };
        match self.create_torrent_once(&name, &bytes, &dest) {
            Err(ApiErr::Code(c)) if matches!(c, 105 | 106 | 119) => {
                self.relogin().map_err(|e| describe(&e, true))?;
                self.create_torrent_once(&name, &bytes, &dest)
                    .map(|_| ())
                    .map_err(|e| describe(&e, false))
            }
            Err(e) => Err(describe(&e, false)),
            Ok(_) => Ok(()),
        }
    }

    fn action(&mut self, method: &str, ids: &[String]) -> Result<(), String> {
        let mut p: Vec<(&str, String)> = vec![
            ("api", "SYNO.DownloadStation.Task".into()),
            ("version", "1".into()),
            ("method", method.into()),
            ("id", ids.join(",")),
        ];
        if method == "delete" {
            p.push(("force_complete", "false".into()));
        }
        self.call("DownloadStation/task.cgi", p).map(|_| ())
    }

    fn complete_tasks(&mut self, ids: &[String]) -> Result<(), String> {
        for id in ids {
            self.call(
                "entry.cgi",
                vec![
                    ("api", "SYNO.DownloadStation2.Task.Complete".into()),
                    ("version", "1".into()),
                    ("method", "start".into()),
                    ("id", id.clone()),
                ],
            )?;
        }
        Ok(())
    }

    /// Change the destination folder of one or more existing tasks
    fn set_destination(&mut self, ids: &[String], dest: &str) -> Result<(), String> {
        let dest = dest.trim().trim_matches('/');
        if dest.is_empty() {
            return Err(tr!("Adj meg célmappát.", "Enter a destination folder.").into());
        }
        let mut last_err: Option<ApiErr> = None;
        for ver in ["3", "2", "1"] {
            let params = vec![
                ("api", "SYNO.DownloadStation.Task".into()),
                ("version", ver.into()),
                ("method", "edit".into()),
                ("id", ids.join(",")),
                ("destination", dest.to_string()),
            ];
            let mut attempt = || -> Result<Value, ApiErr> {
                match self.call_once("DownloadStation/task.cgi", params.clone()) {
                    Err(ApiErr::Code(c)) if matches!(c, 105 | 106 | 119) => {
                        self.relogin()?;
                        self.call_once("DownloadStation/task.cgi", params.clone())
                    }
                    other => other,
                }
            };
            match attempt() {
                Ok(data) => {
                    if let Some(arr) = data.as_array() {
                        for item in arr {
                            if let Some(code) = item["error"].as_i64() {
                                if code != 0 {
                                    return Err(describe(&ApiErr::Code(code), false));
                                }
                            }
                        }
                    }
                    return Ok(());
                }
                Err(ApiErr::Code(c)) if matches!(c, 101 | 103 | 104) => {
                    last_err = Some(ApiErr::Code(c));
                }
                Err(ApiErr::Code(105 | 106 | 119)) => {
                    self.relogin().map_err(|e| describe(&e, true))?;
                    last_err = Some(ApiErr::Code(119));
                }
                Err(e) => return Err(describe(&e, false)),
            }
        }
        Err(describe(&last_err.unwrap_or(ApiErr::Other("".into())), false))
    }
}

impl Session {
    /// The task's destination folder and the top-level names of the downloaded files (needed before deletion)
    fn task_files(&mut self, id: &str) -> Result<(String, Vec<String>), String> {
        let data = self.call(
            "DownloadStation/task.cgi",
            vec![
                ("api", "SYNO.DownloadStation.Task".into()),
                ("version", "1".into()),
                ("method", "getinfo".into()),
                ("id", id.to_string()),
                ("additional", "detail,file".into()),
            ],
        )?;
        let t = &data["tasks"][0];
        let dest = t["additional"]["detail"]["destination"].as_str().unwrap_or("").trim_matches('/').to_string();
        if dest.is_empty() {
            return Err(tr!("A feladathoz nem tartozik célmappa, a fájlokat nem tudom megkeresni.", "The task has no destination folder, so the files cannot be located.").into());
        }
        if !dest.split('/').all(safe_segment) {
            return Err(tr!("A célmappa útvonala gyanús, a fájltörlést biztonsági okból megtagadtam.", "The destination folder path looks suspicious; file deletion was refused for safety.").into());
        }
        let mut names: Vec<String> = Vec::new();
        if let Some(files) = t["additional"]["file"].as_array() {
            for f in files {
                let first = f["filename"].as_str().unwrap_or("").trim_matches('/').split('/').next().unwrap_or("").to_string();
                if safe_segment(&first) && !names.contains(&first) {
                    names.push(first);
                }
            }
        }
        if names.is_empty() {
            let title = t["title"].as_str().unwrap_or("").to_string();
            if safe_segment(&title) {
                names.push(title);
            }
        }
        if names.is_empty() {
            return Err(tr!("Nem találtam törölhető fájlt a feladathoz.", "No deletable files were found for the task.").into());
        }
        Ok((dest, names))
    }

    /// Delete files/folders through the File Station API (inside the destination folder)
    fn delete_files(&mut self, dest: &str, names: &[String]) -> Result<(), String> {
        let paths: Vec<String> = names.iter().map(|n| format!("/{}/{}", dest, n)).collect();
        let json = serde_json::to_string(&paths).map_err(|e| e.to_string())?;
        let fs = |s: &mut Session, params: Vec<(&str, String)>| s.call_with("entry.cgi", params, describe_fs, &[106, 119]);
        let d = match fs(
            self,
            vec![
                ("api", "SYNO.FileStation.Delete".into()),
                ("version", "1".into()),
                ("method", "start".into()),
                ("path", json),
                ("recursive", "true".into()),
            ],
        ) {
            Ok(d) => d,
            // If the file is already gone, there is nothing to delete
            Err(e) if e.contains("(kód: 408)") || e.contains("(code: 408)") => return Ok(()),
            Err(e) => return Err(e),
        };
        let tid = d["taskid"].as_str().ok_or(tr!("A File Station nem adott feladat-azonosítót", "File Station did not return a task ID"))?.to_string();
        for _ in 0..240 {
            std::thread::sleep(Duration::from_millis(500));
            let st = fs(
                self,
                vec![
                    ("api", "SYNO.FileStation.Delete".into()),
                    ("version", "1".into()),
                    ("method", "status".into()),
                    ("taskid", tid.clone()),
                ],
            )?;
            if st["finished"].as_bool().unwrap_or(false) {
                return Ok(());
            }
        }
        Err(tr!("A törlés túl sokáig tart, a NAS a háttérben folytatja.", "Deletion is taking too long; the NAS will continue in the background.").into())
    }

    /// Shared folders on the NAS (for the graphical destination folder picker)
    fn list_shares(&mut self) -> Result<Vec<FolderEntry>, String> {
        let data = self.call_with(
            "entry.cgi",
            vec![
                ("api", "SYNO.FileStation.List".into()),
                ("version", "2".into()),
                ("method", "list_share".into()),
            ],
            describe_fs,
            &[106, 119],
        )?;
        let mut out = Vec::new();
        if let Some(arr) = data["shares"].as_array() {
            for s in arr {
                let name = s["name"].as_str().unwrap_or("").to_string();
                let path = s["path"].as_str().unwrap_or("").to_string();
                if !name.is_empty() && !path.is_empty() {
                    out.push(FolderEntry { name, path });
                }
            }
        }
        out.sort_by_key(|e| e.name.to_lowercase());
        Ok(out)
    }

    /// Subfolders of a shared folder
    fn list_folders(&mut self, path: &str) -> Result<Vec<FolderEntry>, String> {
        let folder_path = serde_json::to_string(path).map_err(|e| e.to_string())?;
        let data = self.call_with(
            "entry.cgi",
            vec![
                ("api", "SYNO.FileStation.List".into()),
                ("version", "2".into()),
                ("method", "list".into()),
                ("folder_path", folder_path),
            ],
            describe_fs,
            &[106, 119],
        )?;
        let mut out = Vec::new();
        if let Some(arr) = data["files"].as_array() {
            for f in arr {
                if f["isdir"].as_bool().unwrap_or(false) {
                    let name = f["name"].as_str().unwrap_or("").to_string();
                    let path = f["path"].as_str().unwrap_or("").to_string();
                    if !name.is_empty() && !path.is_empty() {
                        out.push(FolderEntry { name, path });
                    }
                }
            }
        }
        out.sort_by_key(|e| e.name.to_lowercase());
        Ok(out)
    }

    fn delete_tasks(&mut self, ids: &[String], files: bool, file_ids: &[String]) -> Result<String, String> {
        // The file list must be fetched before the task is deleted.
        // Tasks that have not downloaded anything yet are deleted without touching files.
        let mut targets = Vec::new();
        if files {
            for id in file_ids {
                targets.push(self.task_files(id)?);
            }
        }
        self.action("delete", ids)?;
        if !files {
            return Ok(tr!("Feladat törölve (a fájlok megmaradtak).", "Task removed (the files were kept).").into());
        }
        if file_ids.is_empty() {
            return Ok(tr!("Feladat törölve (nem volt letöltött fájl).", "Task removed (there were no downloaded files).").into());
        }
        for (dest, names) in &targets {
            self.delete_files(dest, names)
                .map_err(|e| trf!("A feladat törölve, de a fájlok törlése nem sikerült: {}", "The task was removed, but deleting the files failed: {}", e))?;
        }
        Ok(tr!("Feladat és a letöltött fájlok törölve.", "Task and downloaded files deleted.").into())
    }

    /// NAS status: each part can fail on its own (e.g. non-admin account); we report it but still show the rest
    fn sysinfo(&mut self) -> SysInfo {
        let mut out = SysInfo::default();
        let core = |s: &mut Session, params: Vec<(&str, String)>| s.call_with("entry.cgi", params, describe_core, &[106, 119]);

        match core(
            self,
            vec![
                ("api", "SYNO.Core.System".into()),
                ("version", "1".into()),
                ("method", "info".into()),
            ],
        ) {
            Ok(d) => {
                out.model = d["model"].as_str().unwrap_or("").to_string();
                out.firmware = d["firmware_ver"].as_str().unwrap_or("").to_string();
                out.uptime = fmt_uptime(&d["up_time"]);
                out.temp = d["sys_temp"].as_i64();
                out.ram_mb = num(&d["ram_size"]);
            }
            Err(e) => out.warnings.push(trf!("Rendszerinfó: {}", "System info: {}", e)),
        }

        match core(
            self,
            vec![
                ("api", "SYNO.Core.System.Utilization".into()),
                ("version", "1".into()),
                ("method", "get".into()),
                ("type", "current".into()),
            ],
        ) {
            Ok(d) => {
                let c = &d["cpu"];
                let load = ["user_load", "system_load"].iter().filter_map(|k| num(&c[*k])).sum::<u64>();
                if c.is_object() {
                    out.cpu = Some(load.min(100) as f32);
                }
                out.mem = num(&d["memory"]["real_usage"]).map(|v| v.min(100) as f32);
                out.swap = num(&d["memory"]["swap_usage"]).map(|v| v.min(100) as f32);
                // DSM reports the load average multiplied by 100 (e.g. 47 = 0.47)
                if let (Some(a), Some(b), Some(c2)) = (num(&c["1min_load"]), num(&c["5min_load"]), num(&c["15min_load"])) {
                    out.load = Some((a as f32 / 100.0, b as f32 / 100.0, c2 as f32 / 100.0));
                }
                let dt = &d["disk"]["total"];
                if dt.is_object() {
                    out.disk_r = num(&dt["read_byte"]);
                    out.disk_w = num(&dt["write_byte"]);
                    out.disk_util = num(&dt["utilization"]).map(|v| v.min(100) as f32);
                }
                if let Some(arr) = d["network"].as_array() {
                    let row = arr.iter().find(|n| n["device"] == "total").or_else(|| arr.first());
                    if let Some(n) = row {
                        out.rx = num(&n["rx"]).unwrap_or(0);
                        out.tx = num(&n["tx"]).unwrap_or(0);
                    }
                }
            }
            Err(e) => out.warnings.push(trf!("Terhelés: {}", "Load: {}", e)),
        }

        match core(
            self,
            vec![
                ("api", "SYNO.Storage.CGI.Storage".into()),
                ("version", "1".into()),
                ("method", "load_info".into()),
            ],
        ) {
            Ok(d) => {
                if let Some(vols) = d["volumes"].as_array() {
                    for v in vols {
                        out.volumes.push(VolumeInfo {
                            name: v["vol_path"].as_str().or(v["id"].as_str()).unwrap_or("").trim_start_matches('/').to_string(),
                            status: v["status"].as_str().unwrap_or("").to_string(),
                            total: num(&v["size"]["total"]).unwrap_or(0),
                            used: num(&v["size"]["used"]).unwrap_or(0),
                        });
                    }
                }
                if let Some(disks) = d["disks"].as_array() {
                    for k in disks {
                        out.disks.push(DiskInfo {
                            name: k["name"].as_str().or(k["id"].as_str()).unwrap_or("").to_string(),
                            model: k["model"].as_str().unwrap_or("").trim().to_string(),
                            temp: k["temp"].as_i64(),
                            status: k["status"].as_str().unwrap_or("").to_string(),
                        });
                    }
                }
            }
            Err(e) => out.warnings.push(trf!("Tárhely: {}", "Storage: {}", e)),
        }
        out
    }
}

// ───────────────────────── Background thread ─────────────────────────

// ───────────────────────────── qBittorrent Web API ─────────────────────────────

fn qb_savepath(dest: &str) -> Option<String> {
    let d = dest.trim().replace('\\', "/");
    if d.is_empty() {
        return None;
    }
    if d == "/volume1" || d.starts_with("/volume1/") {
        return Some(d.trim_end_matches('/').to_string());
    }
    let rel = d.trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    Some(format!("/volume1/{}", rel.trim_end_matches('/')))
}

fn qb_dest_from_save_path(save_path: &str) -> String {
    let s = save_path.trim().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("/volume1/") {
        rest.trim_matches('/').to_string()
    } else if s == "/volume1" {
        String::new()
    } else {
        s.trim_matches('/').to_string()
    }
}

fn qb_status(state: &str) -> &'static str {
    match state {
        "downloading" | "forcedDL" | "metaDL" | "stalledDL" | "checkingDL" | "allocating" => "downloading",
        "uploading" | "forcedUP" | "stalledUP" | "queuedUP" | "checkingUP" => "seeding",
        "pausedDL" | "stoppedDL" => "paused",
        // Completed torrents that were stopped (e.g. qBittorrent stop-on-complete or
        // a user pause after finishing) are treated like Download Station "finished"
        // tasks: they count as done and can be (re)started for seeding.
        "pausedUP" | "stoppedUP" => "finished",
        "error" | "missingFiles" => "error",
        _ => "waiting",
    }
}

struct QbClient {
    http: Client,
    base: String,
    user: String,
    pass: String,
    /// Session cookie pair, e.g. "QBT_SID_8080=..." (older versions use "SID=...")
    cookie: String,
}

impl QbClient {
    fn login(c: &QbCreds) -> Result<Self, String> {
        let base = c.url.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            return Err(tr!("Add meg a qBittorrent WebUI URL-jét a beállításokban.", "Enter the qBittorrent WebUI URL in Settings.").into());
        }
        let http = build_http(c.insecure)?;
        let mut q = QbClient {
            http,
            base,
            user: c.user.trim().to_string(),
            pass: c.pass.clone(),
            cookie: String::new(),
        };
        q.relogin()?;
        Ok(q)
    }

    fn relogin(&mut self) -> Result<(), String> {
        self.cookie.clear();
        let url = format!("{}/api/v2/auth/login", self.base);
        let resp = self
            .http
            .post(&url)
            .header("Referer", format!("{}/", self.base))
            .header("Origin", &self.base)
            .form(&[("username", self.user.as_str()), ("password", self.pass.as_str())])
            .send()
            .map_err(|e| trf!("qBittorrent kapcsolódási hiba: {}", "qBittorrent connection error: {}", e))?;
        let status = resp.status();
        for val in resp.headers().get_all("set-cookie").iter() {
            if let Ok(s) = val.to_str() {
                if let Some(first) = s.split(';').next() {
                    let pair = first.trim();
                    if let Some((name, _)) = pair.split_once('=') {
                        if name.contains("SID") {
                            self.cookie = pair.to_string();
                        }
                    }
                }
            }
        }
        let body = resp.text().map_err(|e| e.to_string())?;
        if !status.is_success() || body.trim() == "Fails." || self.cookie.is_empty() {
            return Err(tr!(
                "qBittorrent bejelentkezés sikertelen (ellenőrizd az URL-t, felhasználónevet és jelszót).",
                "qBittorrent sign-in failed (check the URL, username and password)."
            )
            .into());
        }
        Ok(())
    }

    fn send(
        &mut self,
        method: reqwest::Method,
        path: &str,
        form: Option<&[(&str, String)]>,
    ) -> Result<String, String> {
        for attempt in 0..2 {
            let url = format!("{}{}", self.base, path);
            let mut req = self
                .http
                .request(method.clone(), &url)
                .header("Referer", format!("{}/", self.base))
                .header("Origin", &self.base)
                .header("Cookie", &self.cookie);
            if let Some(f) = form {
                req = req.form(f);
            }
            let resp = req
                .send()
                .map_err(|e| trf!("qBittorrent kapcsolódási hiba: {}", "qBittorrent connection error: {}", e))?;
            let status = resp.status();
            if status.as_u16() == 403 && attempt == 0 {
                self.relogin()?;
                continue;
            }
            let body = resp.text().map_err(|e| e.to_string())?;
            if !status.is_success() {
                return Err(trf!(
                    "qBittorrent hiba: HTTP {} {}",
                    "qBittorrent error: HTTP {} {}",
                    status.as_u16(),
                    body.trim()
                ));
            }
            if body.trim() == "Fails." {
                return Err(tr!("qBittorrent: a művelet nem sikerült.", "qBittorrent: the operation failed.").into());
            }
            return Ok(body);
        }
        Err(tr!("qBittorrent munkamenet lejárt.", "qBittorrent session expired.").into())
    }

    fn get_json(&mut self, path: &str) -> Result<Value, String> {
        let body = self.send(reqwest::Method::GET, path, None)?;
        serde_json::from_str(&body).map_err(|e| trf!("Érvénytelen qBittorrent válasz: {}", "Invalid qBittorrent response: {}", e))
    }

    fn add_urls(&mut self, uris: &[String], dest: &str) -> Result<(), String> {
        let mut p: Vec<(&str, String)> = vec![("urls", uris.join("\n"))];
        if let Some(sp) = qb_savepath(dest) {
            p.push(("savepath", sp));
        }
        p.push(("autoTMM", "false".into()));
        self.send(reqwest::Method::POST, "/api/v2/torrents/add", Some(&p)).map(|_| ())
    }

    fn add_file(&mut self, path: &Path, dest: &str) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| {
            trf!(
                "A torrent fájl olvasása nem sikerült ({}): {}",
                "Could not read the torrent file ({}): {}",
                path.display(),
                e
            )
        })?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("upload.torrent")
            .to_string();
        let sp = qb_savepath(dest);
        let url = format!("{}/api/v2/torrents/add", self.base);
        for attempt in 0..2 {
            let part = reqwest::blocking::multipart::Part::bytes(bytes.clone())
                .file_name(name.clone())
                .mime_str("application/x-bittorrent")
                .map_err(|e| e.to_string())?;
            let mut form = reqwest::blocking::multipart::Form::new().part("torrents", part);
            if let Some(ref s) = sp {
                form = form.text("savepath", s.clone());
            }
            form = form.text("autoTMM", "false");
            let resp = self
                .http
                .post(&url)
                .header("Referer", format!("{}/", self.base))
                .header("Origin", &self.base)
                .header("Cookie", &self.cookie)
                .multipart(form)
                .send()
                .map_err(|e| trf!("qBittorrent kapcsolódási hiba: {}", "qBittorrent connection error: {}", e))?;
            let status = resp.status();
            if status.as_u16() == 403 && attempt == 0 {
                self.relogin()?;
                continue;
            }
            let body = resp.text().map_err(|e| e.to_string())?;
            if status.as_u16() == 409 {
                return Err(tr!(
                    "a torrent már létezik a qBittorrentben (HTTP 409)",
                    "the torrent already exists in qBittorrent (HTTP 409)"
                )
                .into());
            }
            if !status.is_success() || body.trim() == "Fails." {
                return Err(trf!(
                    "qBittorrent feltöltési hiba: HTTP {} {}",
                    "qBittorrent upload error: HTTP {} {}",
                    status.as_u16(),
                    body.trim()
                ));
            }
            return Ok(());
        }
        Err(tr!("qBittorrent munkamenet lejárt.", "qBittorrent session expired.").into())
    }

    fn list(&mut self) -> Result<Vec<Task>, String> {
        let arr = self.get_json("/api/v2/torrents/info")?;
        let mut out = Vec::new();
        let Some(items) = arr.as_array() else {
            return Ok(out);
        };
        for t in items {
            let hash = t["hash"].as_str().unwrap_or("").to_string();
            if hash.is_empty() {
                continue;
            }
            let state = t["state"].as_str().unwrap_or("");
            let status = qb_status(state);
            let size = num(&t["size"]).or_else(|| num(&t["total_size"])).unwrap_or(0);
            let amount_left = num(&t["amount_left"]).unwrap_or(0);
            let downloaded = size.saturating_sub(amount_left);
            let mut files = Vec::new();
            if let Ok(farr) = self.get_json(&format!("/api/v2/torrents/files?hash={}", hash)) {
                if let Some(fs) = farr.as_array() {
                    for f in fs {
                        let fsize = num(&f["size"]).unwrap_or(0);
                        let prog = f["progress"].as_f64().unwrap_or(1.0).clamp(0.0, 1.0);
                        let dl = if prog >= 0.9999 { fsize } else { (fsize as f64 * prog) as u64 };
                        files.push(TaskFile {
                            filename: f["name"].as_str().unwrap_or("").to_string(),
                            size: fsize,
                            downloaded: dl,
                        });
                    }
                }
            }
            let uploaded = num(&t["uploaded"]).unwrap_or(0);
            let mut ratio = t["ratio"].as_f64().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0);
            if ratio <= 0.0 && downloaded > 0 && uploaded > 0 {
                ratio = uploaded as f64 / downloaded as f64;
            }
            let time_active = num(&t["time_active"]).unwrap_or(0) as f64;
            let mut popularity = t["popularity"]
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
            if popularity <= 0.0 && ratio > 0.0 && time_active > 0.0 {
                popularity = (ratio / (time_active / 2_592_000.0)).min(9999.0);
            }
            let save_path = t["save_path"].as_str().unwrap_or("");
            let mut trackers = Vec::new();
            if let Ok(tarr) = self.get_json(&format!("/api/v2/torrents/trackers?hash={}", hash)) {
                if let Some(ts) = tarr.as_array() {
                    for tr in ts {
                        let url = tr["url"].as_str().unwrap_or("");
                        if url.starts_with("**") {
                            continue;
                        }
                        let code = tr["status"].as_i64().unwrap_or(1);
                        let st = match code {
                            2 => "success",
                            3 => "updating",
                            4 => "error",
                            _ => "waiting",
                        };
                        trackers.push(TaskTracker {
                            url: url.to_string(),
                            status: st.to_string(),
                            seeds: num(&tr["num_seeds"]).unwrap_or(0),
                            peers: num(&tr["num_peers"]).unwrap_or(0),
                        });
                    }
                }
            }
            out.push(Task {
                id: hash,
                title: t["name"].as_str().unwrap_or("").to_string(),
                status: status.to_string(),
                kind: "bt".into(),
                size,
                downloaded,
                speed_down: num(&t["dlspeed"]).unwrap_or(0),
                speed_up: num(&t["upspeed"]).unwrap_or(0),
                uploaded,
                ratio,
                popularity,
                dest: qb_dest_from_save_path(save_path),
                uri: t["magnet_uri"].as_str().unwrap_or("").to_string(),
                username: "qBittorrent".into(),
                create_time: num(&t["added_on"]).unwrap_or(0) as i64,
                completed_time: num(&t["completion_on"]).unwrap_or(0) as i64,
                eta: t["eta"].as_i64().unwrap_or(-1),
                files,
                trackers,
                error_detail: if status == "error" { state.to_string() } else { String::new() },
            });
        }
        out.sort_by(|a, b| b.create_time.cmp(&a.create_time));
        Ok(out)
    }

    fn action(&mut self, newer: &str, older: &str, ids: &[String]) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let p = vec![("hashes", ids.join("|"))];
        match self.send(reqwest::Method::POST, newer, Some(&p)) {
            Ok(_) => Ok(()),
            Err(e) if e.contains("HTTP 404") || e.contains("HTTP 405") => {
                self.send(reqwest::Method::POST, older, Some(&p)).map(|_| ())
            }
            Err(e) => Err(e),
        }
    }

    fn start(&mut self, ids: &[String]) -> Result<(), String> {
        self.action("/api/v2/torrents/start", "/api/v2/torrents/resume", ids)
    }

    fn stop(&mut self, ids: &[String]) -> Result<(), String> {
        self.action("/api/v2/torrents/stop", "/api/v2/torrents/pause", ids)
    }

    fn delete(&mut self, ids: &[String], files: bool) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let p = vec![
            ("hashes", ids.join("|")),
            ("deleteFiles", if files { "true" } else { "false" }.to_string()),
        ];
        self.send(reqwest::Method::POST, "/api/v2/torrents/delete", Some(&p)).map(|_| ())
    }

    fn set_location(&mut self, ids: &[String], dest: &str) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let Some(location) = qb_savepath(dest) else {
            return Err(tr!("Adj meg célmappát.", "Enter a destination folder.").into());
        };
        let p = vec![
            ("hashes", ids.join("|")),
            ("location", location),
        ];
        self.send(reqwest::Method::POST, "/api/v2/torrents/setLocation", Some(&p)).map(|_| ())
    }
}

enum Cmd {
    Login(Creds),
    SetQb(QbCreds),
    SetSource(TaskSource),
    Logout,
    Refresh,
    Add { uris: Vec<String>, files: Vec<PathBuf>, dest: String },
    Pause(Vec<String>),
    Resume(Vec<String>),
    /// `file_ids` is the subset of `ids` that actually has downloaded files to delete
    Delete { ids: Vec<String>, files: bool, file_ids: Vec<String> },
    /// Change destination folder of existing tasks
    EditDest { ids: Vec<String>, dest: String },
    /// Mark task(s) as completed in Download Station (clears e.g. missing-file errors)
    Complete(Vec<String>),
    /// None lists shared folders; Some(path) lists subfolders of that path
    ListFolders(Option<String>),
    SysInfo,
    Ssh(SshJob),
}

#[derive(Clone)]
struct SshJob {
    host: String,
    port: u16,
    user: String,
    pass: String,
    /// The key fingerprint saved so far (empty: first connection)
    fp: String,
    command: String,
    sudo: bool,
    /// Quiet mode: output is not written to the console but returned for processing (Probe)
    quiet: bool,
    /// Extra data written to the remote stdin after the sudo password (e.g. script to install)
    stdin_data: Option<String>,
}

enum Event {
    LoggedIn { did: Option<String> },
    LoggedOut,
    Tasks(Vec<Task>),
    Info(String),
    Error(String),
    Sys(SysInfo),
    SshOut(String),
    SshDone(Result<i32, String>),
    SshFingerprint(String),
    Probe(Result<Probe, String>),
    Folders(Result<(String, Vec<FolderEntry>), String>),
}

fn ensure_qb_client(qb: &mut Option<QbClient>, qb_cfg: &Option<QbCreds>) -> Result<(), String> {
    if qb.is_some() {
        return Ok(());
    }
    let Some(cfg) = qb_cfg.as_ref() else {
        return Err(tr!(
            "A qBittorrent nincs beállítva. Add meg a WebUI URL-jét, felhasználónevét és jelszavát a beállításokban.",
            "qBittorrent is not configured. Enter its WebUI URL, username and password in Settings."
        )
        .into());
    };
    if !cfg.enabled {
        return Err(tr!("A qBittorrent mód ki van kapcsolva.", "qBittorrent mode is disabled.").into());
    }
    *qb = Some(QbClient::login(cfg)?);
    Ok(())
}

fn worker(rx: Receiver<Cmd>, tx: Sender<Event>, ctx: egui::Context) {
    let mut session: Option<Session> = None;
    let mut qb_cfg: Option<QbCreds> = None;
    let mut qb: Option<QbClient> = None;
    let mut source = TaskSource::DownloadStation;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Login(c) => match Session::login(c) {
                Ok(s) => {
                    let did = s.did.clone();
                    session = Some(s);
                    let _ = tx.send(Event::LoggedIn { did });
                }
                Err(e) => {
                    let _ = tx.send(Event::Error(e));
                }
            },
            Cmd::SetQb(c) => {
                let enabled = c.enabled;
                qb_cfg = Some(c);
                qb = None;
                if enabled {
                    if let Err(e) = ensure_qb_client(&mut qb, &qb_cfg) {
                        let _ = tx.send(Event::Error(e));
                    }
                }
            }
            Cmd::SetSource(src) => {
                source = src;
            }
            Cmd::Logout => {
                session = None;
                qb = None;
                let _ = tx.send(Event::LoggedOut);
            }
            Cmd::Ssh(job) => {
                // Runs on a separate thread so the download list keeps updating meanwhile
                let (tx2, ctx2) = (tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    if job.quiet {
                        let mut buf = String::new();
                        let r = run_ssh(&job, &tx2, &ctx2, Some(&mut buf));
                        let _ = tx2.send(Event::Probe(r.map(|_| parse_probe(&buf))));
                    } else {
                        let r = run_ssh(&job, &tx2, &ctx2, None);
                        let _ = tx2.send(Event::SshDone(r));
                    }
                    ctx2.request_repaint();
                });
            }
            other => {
                let Some(s) = session.as_mut() else {
                    ctx.request_repaint();
                    continue;
                };
                let use_qb = source == TaskSource::QBittorrent;
                let is_refresh = matches!(other, Cmd::Refresh | Cmd::SysInfo | Cmd::ListFolders(_));
                let result: Result<Option<Event>, String> = match other {
                    Cmd::Refresh => (|| -> Result<Option<Event>, String> {
                        if use_qb {
                            ensure_qb_client(&mut qb, &qb_cfg)?;
                            qb.as_mut().unwrap().list().map(|t| Some(Event::Tasks(t)))
                        } else {
                            s.list().map(|t| Some(Event::Tasks(t)))
                        }
                    })(),
                    Cmd::Add { uris, files, dest } => (|| -> Result<Option<Event>, String> {
                        if use_qb {
                            ensure_qb_client(&mut qb, &qb_cfg)?;
                            let client = qb.as_mut().unwrap();
                            let mut ok_links = 0usize;
                            let mut ok_files = 0usize;
                            let mut errors: Vec<String> = Vec::new();
                            if !uris.is_empty() {
                                match client.add_urls(&uris, &dest) {
                                    Ok(_) => ok_links = uris.len(),
                                    Err(e) => errors.push(format!("{} link: {}", uris.len(), e)),
                                }
                            }
                            for f in &files {
                                let fname = f
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("?")
                                    .to_string();
                                match client.add_file(f, &dest) {
                                    Ok(_) => ok_files += 1,
                                    Err(e) => errors.push(format!("{}: {}", fname, e)),
                                }
                            }
                            let sent = if ok_links > 0 && ok_files > 0 {
                                trf!(
                                    "{} link és {} torrent fájl elküldve a qBittorrentnek",
                                    "{} link(s) and {} torrent file(s) sent to qBittorrent",
                                    ok_links,
                                    ok_files
                                )
                            } else if ok_links > 0 {
                                trf!(
                                    "{} link elküldve a qBittorrentnek",
                                    "{} link(s) sent to qBittorrent",
                                    ok_links
                                )
                            } else if ok_files == 1 {
                                tr!(
                                    "1 torrent fájl elküldve a qBittorrentnek",
                                    "1 torrent file sent to qBittorrent"
                                )
                                .to_string()
                            } else {
                                trf!(
                                    "{} torrent fájl elküldve a qBittorrentnek",
                                    "{} torrent file(s) sent to qBittorrent",
                                    ok_files
                                )
                            };
                            if errors.is_empty() {
                                return Ok(Some(Event::Info(sent)));
                            }
                            let failed = errors.join("; ");
                            let msg: String = if ok_links + ok_files > 0 {
                                trf!("{} Hiba: {}", "{} Failed: {}", sent, failed)
                            } else {
                                trf!(
                                    "qBittorrent feltöltési hiba: {}",
                                    "qBittorrent upload error: {}",
                                    failed
                                )
                            };
                            return Err(msg);
                        }
                        if !uris.is_empty() {
                            s.create(&uris, &dest)?;
                        }
                        for f in &files {
                            s.create_file(f, &dest)?;
                        }
                        let msg = match (uris.is_empty(), files.is_empty()) {
                            (false, true) => trf!("{} link elküldve a NAS-nak", "{} link(s) sent to the NAS", uris.len()),
                            (true, false) => trf!("{} torrent fájl elküldve a NAS-nak", "{} torrent file(s) sent to the NAS", files.len()),
                            _ => trf!(
                                "{} link és {} torrent fájl elküldve a NAS-nak",
                                "{} link(s) and {} torrent file(s) sent to the NAS",
                                uris.len(),
                                files.len()
                            ),
                        };
                        Ok(Some(Event::Info(msg)))
                    })(),
                    Cmd::Pause(ids) => (|| -> Result<Option<Event>, String> {
                        if use_qb {
                            ensure_qb_client(&mut qb, &qb_cfg)?;
                            qb.as_mut().unwrap().stop(&ids).map(|_| None)
                        } else {
                            s.action("pause", &ids).map(|_| None)
                        }
                    })(),
                    Cmd::Resume(ids) => (|| -> Result<Option<Event>, String> {
                        if use_qb {
                            ensure_qb_client(&mut qb, &qb_cfg)?;
                            qb.as_mut().unwrap().start(&ids).map(|_| None)
                        } else {
                            s.action("resume", &ids).map(|_| None)
                        }
                    })(),
                    Cmd::Delete { ids, files, file_ids } => (|| -> Result<Option<Event>, String> {
                        if use_qb {
                            ensure_qb_client(&mut qb, &qb_cfg)?;
                            qb.as_mut().unwrap().delete(&ids, files).map(|_| {
                                let msg: String = if files {
                                    tr!("Feladat és letöltött fájlok törölve.", "Task and downloaded files deleted.").into()
                                } else {
                                    tr!("Feladat törölve (a fájlok megmaradtak).", "Task removed (the files were kept).").into()
                                };
                                Some(Event::Info(msg))
                            })
                        } else {
                            s.delete_tasks(&ids, files, &file_ids).map(|m| Some(Event::Info(m)))
                        }
                    })(),
                    Cmd::EditDest { ids, dest } => (|| -> Result<Option<Event>, String> {
                        if use_qb {
                            ensure_qb_client(&mut qb, &qb_cfg)?;
                            qb.as_mut().unwrap().set_location(&ids, &dest).map(|_| {
                                let msg = if ids.len() > 1 {
                                    trf!("{} torrent áthelyezve.", "{} torrents moved.", ids.len())
                                } else {
                                    tr!("Torrent áthelyezve.", "Torrent moved.").to_string()
                                };
                                Some(Event::Info(msg))
                            })
                        } else {
                            s.set_destination(&ids, &dest).map(|_| {
                                let msg = if ids.len() > 1 {
                                    trf!("Célmappa módosítva ({} feladat).", "Destination changed ({} tasks).", ids.len())
                                } else {
                                    tr!("Célmappa módosítva.", "Destination changed.").to_string()
                                };
                                Some(Event::Info(msg))
                            })
                        }
                    })(),
                    Cmd::Complete(ids) => {
                        if use_qb {
                            Ok(None)
                        } else {
                            s.complete_tasks(&ids).map(|_| {
                                Some(Event::Info(
                                    tr!("Feladat befejezettnek jelölve.", "Task marked as finished.").into(),
                                ))
                            })
                        }
                    }
                    Cmd::ListFolders(path) => {
                        let res = match path {
                            None => s.list_shares().map(|e| (String::new(), e)),
                            Some(p) => s.list_folders(&p).map(|e| (p, e)),
                        };
                        Ok(Some(Event::Folders(res)))
                    }
                    Cmd::SysInfo => Ok(Some(Event::Sys(s.sysinfo()))),
                    _ => Ok(None),
                };
                match result {
                    Ok(Some(ev)) => {
                        let _ = tx.send(ev);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let _ = tx.send(Event::Error(e));
                    }
                }
                // Refresh the list after an action (unless the action was a refresh)
                if !is_refresh {
                    if use_qb {
                        if let Some(client) = qb.as_mut() {
                            if let Ok(t) = client.list() {
                                let _ = tx.send(Event::Tasks(t));
                            }
                        }
                    } else if let Some(s) = session.as_mut() {
                        if let Ok(t) = s.list() {
                            let _ = tx.send(Event::Tasks(t));
                        }
                    }
                }
            }
        }
        ctx.request_repaint();
    }
}

// ───────────────────────── SSH ─────────────────────────

/// Takes the valid UTF-8 part out of the buffer, keeping an incomplete trailing character for the next round
fn drain_utf8(pending: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                out.push_str(s);
                pending.clear();
                break;
            }
            Err(e) => {
                let v = e.valid_up_to();
                out.push_str(&String::from_utf8_lossy(&pending[..v]));
                match e.error_len() {
                    Some(l) => {
                        out.push('\u{FFFD}');
                        pending.drain(..v + l);
                    }
                    None => {
                        pending.drain(..v);
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Sends the output either to the console or (in quiet mode) to the collector
fn emit(pending: &mut Vec<u8>, cap: &mut Option<&mut String>, tx: &Sender<Event>, ctx: &egui::Context) {
    let out = drain_utf8(pending);
    if out.is_empty() {
        return;
    }
    match cap.as_deref_mut() {
        Some(c) => c.push_str(&out),
        None => {
            let _ = tx.send(Event::SshOut(out));
            ctx.request_repaint();
        }
    }
}

/// Runs a command on the NAS over SSH (password authentication); output goes live into the log
fn run_ssh(job: &SshJob, tx: &Sender<Event>, ctx: &egui::Context, mut cap: Option<&mut String>) -> Result<i32, String> {
    use ssh2::{ExtendedData, HashType, Session as Ssh};
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};

    let addr = (job.host.as_str(), job.port)
        .to_socket_addrs()
        .map_err(|e| trf!("Érvénytelen SSH-cím: {}", "Invalid SSH address: {}", e))?
        .next()
        .ok_or(tr!("Nem sikerült feloldani az SSH-címet", "Could not resolve the SSH address"))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
        .map_err(|e| trf!("SSH kapcsolódási hiba ({}:{}): {}\nEllenőrizd, hogy az SSH be van-e kapcsolva a DSM-ben (Vezérlőpult → Terminál és SNMP), és hogy a port egyezik-e (Beállítások).", "SSH connection error ({}:{}): {}\nCheck that SSH is enabled in DSM (Control Panel → Terminal & SNMP) and that the port matches (Settings).", job.host, job.port, e))?;
    let mut sess = Ssh::new().map_err(|e| e.to_string())?;
    sess.set_tcp_stream(tcp);
    sess.handshake().map_err(|e| trf!("SSH egyeztetési hiba: {}", "SSH handshake error: {}", e))?;

    // Host key verification: saved on first use, must match afterwards
    let fp: String = sess
        .host_key_hash(HashType::Sha256)
        .map(|h| h.iter().map(|b| format!("{:02x}", b)).collect())
        .ok_or(tr!("A NAS nem küldött SSH gazdakulcsot", "The NAS did not send an SSH host key"))?;
    if job.fp.is_empty() {
        let _ = tx.send(Event::SshFingerprint(fp.clone()));
        if cap.is_none() {
            let _ = tx.send(Event::SshOut(trf!("(Új SSH gazdakulcs elmentve, SHA-256: {})\n", "(New SSH host key saved, SHA-256: {})\n", fp)));
        }
    } else if job.fp != fp {
        return Err(tr!("A NAS SSH-kulcsa megváltozott az elmentetthez képest! Ha ez nem várt, ne folytasd (a mentett kulcsot a config.json \"ssh_fp\" mezőjének törlésével lehet újratanítani).", "The NAS's SSH key has changed compared to the saved one! If this is unexpected, do not continue (to trust the new key, delete the \"ssh_fp\" field in config.json).").into());
    }

    sess.userauth_password(&job.user, &job.pass)
        .map_err(|e| trf!("SSH bejelentkezés sikertelen (be van kapcsolva az SSH, és adminisztrátor a fiók?): {}", "SSH login failed (is SSH enabled and is the account an administrator?): {}", e))?;

    let mut ch = sess.channel_session().map_err(|e| e.to_string())?;
    ch.handle_extended_data(ExtendedData::Merge).map_err(|e| e.to_string())?;
    let cmd = if job.sudo {
        format!("sudo -S -p '' {}", job.command)
    } else {
        job.command.clone()
    };
    ch.exec(&cmd).map_err(|e| trf!("A parancs indítása nem sikerült: {}", "Failed to start the command: {}", e))?;
    if job.sudo {
        // The password is passed via stdin, so it doesn't show up in the NAS process list
        let _ = ch.write_all(format!("{}\n", job.pass).as_bytes());
        let _ = ch.flush();
    }
    if let Some(data) = &job.stdin_data {
        let _ = ch.write_all(data.as_bytes());
        let _ = ch.flush();
        let _ = ch.send_eof();
    }

    let mut buf = [0u8; 4096];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match ch.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                emit(&mut pending, &mut cap, tx, ctx);
            }
            Err(e) => {
                return Err(trf!(
                    "A kapcsolat megszakadt: {} (DSM-frissítésnél ez normális lehet: a NAS újraindul)", "Connection lost: {} (this can be normal during a DSM update: the NAS restarts)",
                    e
                ));
            }
        }
    }
    emit(&mut pending, &mut cap, tx, ctx);
    let _ = ch.wait_close();
    ch.exit_status().map_err(|e| e.to_string())
}

// ───────────────────────── Containers and S.M.A.R.T. (over SSH) ─────────────────────────

/// Docker Compose project data (from the container labels) – needed for updating
#[derive(Clone, Debug, Default)]
struct Compose {
    project: String,
    service: String,
    workdir: String,
    files: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct ContainerInfo {
    id: String,
    name: String,
    image: String,
    status: String,
    ports: String,
    running: bool,
    health: String,
    // docker stats, as text (as Docker reports it)
    cpu: String,
    mem: String,
    mem_limit: String,
    mem_pct: String,
    pids: String,
    // numeric values for the charts
    has_stats: bool,
    cpu_pct: f32,
    mem_pct_f: f32,
    mem_b: f64,
    rx_b: f64,
    tx_b: f64,
    br_b: f64,
    bw_b: f64,
    // rates (from the difference of two samples)
    rx_rate: Option<f64>,
    tx_rate: Option<f64>,
    br_rate: Option<f64>,
    bw_rate: Option<f64>,
    compose: Option<Compose>,
}

#[derive(Clone, Debug, Default)]
struct SmartDisk {
    dev: String,
    model: String,
    capacity: String,
    kind: String,
    health: String,
    power_on: Option<u64>,
    cycles: Option<u64>,
    temp: Option<i64>,
}

#[derive(Clone, Debug, Default)]
struct Probe {
    containers: Vec<ContainerInfo>,
    smart: Vec<SmartDisk>,
    notes: Vec<String>,
    /// Which sections appeared in the output (Docker often runs, S.M.A.R.T. rarely)
    has_docker: bool,
    has_smart: bool,
}

/// Common prefix of the shell commands (contains no apostrophe, because it ends up inside `sh -c '…'`)
const SH_PATH: &str = "export PATH=$PATH:/usr/local/bin:/usr/bin:/usr/sbin:/bin:/sbin:/usr/syno/bin:/usr/syno/sbin; ";
const PROBE_DOCKER: &str = "echo \"##PS\"; docker ps -a --format \"{{json .}}\" 2>&1; echo \"##STATS\"; docker stats --no-stream --format \"{{json .}}\" 2>&1; ";
const PROBE_SMART: &str = "echo \"##SMART\"; for d in /dev/sd? /dev/nvme?n?; do [ -e \"$d\" ] || continue; echo \"##DEV $d\"; case \"$d\" in /dev/nvme*) o=\"\";; *) o=\"-d sat\";; esac; smartctl -i -H -A $o \"$d\" 2>&1; done";

fn probe_script(docker: bool, smart: bool) -> String {
    format!("{}{}{}", SH_PATH, if docker { PROBE_DOCKER } else { "" }, if smart { PROBE_SMART } else { "" })
}

fn digits_of(v: &str) -> Option<u64> {
    let d: String = v.trim().chars().filter(|c| *c != ',').take_while(|c| c.is_ascii_digit()).collect();
    d.parse().ok()
}

/// "101.9MiB", "1.5kB", "2GB" → bytes
fn parse_size(s: &str) -> f64 {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (n, u) = s.split_at(split);
    let v: f64 = n.parse().unwrap_or(0.0);
    let mult = match u.trim().to_ascii_lowercase().as_str() {
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        "pb" => 1e15,
        "kib" => 1024.0,
        "mib" => 1_048_576.0,
        "gib" => 1_073_741_824.0,
        "tib" => 1_099_511_627_776.0,
        _ => 1.0,
    };
    v * mult
}

fn parse_pct(s: &str) -> f32 {
    s.trim().trim_end_matches('%').trim().parse().unwrap_or(0.0)
}

/// "a / b" → (a, b)
fn split_pair(s: &str) -> (String, String) {
    let mut it = s.splitn(2, " / ");
    (
        it.next().unwrap_or("").trim().to_string(),
        it.next().unwrap_or("").trim().to_string(),
    )
}

/// Splits Docker's "k1=v1,k2=v2" label list (values may contain commas too)
fn parse_labels(s: &str) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let mut last: Option<String> = None;
    for part in s.split(',') {
        match part.split_once('=') {
            Some((k, v)) if !k.is_empty() && !k.contains(' ') && !k.contains('/') => {
                out.insert(k.to_string(), v.to_string());
                last = Some(k.to_string());
            }
            _ => {
                if let Some(k) = &last {
                    if let Some(v) = out.get_mut(k) {
                        v.push(',');
                        v.push_str(part);
                    }
                }
            }
        }
    }
    out
}

fn parse_smart(dev: &str, text: &str) -> Option<SmartDisk> {
    let mut d = SmartDisk {
        dev: dev.to_string(),
        kind: if dev.contains("nvme") { "NVME".into() } else { "SAT".into() },
        ..Default::default()
    };
    for l in text.lines() {
        let l = l.trim();
        if let Some(v) = l
            .strip_prefix("Device Model:")
            .or_else(|| l.strip_prefix("Model Number:"))
            .or_else(|| l.strip_prefix("Product:"))
        {
            if d.model.is_empty() {
                d.model = v.trim().to_string();
            }
        }
        if l.starts_with("User Capacity:") || l.starts_with("Total NVM Capacity:") {
            if let (Some(a), Some(b)) = (l.find('['), l.find(']')) {
                if b > a {
                    d.capacity = l[a + 1..b].to_string();
                }
            }
        }
        if l.contains("overall-health self-assessment test result:") || l.starts_with("SMART Health Status:") {
            d.health = l.rsplit(':').next().unwrap_or("").trim().to_string();
        }
        // ATA attribute table: ID NAME FLAG VALUE WORST THRESH TYPE UPDATED WHEN_FAILED RAW
        let tok: Vec<&str> = l.split_whitespace().collect();
        if tok.len() >= 10 && tok[0].parse::<u32>().is_ok() {
            let raw = digits_of(tok[9]);
            match tok[1] {
                "Power_On_Hours" => d.power_on = raw,
                "Power_Cycle_Count" => d.cycles = raw,
                "Temperature_Celsius" => d.temp = raw.map(|v| v as i64),
                "Airflow_Temperature_Cel" if d.temp.is_none() => d.temp = raw.map(|v| v as i64),
                _ => {}
            }
        }
        // NVMe
        if let Some(v) = l.strip_prefix("Power On Hours:") {
            d.power_on = digits_of(v);
        }
        if let Some(v) = l.strip_prefix("Power Cycles:") {
            d.cycles = digits_of(v);
        }
        if let Some(v) = l.strip_prefix("Temperature:") {
            d.temp = digits_of(v).map(|v| v as i64);
        }
    }
    if d.model.is_empty() && d.health.is_empty() {
        None
    } else {
        Some(d)
    }
}

fn parse_probe(raw: &str) -> Probe {
    let mut out = Probe::default();
    let mut sec = "";
    let mut ps: Vec<Value> = Vec::new();
    let mut stats: Vec<Value> = Vec::new();
    let mut smart_txt: Vec<(String, String)> = Vec::new();
    for line in raw.lines() {
        if let Some(r) = line.strip_prefix("##DEV ") {
            smart_txt.push((r.trim().to_string(), String::new()));
            sec = "smart";
            continue;
        }
        match line.trim() {
            "##PS" => {
                sec = "ps";
                out.has_docker = true;
                continue;
            }
            "##STATS" => {
                sec = "stats";
                continue;
            }
            "##SMART" => {
                sec = "smart";
                out.has_smart = true;
                continue;
            }
            _ => {}
        }
        match sec {
            "ps" | "stats" => {
                let t = line.trim();
                if t.starts_with('{') {
                    if let Ok(v) = serde_json::from_str::<Value>(t) {
                        if sec == "ps" { ps.push(v) } else { stats.push(v) }
                    }
                } else if !t.is_empty() {
                    let n = format!("Docker: {}", t);
                    if !out.notes.contains(&n) {
                        out.notes.push(n);
                    }
                }
            }
            "smart" => {
                if let Some(last) = smart_txt.last_mut() {
                    last.1.push_str(line);
                    last.1.push('\n');
                }
            }
            _ => {}
        }
    }
    for v in &ps {
        let name = v["Names"].as_str().unwrap_or("").to_string();
        let status = v["Status"].as_str().unwrap_or("").to_string();
        let health = if status.contains("(unhealthy)") {
            "unhealthy"
        } else if status.contains("(healthy)") {
            "healthy"
        } else if status.contains("health: starting") {
            "starting"
        } else {
            ""
        };
        let st = stats.iter().find(|x| x["Name"].as_str() == Some(name.as_str()));
        let g = |k: &str| st.and_then(|x| x[k].as_str()).unwrap_or("").to_string();
        let (mem, mem_limit) = split_pair(&g("MemUsage"));
        let (net_rx, net_tx) = split_pair(&g("NetIO"));
        let (blk_r, blk_w) = split_pair(&g("BlockIO"));
        let labels = parse_labels(v["Labels"].as_str().unwrap_or(""));
        let compose = match (
            labels.get("com.docker.compose.project"),
            labels.get("com.docker.compose.service"),
        ) {
            (Some(pr), Some(sv)) => Some(Compose {
                project: pr.clone(),
                service: sv.clone(),
                workdir: labels.get("com.docker.compose.project.working_dir").cloned().unwrap_or_default(),
                files: labels
                    .get("com.docker.compose.project.config_files")
                    .map(|f| f.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
                    .unwrap_or_default(),
            }),
            _ => None,
        };
        out.containers.push(ContainerInfo {
            id: v["ID"].as_str().unwrap_or("").chars().take(12).collect(),
            image: v["Image"].as_str().unwrap_or("").to_string(),
            ports: v["Ports"].as_str().unwrap_or("").to_string(),
            running: v["State"].as_str() == Some("running"),
            health: health.to_string(),
            has_stats: st.is_some(),
            cpu_pct: parse_pct(&g("CPUPerc")),
            mem_pct_f: parse_pct(&g("MemPerc")),
            mem_b: parse_size(&mem),
            rx_b: parse_size(&net_rx),
            tx_b: parse_size(&net_tx),
            br_b: parse_size(&blk_r),
            bw_b: parse_size(&blk_w),
            cpu: g("CPUPerc"),
            mem_pct: g("MemPerc"),
            pids: g("PIDs"),
            mem,
            mem_limit,
            compose,
            status,
            name,
            ..Default::default()
        });
    }
    out.containers.sort_by(|a, b| b.running.cmp(&a.running).then(a.name.cmp(&b.name)));
    for (dev, txt) in &smart_txt {
        if let Some(d) = parse_smart(dev, txt) {
            out.smart.push(d);
        }
    }
    if !out.has_docker && !out.has_smart {
        let first = raw.lines().map(|l| l.trim()).find(|l| !l.is_empty()).unwrap_or(tr!("üres válasz", "empty response"));
        out.notes.push(trf!("Váratlan kimenet: {}", "Unexpected output: {}", first));
    }
    out
}

// ───────────────────────── Formatters ─────────────────────────

fn fmt_bytes(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", b)
    } else {
        format!("{:.1} {}", v, U[i])
    }
}

fn fmt_eta(secs: u64) -> String {
    if secs >= 3600 {
        trf!("{} ó {} p", "{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        trf!("{} p {} mp", "{} m {} s", secs / 60, secs % 60)
    } else {
        trf!("{} mp", "{} s", secs)
    }
}

/// Formats a Unix timestamp (seconds) in local time, or "–" if missing
fn fmt_ts(secs: i64) -> String {
    if secs <= 0 {
        return "–".into();
    }
    chrono::Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|d| d.format("%Y.%m.%d %H:%M").to_string())
        .unwrap_or_else(|| "–".into())
}

/// Remaining seconds for an active download (qBittorrent eta or size/speed fallback)
fn task_eta_secs(t: &Task) -> Option<u64> {
    if t.status != "downloading" {
        return None;
    }
    // qBittorrent uses 8640000 for "infinite"/unknown
    if t.eta > 0 && t.eta < 8_640_000 {
        return Some(t.eta as u64);
    }
    if t.size > t.downloaded && t.speed_down > 0 {
        return Some((t.size - t.downloaded) / t.speed_down);
    }
    None
}

fn task_eta(t: &Task) -> String {
    match task_eta_secs(t) {
        Some(secs) => fmt_eta(secs),
        None => tr!("Nem áll rendelkezésre", "Not available").into(),
    }
}

fn fmt_ratio(v: f64) -> String {
    if v.is_finite() && v >= 0.0 {
        format!("{:.2}", v.min(9999.0))
    } else {
        "–".into()
    }
}

/// Compact progress summary shown on the collapsed task row:
/// "1.2 GB / 4.0 GB · 2.8 GB left" while active, total size only when done.
fn task_progress_summary(t: &Task, done: bool) -> String {
    if t.size == 0 {
        if t.downloaded > 0 {
            fmt_bytes(t.downloaded)
        } else {
            "–".into()
        }
    } else if done {
        fmt_bytes(t.size)
    } else {
        let remaining = t.size.saturating_sub(t.downloaded);
        trf!(
            "{} / {} · {} hátra",
            "{} / {} · {} left",
            fmt_bytes(t.downloaded),
            fmt_bytes(t.size),
            fmt_bytes(remaining)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TaskStatKind {
    Popularity,
    Ratio,
    Uploaded,
}

/// Collapsed-row torrent stats as separate styled segments (colored in the row;
/// the expanded detail view still shows them as plain rows).
fn task_stat_parts(t: &Task) -> Vec<(TaskStatKind, String)> {
    if t.kind == "bt" {
        let mut parts = Vec::new();
        // Popularity stays unknown (omitted) for fresh tasks / clients without the metric.
        if t.popularity > 0.0 {
            parts.push((
                TaskStatKind::Popularity,
                trf!("Népszerűség: {}", "Popularity: {}", fmt_ratio(t.popularity)),
            ));
        }
        let ratio_txt = if t.ratio > 1.0 {
            trf!("Arány: {} (>1)", "Ratio: {} (>1)", fmt_ratio(t.ratio))
        } else {
            trf!("Arány: {}", "Ratio: {}", fmt_ratio(t.ratio))
        };
        parts.push((TaskStatKind::Ratio, ratio_txt));
        parts.push((
            TaskStatKind::Uploaded,
            if t.downloaded > 0 {
                trf!(
                    "Feltöltve: {} / Letöltve: {}",
                    "Uploaded: {} / Downloaded: {}",
                    fmt_bytes(t.uploaded),
                    fmt_bytes(t.downloaded)
                )
            } else {
                trf!("Feltöltve: {}", "Uploaded: {}", fmt_bytes(t.uploaded))
            },
        ));
        parts
    } else if t.uploaded > 0 {
        vec![(
            TaskStatKind::Uploaded,
            if t.downloaded > 0 {
                trf!(
                    "Feltöltve: {} / Letöltve: {}",
                    "Uploaded: {} / Downloaded: {}",
                    fmt_bytes(t.uploaded),
                    fmt_bytes(t.downloaded)
                )
            } else {
                trf!("Feltöltve: {}", "Uploaded: {}", fmt_bytes(t.uploaded))
            },
        )]
    } else {
        Vec::new()
    }
}

fn stat_color(p: &Pal, kind: TaskStatKind) -> Color32 {
    let dark = p.fg.r() > 128;
    let c = |d: (u8, u8, u8), l: (u8, u8, u8)| {
        if dark {
            Color32::from_rgb(d.0, d.1, d.2)
        } else {
            Color32::from_rgb(l.0, l.1, l.2)
        }
    };
    match kind {
        // Light variants are darkened to meet WCAG AA (4.5:1) on the white card.
        TaskStatKind::Popularity => c((96, 165, 250), (37, 99, 235)),
        TaskStatKind::Ratio => c((74, 222, 128), (21, 128, 61)),
        TaskStatKind::Uploaded => c((251, 191, 36), (146, 64, 14)),
    }
}

/// Derives a short human-readable tracker tag from its announce URL:
/// `tracker.huntorrent.net:8880` -> `HunTorrent` (known names + title-cased fallback).
fn tracker_display_name(url: &str) -> String {
    let raw = url.trim();
    if raw.is_empty() {
        return String::new();
    }
    let no_scheme = raw.split_once("://").map(|(_, r)| r).unwrap_or(raw);
    let authority = no_scheme.split('/').next().unwrap_or(no_scheme).trim();
    let host = if authority.starts_with('[') {
        authority.trim_start_matches('[').split(']').next().unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return String::new();
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host;
    }
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    let generic = [
        "tracker", "track", "tr", "t", "announce", "announcement", "bt", "www", "open", "public",
        "ipv6", "ipv4", "ssl", "tls", "http", "https", "udp", "ws", "wss", "dht", "cdn", "static",
        "co", "com", "net", "org", "ac", "gov", "edu", "eu", "pp", "biz", "info", "nom", "or",
        "ne", "go", "mil", "nic", "sch",
    ];
    let upto = labels.len().saturating_sub(1).max(1);
    let mut label = "";
    for candidate in labels[..upto].iter().rev() {
        if !generic.contains(&candidate.to_ascii_lowercase().as_str()) {
            label = candidate;
            break;
        }
    }
    if label.is_empty() {
        label = labels.first().copied().unwrap_or(&host);
    }
    let lower = label.to_ascii_lowercase();
    if let Some(known) = match lower.as_str() {
        "huntorrent" => Some("HunTorrent"),
        "rutracker" => Some("RuTracker"),
        "opentrackr" => Some("OpenTrackr"),
        "opentracker" => Some("OpenTracker"),
        "ncore" => Some("nCore"),
        "filelist" => Some("FileList"),
        "torrentleech" => Some("TorrentLeech"),
        "iptorrents" => Some("IPTorrents"),
        "bittorrent" => Some("BitTorrent"),
        _ => None,
    } {
        return known.to_string();
    }
    let mut out = String::new();
    for part in label.split(['-', '_']) {
        if part.is_empty() {
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(&chars.as_str().to_ascii_lowercase());
        }
    }
    if out.is_empty() {
        host
    } else {
        out
    }
}

/// Unique tracker display tags for a task, in announce-list order.
fn task_tracker_tags(t: &Task) -> Vec<String> {
    let mut out = Vec::new();
    for tracker in &t.trackers {
        let name = tracker_display_name(&tracker.url);
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

fn tracker_filter_matches(t: &Task, tag: Option<&str>) -> bool {
    match tag {
        None => true,
        Some(tag) => task_tracker_tags(t).iter().any(|name| name == tag),
    }
}

fn ratio_filter_matches(t: &Task, only_over_one: bool) -> bool {
    !only_over_one || t.ratio > 1.0
}

/// Trims and deduplicates tracker tags case-insensitively, keeping the first spelling.
fn normalize_tracker_blacklist(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in list {
        let tag = part.trim();
        if tag.is_empty() {
            continue;
        }
        if out.iter().any(|existing| existing.eq_ignore_ascii_case(tag)) {
            continue;
        }
        out.push(tag.to_string());
    }
    out
}

/// Adds/removes a tracker tag from the hidden list (case-insensitive).
fn set_tracker_hidden(blacklist: &mut Vec<String>, tag: &str, hidden: bool) {
    let tag = tag.trim();
    let pos = blacklist
        .iter()
        .position(|b| b.trim().eq_ignore_ascii_case(tag));
    if hidden {
        if pos.is_none() && !tag.is_empty() {
            blacklist.push(tag.to_string());
        }
    } else if let Some(i) = pos {
        blacklist.remove(i);
    }
}

fn tracker_is_blacklisted(tag: &str, blacklist: &[String]) -> bool {
    blacklist.iter().any(|b| b.trim().eq_ignore_ascii_case(tag.trim()))
}

/// With `hidden_only` enabled, only tasks that have at least one blacklisted tracker match.
fn hidden_tracker_filter_matches(t: &Task, blacklist: &[String], hidden_only: bool) -> bool {
    !hidden_only
        || task_tracker_tags(t)
            .iter()
            .any(|tag| tracker_is_blacklisted(tag, blacklist))
}

/// Applies the selected tracker dropdown mode to one task.
fn tracker_choice_matches(t: &Task, choice: &TrackerChoice, blacklist: &[String]) -> bool {
    match choice {
        TrackerChoice::All => true,
        TrackerChoice::Hidden => hidden_tracker_filter_matches(t, blacklist, true),
        TrackerChoice::Allowed => task_tracker_tags(t)
            .iter()
            .any(|tag| !tracker_is_blacklisted(tag, blacklist)),
        TrackerChoice::Tag(tag) => tracker_filter_matches(t, Some(tag)),
    }
}

/// IDs of selected tasks eligible for a batch action (others are skipped, not blocking).
fn eligible_ids(tasks: &[&Task], pred: impl Fn(&Task) -> bool) -> Vec<String> {
    tasks
        .iter()
        .filter(|t| pred(t))
        .map(|t| t.id.clone())
        .collect()
}

/// Search matches the task title, destination, tracker tag or tracker URL.
fn task_matches_search(t: &Task, q: &str) -> bool {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    if t.title.to_lowercase().contains(&q) || t.dest.to_lowercase().contains(&q) {
        return true;
    }
    t.trackers.iter().any(|tr| {
        tr.url.to_lowercase().contains(&q)
            || tracker_display_name(&tr.url).to_lowercase().contains(&q)
    })
}

/// Sort direction toggle + sort field dropdown, right-aligned in the filter row.
fn task_sort_controls(ui: &mut Ui, p: &Pal, sort: &mut TaskSort, desc: &mut bool) {
    let arrow = if *desc { "↓" } else { "↑" };
    if button(ui, p, arrow, Variant::Ghost, true, false)
        .on_hover_text(if *desc {
            tr!("Csökkenő sorrend – kattints a növekvőhöz", "Descending – click for ascending")
        } else {
            tr!("Növekvő sorrend – kattints a csökkenőhöz", "Ascending – click for descending")
        })
        .clicked()
    {
        *desc = !*desc;
    }
    let mut sort_sel = *sort;
    ui.scope(|ui| {
        // Match the 34 px height of the custom buttons and labels.
        ui.spacing_mut().interact_size.y = 34.0;
        ui.spacing_mut().button_padding = vec2(12.0, 8.0);
        ui.style_mut().text_styles.insert(egui::TextStyle::Button, bold(13.5));
        egui::ComboBox::from_id_source("task_sort")
            .selected_text(sort_sel.label())
            .width(150.0)
            .show_ui(ui, |ui| {
                for s in TaskSort::ALL {
                    ui.selectable_value(&mut sort_sel, s, s.label());
                }
            });
    });
    if sort_sel != *sort {
        *sort = sort_sel;
        *desc = sort_sel.default_desc();
    }
    flat_label(
        ui,
        tr!("Rendezés:", "Sort:"),
        FontId::new(13.0, FontFamily::Proportional),
        p.muted_fg,
    );
}

fn status_hu(s: &str) -> &str {
    match s {
        "waiting" => tr!("Várakozik", "Waiting"),
        "downloading" => tr!("Letöltés", "Downloading"),
        "paused" => tr!("Szüneteltetve", "Paused"),
        "finishing" => tr!("Befejezés", "Finishing"),
        "finished" => tr!("Kész", "Done"),
        "hash_checking" => tr!("Ellenőrzés", "Checking"),
        "seeding" => tr!("Seedelés", "Seeding"),
        "filehosting_waiting" => tr!("Várakozik (hoster)", "Waiting (hoster)"),
        "extracting" => tr!("Kicsomagolás", "Extracting"),
        "error" => tr!("Hiba", "Error"),
        other => other,
    }
}

fn can_pause(status: &str) -> bool {
    matches!(
        status,
        "downloading" | "waiting" | "seeding" | "hash_checking" | "filehosting_waiting"
    )
}

fn can_resume(status: &str) -> bool {
    status == "paused"
}

/// Finished torrent: "resume" restarts seeding
fn can_seed(t: &Task) -> bool {
    t.status == "finished" && t.kind == "bt"
}

/// The NAS host name/IP from the given address (without scheme, port and path)
fn host_of(base: &str) -> String {
    let s = base
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let s = s.split('/').next().unwrap_or(s);
    if let Some(rest) = s.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest).to_string();
    }
    s.split(':').next().unwrap_or(s).to_string()
}

fn dest_segments(dest: &str) -> Vec<&str> {
    dest.trim()
        .split(|c| c == '/' || c == '\\')
        .filter(|x| !x.is_empty())
        .collect()
}

fn join_folder(dir: &str, name: &str) -> String {
    let dir = dir.trim_end_matches(['/', '\\']);
    if dir.is_empty() {
        name.to_string()
    } else {
        #[cfg(windows)]
        {
            format!("{}\\{}", dir, name)
        }
        #[cfg(not(windows))]
        {
            format!("{}/{}", dir, name)
        }
    }
}

/// Builds a Windows path from the destination folder reported by the NAS (e.g. "homes/user/Downloads").
/// `base` can be empty, just a host name (MYNAS), a share (\\MYNAS\homes), an already existing
/// complete folder path, or a network drive letter (Z:).
#[cfg(windows)]
fn resolve_folder(base: &str, default_host: &str, dest: &str) -> Result<String, String> {
    let rel = dest_segments(dest);
    if rel.is_empty() {
        return Err(tr!("A NAS nem adott meg célmappát ehhez a feladathoz.", "The NAS did not provide a destination folder for this task.").into());
    }
    let b = base.trim();
    let bb = b.as_bytes();
    // Network drive letter: the first element of the destination folder is the share name, which the drive replaces
    if bb.len() >= 2 && bb[0].is_ascii_alphabetic() && bb[1] == b':' {
        let drive = &b[..2];
        return Ok(format!("{}\\{}", drive, rel[1..].join("\\")));
    }
    let segs: Vec<&str> = b
        .split(|c| c == '/' || c == '\\')
        .filter(|x| !x.is_empty())
        .collect();
    let host = segs.first().copied().unwrap_or(default_host);
    let path: Vec<&str> = if segs.len() > 1 { segs[1..].to_vec() } else { Vec::new() };
    let is_prefix = path.len() <= rel.len()
        && path.iter().zip(rel.iter()).all(|(x, y)| x.eq_ignore_ascii_case(y));
    let full = if path.is_empty() || is_prefix {
        rel.join("\\")
    } else {
        format!("{}\\{}", path.join("\\"), rel[1..].join("\\"))
    };
    Ok(format!("\\\\{}\\{}", host, full).trim_end_matches('\\').to_string())
}

/// On macOS/Linux the base can be an absolute mount point (e.g. /mnt/nas or /Volumes/nas);
/// otherwise an SMB URL is built so the system file manager can mount and open it.
#[cfg(not(windows))]
fn resolve_folder(base: &str, default_host: &str, dest: &str) -> Result<String, String> {
    let rel = dest_segments(dest);
    if rel.is_empty() {
        return Err(tr!("A NAS nem adott meg célmappát ehhez a feladathoz.", "The NAS did not provide a destination folder for this task.").into());
    }
    let b = base.trim();
    if b.starts_with('/') {
        let mut path = std::path::PathBuf::from(b);
        for seg in &rel {
            path.push(seg);
        }
        return Ok(path.to_string_lossy().into_owned());
    }
    let normalized = b.replace('\\', "/");
    let host = normalized.trim_start_matches("smb://").trim_matches('/');
    let host = host.split('/').next().filter(|h| !h.is_empty()).unwrap_or(default_host);
    Ok(format!("smb://{}/{}", host, rel.join("/")))
}

fn task_is_done_status(s: &str) -> bool {
    matches!(s, "finished" | "seeding")
}

fn selection_matches(selected: &HashSet<String>, ids: &[String]) -> bool {
    !ids.is_empty() && selected.len() == ids.len() && ids.iter().all(|id| selected.contains(id))
}

/// Selection presets (Finished / Unfinished / All) are toggles: clicking the
/// exact active preset again clears the selection; clicking another preset
/// replaces the selection with that preset's visible tasks.
fn toggle_selection_preset(selected: &mut HashSet<String>, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    if selection_matches(selected, ids) {
        selected.clear();
        return;
    }
    selected.clear();
    selected.extend(ids.iter().cloned());
}

fn task_source_prefix(source: TaskSource) -> &'static str {
    match source {
        TaskSource::DownloadStation => "ds",
        TaskSource::QBittorrent => "qb",
    }
}

/// Shared metrics key contract between Event::Tasks (writer) and the expanded
/// task detail chart (reader).
fn task_series_key(source: TaskSource, id: &str, direction: &str) -> String {
    format!("t:{}:{}:{}", task_source_prefix(source), id, direction)
}

/// Torrents that just finished downloading and should start seeding automatically.
/// Only transitions from an active download state are handled, so manual pauses
/// and tasks marked finished after an error are not overridden.
fn auto_seed_targets(
    tasks: &[Task],
    prev_status: &HashMap<String, String>,
    attempted: &HashSet<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for t in tasks {
        if t.kind != "bt" || attempted.contains(&t.id) || t.status != "finished" {
            continue;
        }
        let Some(prev) = prev_status.get(&t.id) else {
            continue;
        };
        if matches!(
            prev.as_str(),
            "downloading" | "finishing" | "hash_checking" | "waiting"
        ) {
            out.push(t.id.clone());
        }
    }
    out
}

fn notify_download_done(title: &str) {
    let summary = tr!("SynoDash – letöltés kész", "SynoDash – download finished").to_string();
    let body = trf!("{} letöltődött.", "{} finished downloading.", title);
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new()
            .appname("SynoDash")
            .summary(&summary)
            .body(&body)
            .show();
    });
}

fn file_is_downloaded(f: &TaskFile) -> bool {
    f.downloaded > 0 && (f.size == 0 || f.downloaded >= f.size)
}

/// Opens a specific downloaded file of a task with the default application
fn open_task_file(base: &str, default_host: &str, t: &Task, file_index: usize) -> Result<String, String> {
    let folder = resolve_folder(base, default_host, &t.dest)?;
    let filename = if let Some(f) = t.files.get(file_index) {
        f.filename.clone()
    } else if t.files.is_empty() && file_index == 0 {
        // HTTP/other tasks only expose the task title, which is the downloaded file name
        t.title.clone()
    } else {
        return Err(tr!("A fájl nem található a feladat adatai között.", "The file was not found in the task details.").into());
    };
    let rel = filename.trim_matches('/');
    if rel.is_empty() || !rel.split('/').all(safe_segment) {
        return Err(tr!("A fájl útvonala érvénytelen.", "The file path is invalid.").into());
    }
    let mut target = folder;
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        target = join_folder(&target, seg);
    }
    let target_thread = target.clone();
    std::thread::spawn(move || {
        let _ = open::that(&target_thread);
    });
    Ok(target)
}

/// Opens the download in the system file manager: if the destination folder contains a folder
/// named like the task (e.g. a torrent's folder), that one; if it's a single file, selects it;
/// otherwise the destination folder.
fn open_folder(base: &str, default_host: &str, dest: &str, title: &str) -> Result<String, String> {
    let folder = resolve_folder(base, default_host, dest)?;
    let shown = {
        let t = title.trim();
        let invalid = t.is_empty()
            || t.contains(|c| c == '\0' || c == '/' || c == '\\')
            || (cfg!(windows) && t.contains(|c| "<>:\"|?*".contains(c)));
        if invalid { folder.clone() } else { join_folder(&folder, t) }
    };
    let shown_for_thread = shown.clone();
    let fallback = folder.clone();
    std::thread::spawn(move || {
        // Network access can be slow, so we check it on a background thread
        let p = std::path::Path::new(&shown_for_thread);
        #[cfg(windows)]
        {
            let mut cmd = std::process::Command::new("explorer");
            if p.is_dir() {
                cmd.arg(&shown_for_thread);
            } else if p.is_file() {
                cmd.arg(format!("/select,{}", shown_for_thread));
            } else {
                cmd.arg(&fallback);
            }
            let _ = cmd.spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let target = if p.exists() { shown_for_thread.as_str() } else { fallback.as_str() };
            let _ = std::process::Command::new("open").arg(target).spawn();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let target = if p.exists() { shown_for_thread.as_str() } else { fallback.as_str() };
            let _ = std::process::Command::new("xdg-open").arg(target).spawn();
        }
    });
    Ok(shown)
}

// ───────────────────────── Theme (shadcn / zinc) ─────────────────────────

use eframe::egui::{
    pos2, vec2, Align, Align2, Color32, FontFamily, FontId, Frame, Id, Layout, Margin, Rect,
    RichText, Rounding, Sense, Shape, Stroke, TextEdit, Ui,
};

#[derive(Clone, Copy)]
struct Pal {
    bg: Color32,
    card: Color32,
    faint: Color32,
    border: Color32,
    input: Color32,
    muted_fg: Color32,
    fg: Color32,
    primary: Color32,
    primary_fg: Color32,
    accent: Color32,
    destructive: Color32,
    ring: Color32,
    ok: Color32,
}

impl Pal {
    fn new(dark: bool) -> Self {
        let c = Color32::from_rgb;
        if dark {
            Pal {
                bg: c(9, 9, 11),
                card: c(15, 15, 18),
                faint: c(24, 24, 27),
                border: c(39, 39, 42),
                input: c(63, 63, 70),
                muted_fg: c(161, 161, 170),
                fg: c(250, 250, 250),
                primary: c(250, 250, 250),
                primary_fg: c(24, 24, 27),
                accent: c(39, 39, 42),
                destructive: c(239, 68, 68),
                ring: c(113, 113, 122),
                ok: c(34, 197, 94),
            }
        } else {
            Pal {
                bg: c(250, 250, 250),
                card: c(255, 255, 255),
                faint: c(250, 250, 250),
                border: c(228, 228, 231),
                input: c(212, 212, 216),
                muted_fg: c(113, 113, 122),
                fg: c(9, 9, 11),
                primary: c(24, 24, 27),
                primary_fg: c(250, 250, 250),
                accent: c(244, 244, 245),
                destructive: c(220, 38, 38),
                ring: c(161, 161, 170),
                ok: c(22, 163, 74),
            }
        }
    }
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let load = |file: &str| std::fs::read(std::path::Path::new(&dir).join("Fonts").join(file)).ok();

    let mut prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if let Some(b) = load("segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(b));
        prop.insert(0, "segoe".into());
        fonts.families.insert(FontFamily::Proportional, prop.clone());
    }
    let mut bold_family = prop.clone();
    if let Some(b) = load("seguisb.ttf").or_else(|| load("segoeuib.ttf")) {
        fonts
            .font_data
            .insert("segoe-bold".into(), egui::FontData::from_owned(b));
        bold_family.insert(0, "segoe-bold".into());
    }
    fonts.families.insert(FontFamily::Name("bold".into()), bold_family);
    ctx.set_fonts(fonts);
}

fn apply_theme(ctx: &egui::Context, p: &Pal, dark: bool) {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = p.bg;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v.window_rounding = Rounding::same(10.0);
    v.extreme_bg_color = p.card; // background of input fields
    v.faint_bg_color = p.faint;
    v.selection.bg_fill = if dark { Color32::from_rgb(63, 63, 70) } else { Color32::from_rgb(212, 212, 216) };
    v.selection.stroke = Stroke::new(1.5_f32, p.ring);

    let r = Rounding::same(6.0);
    v.widgets.noninteractive.rounding = r;
    v.widgets.inactive.rounding = r;
    v.widgets.hovered.rounding = r;
    v.widgets.active.rounding = r;
    v.widgets.open.rounding = r;

    v.widgets.noninteractive.bg_fill = p.card;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.fg);

    v.widgets.inactive.bg_fill = p.card;
    v.widgets.inactive.weak_bg_fill = p.card;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.input);
    v.widgets.inactive.fg_stroke = Stroke::new(1.5_f32, p.fg);

    v.widgets.hovered.bg_fill = p.accent;
    v.widgets.hovered.weak_bg_fill = p.accent;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.ring);
    v.widgets.hovered.fg_stroke = Stroke::new(1.5_f32, p.fg);

    v.widgets.active.bg_fill = p.accent;
    v.widgets.active.weak_bg_fill = p.accent;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.ring);
    v.widgets.active.fg_stroke = Stroke::new(1.5_f32, p.fg);

    let mut style = (*ctx.style()).clone();
    style.visuals = v;
    style.spacing.item_spacing = vec2(8.0, 8.0);
    style.spacing.button_padding = vec2(12.0, 6.0);
    style.text_styles = [
        (egui::TextStyle::Heading, bold(22.0)),
        (egui::TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (egui::TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
        (egui::TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
        (egui::TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
    ]
    .into_iter()
    .collect();
    ctx.set_style(style);
}

// ───────────────────────── shadcn-like elements ─────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Variant {
    Primary,
    Outline,
    Ghost,
    Destructive,
}

fn button(ui: &mut Ui, p: &Pal, label: &str, v: Variant, enabled: bool, full_width: bool) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), bold(13.5), Color32::PLACEHOLDER);
    let w = if full_width { ui.available_width() } else { galley.size().x + 32.0 };
    let (rect, resp) = ui.allocate_exact_size(
        vec2(w, 34.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let hovered = enabled && resp.hovered();
    let (fill, stroke, text) = match v {
        Variant::Primary => (
            if hovered { p.primary.gamma_multiply(0.88) } else { p.primary },
            Stroke::NONE,
            p.primary_fg,
        ),
        Variant::Outline => (
            if hovered { p.accent } else { p.card },
            Stroke::new(1.0_f32, p.input),
            p.fg,
        ),
        Variant::Ghost => (
            if hovered { p.accent } else { Color32::TRANSPARENT },
            Stroke::NONE,
            p.fg,
        ),
        Variant::Destructive => (
            if hovered { p.destructive.gamma_multiply(0.88) } else { p.destructive },
            Stroke::NONE,
            Color32::from_rgb(250, 250, 250),
        ),
    };
    let a = if enabled { 1.0 } else { 0.45 };
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            Rounding::same(6.0),
            fill.gamma_multiply(a),
            Stroke::new(stroke.width, stroke.color.gamma_multiply(a)),
        );
        let pos = rect.center() - galley.size() / 2.0;
        painter.galley(pos, galley, text.gamma_multiply(a));
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

#[derive(Clone, Copy)]
enum Icon {
    Pause,
    Play,
    Trash,
    Folder,
    Open,
    Stop,
    Restart,
    Update,
    Seed,
}

/// Icon button at a given position (does not move the layout cursor)
fn icon_button_at(
    ui: &mut Ui,
    p: &Pal,
    rect: Rect,
    id: Id,
    icon: Icon,
    tip: &str,
    enabled: bool,
    danger: bool,
) -> bool {
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let hovered = enabled && resp.hovered();
    let painter = ui.painter();
    if hovered {
        let fill = if danger { p.destructive.gamma_multiply(0.14) } else { p.accent };
        painter.rect_filled(rect, Rounding::same(6.0), fill);
    }
    let col = if !enabled {
        p.muted_fg.gamma_multiply(0.45)
    } else if hovered && danger {
        p.destructive
    } else {
        p.fg
    };
    let c = rect.center();
    let s = Stroke::new(1.6_f32, col);
    match icon {
        Icon::Pause => {
            for dx in [-3.5f32, 3.5] {
                painter.rect_filled(
                    Rect::from_center_size(pos2(c.x + dx, c.y), vec2(3.0, 11.0)),
                    Rounding::same(1.0),
                    col,
                );
            }
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x - 3.0, c.y - 6.0),
                    pos2(c.x - 3.0, c.y + 6.0),
                    pos2(c.x + 6.5, c.y),
                ],
                col,
                Stroke::NONE,
            ));
        }
        Icon::Trash => {
            painter.line_segment([pos2(c.x - 7.0, c.y - 5.0), pos2(c.x + 7.0, c.y - 5.0)], s);
            painter.add(Shape::line(
                vec![
                    pos2(c.x - 2.5, c.y - 5.0),
                    pos2(c.x - 2.5, c.y - 7.5),
                    pos2(c.x + 2.5, c.y - 7.5),
                    pos2(c.x + 2.5, c.y - 5.0),
                ],
                s,
            ));
            let body = Rect::from_min_max(pos2(c.x - 5.5, c.y - 5.0), pos2(c.x + 5.5, c.y + 7.0));
            painter.rect_stroke(body, Rounding::same(2.0), s);
            painter.line_segment([pos2(c.x - 2.0, c.y - 2.0), pos2(c.x - 2.0, c.y + 4.0)], s);
            painter.line_segment([pos2(c.x + 2.0, c.y - 2.0), pos2(c.x + 2.0, c.y + 4.0)], s);
        }
        Icon::Stop => {
            painter.rect_filled(Rect::from_center_size(c, vec2(10.0, 10.0)), Rounding::same(2.0), col);
        }
        Icon::Restart => {
            // ~300° arc with an arrowhead
            let r = 6.5f32;
            let (a0, a1) = (0.55f32, 5.75f32);
            let pts: Vec<egui::Pos2> = (0..=20)
                .map(|i| {
                    let a = a0 + (a1 - a0) * i as f32 / 20.0;
                    pos2(c.x + r * a.cos(), c.y + r * a.sin())
                })
                .collect();
            let end = *pts.last().unwrap();
            painter.add(Shape::line(pts, s));
            let tan = vec2(-a1.sin(), a1.cos());
            let nor = vec2(-tan.y, tan.x);
            let tip = end + tan * 3.0;
            painter.line_segment([tip, tip - tan * 4.5 + nor * 3.5], s);
            painter.line_segment([tip, tip - tan * 4.5 - nor * 3.5], s);
        }
        Icon::Update => {
            painter.line_segment([pos2(c.x, c.y - 7.0), pos2(c.x, c.y + 3.0)], s);
            painter.add(Shape::line(
                vec![pos2(c.x - 4.5, c.y - 1.5), pos2(c.x, c.y + 3.5), pos2(c.x + 4.5, c.y - 1.5)],
                s,
            ));
            painter.line_segment([pos2(c.x - 7.0, c.y + 7.0), pos2(c.x + 7.0, c.y + 7.0)], s);
        }
        Icon::Seed => {
            painter.line_segment([pos2(c.x, c.y + 4.0), pos2(c.x, c.y - 6.5)], s);
            painter.add(Shape::line(
                vec![pos2(c.x - 4.5, c.y - 2.0), pos2(c.x, c.y - 6.5), pos2(c.x + 4.5, c.y - 2.0)],
                s,
            ));
            painter.line_segment([pos2(c.x - 7.0, c.y + 7.0), pos2(c.x + 7.0, c.y + 7.0)], s);
        }
        Icon::Folder => {
            let body = Rect::from_min_max(pos2(c.x - 8.0, c.y - 3.5), pos2(c.x + 8.0, c.y + 6.5));
            painter.rect_stroke(body, Rounding::same(2.0), s);
            painter.add(Shape::line(
                vec![
                    pos2(c.x - 8.0, c.y - 3.5),
                    pos2(c.x - 8.0, c.y - 6.0),
                    pos2(c.x - 3.0, c.y - 6.0),
                    pos2(c.x - 1.0, c.y - 3.5),
                ],
                s,
            ));
        }
        Icon::Open => {
            // Arrow leaving a small box
            painter.add(Shape::line(
                vec![
                    pos2(c.x - 6.5, c.y - 2.0),
                    pos2(c.x - 6.5, c.y + 6.5),
                    pos2(c.x + 3.0, c.y + 6.5),
                    pos2(c.x + 3.0, c.y - 1.0),
                ],
                s,
            ));
            painter.line_segment([pos2(c.x - 1.0, c.y + 1.0), pos2(c.x + 6.0, c.y - 6.0)], s);
            painter.add(Shape::line(
                vec![
                    pos2(c.x + 1.5, c.y - 6.0),
                    pos2(c.x + 6.0, c.y - 6.0),
                    pos2(c.x + 6.0, c.y - 1.5),
                ],
                s,
            ));
        }
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let clicked = resp.clicked();
    resp.on_hover_text(tip);
    enabled && clicked
}

/// Spinner that stops animating (and requesting repaints) while the window is unfocused
fn loading_spinner(ui: &mut Ui, size: f32, color: Color32) {
    if ui.ctx().input(|i| i.focused) {
        ui.add(egui::Spinner::new().size(size).color(color));
    } else {
        let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
        ui.painter()
            .circle_stroke(rect.center(), (size * 0.3).max(4.0), Stroke::new(2.0_f32, color));
    }
}

/// Left-aligned full-width folder row for the destination folder picker
fn folder_row(ui: &mut Ui, p: &Pal, name: &str) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let hovered = resp.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect.shrink2(vec2(2.0, 1.0)), Rounding::same(6.0), p.accent);
    }
    let c = pos2(rect.left() + 16.0, rect.center().y);
    let s = Stroke::new(1.5_f32, p.fg);
    let body = Rect::from_min_max(pos2(c.x - 7.0, c.y - 3.0), pos2(c.x + 7.0, c.y + 5.0));
    ui.painter().rect_stroke(body, Rounding::same(2.0), s);
    ui.painter().add(Shape::line(
        vec![
            pos2(c.x - 7.0, c.y - 3.0),
            pos2(c.x - 7.0, c.y - 5.0),
            pos2(c.x - 3.0, c.y - 5.0),
            pos2(c.x - 1.0, c.y - 3.0),
        ],
        s,
    ));
    let g = ellipsized(
        ui,
        name,
        FontId::new(13.5, FontFamily::Proportional),
        p.fg,
        (w - 40.0).max(80.0),
    );
    ui.painter()
        .galley(pos2(rect.left() + 30.0, rect.center().y - g.size().y / 2.0), g, p.fg);
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let clicked = resp.clicked();
    let _ = resp.on_hover_text(name);
    clicked
}

/// Non-interactive label with the same 34 px row geometry as `button`, so their texts align
fn flat_label(ui: &mut Ui, text: &str, font: FontId, color: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, color);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 4.0, 34.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    resp
}

fn ellipsized(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.fonts(|f| f.layout_job(job))
}

fn card<R>(ui: &mut Ui, p: &Pal, margin: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::none()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::same(margin))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn muted(p: &Pal, text: impl Into<String>) -> RichText {
    RichText::new(text.into()).size(13.0).color(p.muted_fg)
}

fn field(ui: &mut Ui, p: &Pal, label: &str, value: &mut String, hint: &str, password: bool) -> egui::Response {
    ui.label(RichText::new(label).font(bold(13.0)).color(p.fg));
    ui.add(
        TextEdit::singleline(value)
            .password(password)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .margin(vec2(10.0, 8.0)),
    )
}

fn checkbox_at(ui: &mut Ui, p: &Pal, rect: Rect, id: Id, checked: bool, tip: &str) -> bool {
    let resp = ui.interact(rect, id, Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter();
    let b = Rect::from_center_size(rect.center(), vec2(17.0, 17.0));
    if checked {
        painter.rect_filled(b, Rounding::same(4.0), p.primary);
        let s = Stroke::new(1.8_f32, p.primary_fg);
        painter.add(Shape::line(
            vec![
                pos2(b.left() + 4.0, b.center().y),
                pos2(b.center().x - 0.5, b.bottom() - 4.5),
                pos2(b.right() - 3.5, b.top() + 4.0),
            ],
            s,
        ));
    } else {
        let fill = if hovered { p.accent } else { p.card };
        let stroke = Stroke::new(1.2_f32, if hovered { p.ring } else { p.input });
        painter.rect(b, Rounding::same(4.0), fill, stroke);
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let clicked = resp.clicked();
    resp.on_hover_text(tip);
    clicked
}

#[derive(Clone, Copy)]
enum RowAction {
    Pause,
    Resume,
    Delete,
    Folder,
    /// Toggle the multi-select checkbox of the row
    Select,
    /// Expanding/collapsing the row (speed chart)
    Toggle,
}

/// A task row: title + actions, status/size/speed + ETA, progress bar and added time
fn task_row(ui: &mut Ui, p: &Pal, t: &Task, last: bool, expanded: bool, selected: bool) -> Option<RowAction> {
    let w = ui.available_width();
    let (rect, row_resp) = ui.allocate_exact_size(vec2(w, 112.0), Sense::click());
    let mut act = None;
    if !ui.is_rect_visible(rect) {
        return None;
    }

    if selected {
        ui.painter()
            .rect_filled(rect.shrink2(vec2(6.0, 4.0)), Rounding::same(6.0), p.accent);
    } else if ui.rect_contains_pointer(rect) {
        ui.painter()
            .rect_filled(rect.shrink2(vec2(6.0, 4.0)), Rounding::same(6.0), p.faint);
    }
    if !last {
        ui.painter()
            .hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0_f32, p.border));
    }

    let base_id = ui.id();
    let id = |k: &str| base_id.with((k, &t.id));

    // Multi-select checkbox (vertically centered)
    let cb_rect = Rect::from_center_size(
        pos2(rect.left() + 24.0, rect.center().y),
        vec2(22.0, 22.0),
    );
    if checkbox_at(ui, p, cb_rect, id("select"), selected, tr!("Kijelölés", "Select")) {
        act = Some(RowAction::Select);
    }

    // Expand arrow
    let cc = pos2(rect.left() + 46.0, rect.center().y);
    let chev = Stroke::new(1.6_f32, p.muted_fg);
    if expanded {
        ui.painter().add(Shape::line(vec![pos2(cc.x - 4.0, cc.y - 2.0), pos2(cc.x, cc.y + 2.5), pos2(cc.x + 4.0, cc.y - 2.0)], chev));
    } else {
        ui.painter().add(Shape::line(vec![pos2(cc.x - 2.0, cc.y - 4.0), pos2(cc.x + 2.5, cc.y), pos2(cc.x - 2.0, cc.y + 4.0)], chev));
    }

    let done = task_is_done_status(&t.status);
    let left_x = rect.left() + 66.0;
    let right_x = rect.right() - 20.0;
    let top = rect.top() + 13.0;

    // Action buttons on the title line, right-aligned
    let (btn, gap) = (30.0, 4.0);
    let btns_w = 4.0 * btn + 3.0 * gap;
    let bx0 = right_x - btns_w;
    let cy = top + 10.0;
    let slot = |i: usize| {
        Rect::from_center_size(
            pos2(bx0 + btn / 2.0 + i as f32 * (btn + gap), cy),
            vec2(btn, btn),
        )
    };

    // Title
    let title_w = (bx0 - 12.0 - left_x).max(120.0);
    let title = ellipsized(ui, &t.title, bold(14.5), p.fg, title_w);
    let title_rect = Rect::from_min_size(pos2(left_x, top), vec2(title_w, 20.0));
    ui.painter().galley(title_rect.min, title, p.fg);
    let _ = ui
        .interact(title_rect, ui.id().with(("title", &t.id)), Sense::hover())
        .on_hover_text(&t.title);

    // Second line: status badge | size | speed | ... | ETA or completed (right-aligned)
    let y2 = top + 27.0;
    let (b_fill, b_stroke, b_text) = match t.status.as_str() {
        "downloading" => (p.primary, Stroke::NONE, p.primary_fg),
        "error" => (p.destructive, Stroke::NONE, Color32::from_rgb(250, 250, 250)),
        "finished" => (Color32::TRANSPARENT, Stroke::new(1.0_f32, p.input), p.fg),
        _ => (p.accent, Stroke::NONE, p.fg),
    };
    let badge = ellipsized(ui, status_hu(&t.status), bold(11.5), b_text, 92.0);
    let badge_w = (badge.size().x + 18.0).min(110.0);
    let badge_rect = Rect::from_min_size(pos2(left_x, y2), vec2(badge_w, 20.0));
    ui.painter().rect(badge_rect, Rounding::same(10.0), b_fill, b_stroke);
    ui.painter().galley(badge_rect.center() - badge.size() / 2.0, badge, b_text);

    // Right-aligned ETA / completion text first, so the remaining space can be
    // shared dynamically between progress summary and speed without overlap.
    let right_info = if t.status == "downloading" {
        format!(
            "{} {}",
            tr!("Hátra:", "Left:"),
            task_eta_secs(t).map(fmt_eta).unwrap_or_else(|| "–".into())
        )
    } else if t.completed_time > 0 {
        format!("{} {}", tr!("Befejezve:", "Completed:"), fmt_ts(t.completed_time))
    } else {
        String::new()
    };
    let eta_w = if right_info.is_empty() {
        0.0
    } else {
        let g = ellipsized(ui, &right_info, FontId::new(12.5, FontFamily::Proportional), p.muted_fg, 230.0);
        let w = g.size().x;
        ui.painter().galley(pos2(right_x - w, y2 + 10.0 - g.size().y / 2.0), g, p.muted_fg);
        w
    };

    let speed_txt = match t.status.as_str() {
        "downloading" => {
            let mut s = format!("↓ {}/s", fmt_bytes(t.speed_down));
            if t.speed_up > 0 {
                s += &format!("   ↑ {}/s", fmt_bytes(t.speed_up));
            }
            s
        }
        "seeding" => format!("↑ {}/s", fmt_bytes(t.speed_up)),
        _ => String::new(),
    };

    let content_x = left_x + 124.0;
    let avail_w = (right_x - eta_w - 14.0 - content_x).max(0.0);
    // Only reserve a speed column when there is enough room; on narrow windows the
    // progress summary gets the full width and the speed is omitted instead of overlapping.
    let speed_w = if !speed_txt.is_empty() && avail_w >= 360.0 {
        (avail_w * 0.38).clamp(150.0, 230.0).min((avail_w - 160.0).max(0.0))
    } else {
        0.0
    };
    let summary_w = if speed_w > 0.0 { avail_w - speed_w - 12.0 } else { avail_w };
    if summary_w > 30.0 {
        let stats = task_progress_summary(t, done);
        let sg = ellipsized(ui, &stats, FontId::new(12.5, FontFamily::Proportional), p.muted_fg, summary_w);
        ui.painter().galley(
            pos2(content_x, y2 + 10.0 - sg.size().y / 2.0),
            sg,
            p.muted_fg,
        );
    }
    if speed_w > 0.0 {
        let sp = ellipsized(ui, &speed_txt, FontId::new(12.5, FontFamily::Proportional), p.muted_fg, speed_w);
        ui.painter().galley(
            pos2(content_x + summary_w + 12.0, y2 + 10.0 - sp.size().y / 2.0),
            sp,
            p.muted_fg,
        );
    }

    // Progress bar
    let frac = if t.status == "finished" {
        1.0
    } else if t.size > 0 {
        (t.downloaded as f32 / t.size as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let y3 = y2 + 30.0;
    let bar = Rect::from_min_size(pos2(left_x, y3), vec2((right_x - left_x - 46.0).max(60.0), 6.0));
    ui.painter().rect_filled(bar, Rounding::same(3.0), p.border);
    if frac > 0.0 {
        let fill = match t.status.as_str() {
            "paused" => p.muted_fg,
            "error" => p.destructive,
            _ => p.ok,
        };
        let fw = (bar.width() * frac).max(6.0);
        ui.painter().rect_filled(
            Rect::from_min_size(bar.min, vec2(fw, 6.0)),
            Rounding::same(3.0),
            fill,
        );
    }
    ui.painter().text(
        pos2(right_x, y3 + 3.0),
        Align2::RIGHT_CENTER,
        format!("{}%", (frac * 100.0).floor() as u32),
        FontId::new(12.5, FontFamily::Proportional),
        p.muted_fg,
    );

    // Bottom line: tracker tag chip + added date on the left, colored stats on the right
    let y4 = y3 + 20.0;
    let tags = task_tracker_tags(t);
    let tag_label = if let Some(first) = tags.first() {
        if tags.len() > 1 {
            format!("{} +{}", first, tags.len() - 1)
        } else {
            first.clone()
        }
    } else {
        String::new()
    };
    let mut left_end = left_x;
    if !tag_label.is_empty() {
        let tg = ellipsized(ui, &tag_label, bold(11.0), p.fg, 110.0);
        let chip_w = (tg.size().x + 14.0).min(120.0);
        let chip_rect = Rect::from_min_size(pos2(left_x, y4 - 2.0), vec2(chip_w, 18.0));
        ui.painter().rect(chip_rect, Rounding::same(5.0), p.accent, Stroke::new(1.0_f32, p.border));
        ui.painter().galley(
            pos2(chip_rect.left() + 7.0, chip_rect.center().y - tg.size().y / 2.0),
            tg,
            p.fg,
        );
        left_end = left_x + chip_w + 8.0;
    }
    let font = FontId::new(12.0, FontFamily::Proportional);
    let parts = task_stat_parts(t);
    let sep = " · ";
    let reserve_added = 150.0;
    let stats_gap = if parts.is_empty() { 0.0 } else { 14.0 };
    let max_stats_w = (right_x - left_end - reserve_added - stats_gap).max(0.0);
    let mut gals: Vec<(std::sync::Arc<egui::Galley>, Color32)> = Vec::new();
    let mut total_w = 0.0;
    for (kind, text) in &parts {
        let col = stat_color(p, *kind);
        let g = ellipsized(ui, text, font.clone(), col, 1000.0);
        let sep_w = if gals.is_empty() {
            0.0
        } else {
            ellipsized(ui, sep, font.clone(), p.muted_fg, 50.0).size().x
        };
        if total_w + g.size().x + sep_w > max_stats_w && !gals.is_empty() {
            break;
        }
        total_w += g.size().x + sep_w;
        gals.push((g, col));
    }
    let added_max = (right_x - total_w - stats_gap - left_end).max(40.0);
    let added_txt = trf!("Hozzáadva: {}", "Added: {}", fmt_ts(t.create_time));
    let ag = ellipsized(ui, &added_txt, font.clone(), p.muted_fg, added_max);
    ui.painter().galley(pos2(left_end, y4), ag, p.muted_fg);
    if !gals.is_empty() {
        let stats_x = right_x - total_w;
        let mut sx = stats_x;
        for (i, (g, col)) in gals.iter().enumerate() {
            if i > 0 {
                let sg = ellipsized(ui, sep, font.clone(), p.muted_fg, 50.0);
                let w = sg.size().x;
                ui.painter().galley(pos2(sx, y4), sg, p.muted_fg);
                sx += w;
            }
            ui.painter().galley(pos2(sx, y4), g.clone(), *col);
            sx += g.size().x;
        }
    }

    // Action buttons
    if icon_button_at(ui, p, slot(0), id("pause"), Icon::Pause, tr!("Szüneteltetés", "Pause"), can_pause(&t.status), false) {
        act = Some(RowAction::Pause);
    }
    let (res_icon, res_tip, res_en) = if can_seed(t) {
        (Icon::Seed, tr!("Seedelés indítása", "Start seeding"), true)
    } else {
        (Icon::Play, tr!("Folytatás", "Resume"), can_resume(&t.status))
    };
    if icon_button_at(ui, p, slot(1), id("resume"), res_icon, res_tip, res_en, false) {
        act = Some(RowAction::Resume);
    }
    if icon_button_at(
        ui,
        p,
        slot(2),
        id("delete"),
        Icon::Trash,
        tr!("Törlés (a feladat, és ha kéred, a fájlok is)", "Delete (the task and, if you choose, the files too)"),
        true,
        true,
    ) {
        act = Some(RowAction::Delete);
    }
    let folder_tip = if !done {
        tr!(
            "A mappa csak a letöltés befejezése után nyitható meg",
            "The folder can be opened after the download finishes"
        )
        .to_string()
    } else if t.dest.is_empty() {
        tr!("Mappa megnyitása a NAS-on", "Open folder on the NAS").to_string()
    } else {
        trf!("Mappa megnyitása a NAS-on: {}", "Open folder on the NAS: {}", t.dest)
    };
    if icon_button_at(
        ui,
        p,
        slot(3),
        id("folder"),
        Icon::Folder,
        &folder_tip,
        done && !t.dest.is_empty(),
        false,
    ) {
        act = Some(RowAction::Folder);
    }
    if act.is_none() && row_resp.clicked() {
        act = Some(RowAction::Toggle);
    }
    act
}

fn task_detail_row(ui: &mut Ui, p: &Pal, label: &str, value: &str) {
    let w = ui.available_width();
    let label_w = (w * 0.26).clamp(140.0, 190.0);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            vec2(label_w, 22.0),
            Layout::left_to_right(Align::Min),
            |ui| {
                ui.label(RichText::new(label).size(13.0).color(p.muted_fg));
            },
        );
        let value_w = (w - label_w - 12.0).max(120.0);
        ui.allocate_ui_with_layout(vec2(value_w, 22.0), Layout::top_down(Align::Min), |ui| {
            ui.set_max_width(value_w);
            ui.add(egui::Label::new(RichText::new(value).size(14.0).color(p.fg)).wrap(true));
        });
    });
}

fn tracker_status_text(s: &str) -> String {
    let low = s.trim().to_ascii_lowercase();
    match low.as_str() {
        "" => "–".into(),
        "success" | "ok" => tr!("Sikeres", "Success").into(),
        "error" | "fail" | "failed" => tr!("Hiba", "Error").into(),
        "waiting" => tr!("Várakozik", "Waiting").into(),
        "updating" => tr!("Frissítés", "Updating").into(),
        _ => s.trim().to_string(),
    }
}

fn tracker_status_ok(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "success" | "ok")
}

fn tracker_status_error(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "error" | "fail" | "failed")
}

/// Dominant top-level folder shared by the nested files in a torrent, e.g. "Show.S01/"
fn common_file_prefix(files: &[TaskFile]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for f in files {
        let name = f.filename.trim_start_matches('/');
        if let Some((dir, _)) = name.split_once('/') {
            if !dir.is_empty() {
                *counts.entry(dir).or_default() += 1;
            }
        }
    }
    let Some((dir, _)) = counts.into_iter().max_by_key(|(_, n)| *n) else {
        return String::new();
    };
    format!("{}/", dir)
}

fn file_type_color(name: &str, p: &Pal) -> Color32 {
    let dark = p.fg.r() > 128;
    let c = |dark_rgb: (u8, u8, u8), light: Color32| {
        if dark {
            Color32::from_rgb(dark_rgb.0, dark_rgb.1, dark_rgb.2)
        } else {
            light
        }
    };
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mkv" | "mp4" | "avi" | "mov" | "wmv" | "m4v" | "ts" | "m2ts" | "webm" | "flv" | "mpg"
        | "mpeg" | "divx" | "3gp" => c((96, 165, 250), pal_color(0)),
        "srt" | "sub" | "ass" | "ssa" | "vtt" | "idx" | "sup" => c((251, 191, 36), pal_color(2)),
        "mp3" | "flac" | "aac" | "m4a" | "ogg" | "wav" | "opus" | "wma" | "ac3" | "dts" => c((192, 132, 252), pal_color(3)),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tiff" => c((244, 114, 182), pal_color(6)),
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => c((251, 146, 60), pal_color(8)),
        "nfo" | "txt" | "md" | "url" | "log" | "cue" | "sfv" | "md5" => c((34, 211, 238), pal_color(5)),
        "exe" | "msi" | "bat" | "cmd" | "sh" | "apk" | "dmg" | "iso" => c((248, 113, 113), pal_color(4)),
        _ => p.muted_fg,
    }
}

fn task_file_row(ui: &mut Ui, p: &Pal, t: &Task, f: &TaskFile, prefix: &str, open_id: Id) -> bool {
    let mut clicked = false;
    let task_done = task_is_done_status(&t.status);
    ui.horizontal(|ui| {
        let short = f.filename.strip_prefix(prefix).unwrap_or(&f.filename);
        let gap = ui.spacing().item_spacing.x;
        let icon_w = 24.0;
        let info_w = 160.0;
        let name_w = (ui.available_width() - info_w - icon_w - 2.0 * gap).max(100.0);
        let col = file_type_color(short, p);
        let g = ellipsized(ui, short, FontId::new(13.0, FontFamily::Proportional), col, name_w);
        let (r, resp) = ui.allocate_exact_size(vec2(name_w, 24.0), Sense::hover());
        ui.painter()
            .galley(pos2(r.left(), r.center().y - g.size().y / 2.0), g, col);
        let _ = resp.on_hover_text(&f.filename);
        let frac = if f.size > 0 {
            (f.downloaded as f32 / f.size as f32).clamp(0.0, 1.0)
        } else if f.downloaded > 0 {
            1.0
        } else {
            0.0
        };
        let pct = (frac * 100.0).floor() as u32;
        let info = if f.size > 0 && f.downloaded > 0 && f.downloaded < f.size {
            format!("{} / {} · {}%", fmt_bytes(f.downloaded), fmt_bytes(f.size), pct)
        } else if f.size > 0 {
            format!("{} · {}%", fmt_bytes(f.size), pct)
        } else {
            fmt_bytes(f.downloaded)
        };
        ui.allocate_ui_with_layout(vec2(info_w, 24.0), Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(info).size(12.5).color(p.muted_fg));
        });
        let (_, slot) = ui.allocate_space(vec2(icon_w, 24.0));
        if task_done
            && file_is_downloaded(f)
            && icon_button_at(
                ui,
                p,
                slot,
                open_id,
                Icon::Open,
                tr!("Fájl megnyitása", "Open file"),
                true,
                false,
            )
        {
            clicked = true;
        }
    });
    clicked
}

fn render_task_files(ui: &mut Ui, p: &Pal, t: &Task, files: &[TaskFile], prefix: &str) -> Option<usize> {
    ui.spacing_mut().item_spacing.y = 4.0;
    let mut clicked = None;
    for (i, f) in files.iter().enumerate() {
        let open_id = ui.id().with(("open_file", &t.id, i));
        if task_file_row(ui, p, t, f, prefix, open_id) {
            clicked = Some(i);
        }
    }
    clicked
}

fn task_files_section(ui: &mut Ui, p: &Pal, t: &Task) -> Option<usize> {
    // HTTP/non-torrent tasks do not return a file array; show the task's file as a single row
    let synthetic = if t.files.is_empty() && !t.title.trim().is_empty() {
        let downloaded = if t.downloaded > 0 { t.downloaded } else { t.size };
        Some(vec![TaskFile {
            filename: t.title.clone(),
            size: t.size,
            downloaded,
        }])
    } else {
        None
    };
    let files: &[TaskFile] = synthetic.as_deref().unwrap_or(&t.files);
    if files.is_empty() {
        return None;
    }
    let prefix = common_file_prefix(files);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(trf!("Fájlok ({})", "Files ({})", files.len()))
                .font(bold(15.0))
                .color(p.fg),
        );
        if !prefix.is_empty() {
            let folder = prefix.trim_end_matches('/');
            ui.label(muted(p, format!("· {}", folder))).on_hover_text(folder);
        }
    });
    ui.add_space(2.0);
    Frame::none()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(10.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if files.len() > 10 {
                let row_h = 24.0;
                let gap = 4.0;
                let h = 10.0 * row_h + 9.0 * gap + 4.0;
                // Give the nested scroll area an explicit height; otherwise the outer scroll area
                // limits it to the remaining viewport height and only a couple of rows show.
                ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_height(h);
                    egui::ScrollArea::vertical()
                        .id_source(("task_files", &t.id))
                        .max_height(h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| render_task_files(ui, p, t, files, &prefix))
                        .inner
                })
                .inner
            } else {
                render_task_files(ui, p, t, files, &prefix)
            }
        })
        .inner
}

fn task_trackers_section(ui: &mut Ui, p: &Pal, t: &Task) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(trf!("Trackerek ({})", "Trackers ({})", t.trackers.len()))
                .font(bold(15.0))
                .color(p.fg),
        );
    });
    ui.add_space(2.0);
    Frame::none()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(10.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_source(("task_trackers", &t.id))
                .max_height(170.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for k in &t.trackers {
                        ui.horizontal(|ui| {
                            let info_w = 170.0;
                            let gap = ui.spacing().item_spacing.x;
                            let tag = tracker_display_name(&k.url);
                            let tag_w = 110.0;
                            let (tr_rect, tr_resp) =
                                ui.allocate_exact_size(vec2(tag_w, 22.0), Sense::hover());
                            let tg = ellipsized(ui, &tag, bold(12.0), p.fg, tag_w - 14.0);
                            ui.painter().rect(
                                tr_rect,
                                Rounding::same(5.0),
                                p.accent,
                                Stroke::new(1.0_f32, p.border),
                            );
                            ui.painter().galley(
                                pos2(tr_rect.left() + 7.0, tr_rect.center().y - tg.size().y / 2.0),
                                tg,
                                p.fg,
                            );
                            let _ = tr_resp.on_hover_text(&k.url);
                            let url_w = (ui.available_width() - info_w - gap).max(80.0);
                            let g = ellipsized(
                                ui,
                                &k.url,
                                FontId::new(12.5, FontFamily::Proportional),
                                p.muted_fg,
                                url_w,
                            );
                            let (r, resp) = ui.allocate_exact_size(vec2(url_w, 22.0), Sense::hover());
                            ui.painter().galley(
                                pos2(r.left(), r.center().y - g.size().y / 2.0),
                                g,
                                p.muted_fg,
                            );
                            let _ = resp.on_hover_text(&k.url);
                            let ok = tracker_status_ok(&k.status);
                            let err = tracker_status_error(&k.status);
                            let col = if ok {
                                p.ok
                            } else if err {
                                p.destructive
                            } else {
                                p.muted_fg
                            };
                            ui.allocate_ui_with_layout(vec2(info_w, 22.0), Layout::right_to_left(Align::Center), |ui| {
                                if k.seeds > 0 || k.peers > 0 {
                                    ui.label(
                                        RichText::new(format!("S:{} P:{}", k.seeds, k.peers))
                                            .size(12.0)
                                            .color(p.muted_fg),
                                    );
                                }
                                ui.label(
                                    RichText::new(tracker_status_text(&k.status))
                                        .font(bold(13.0))
                                        .color(col),
                                );
                            });
                        });
                    }
                });
        });
}

fn error_detail_text(code: &str) -> String {
    match code {
        "" => "–".into(),
        "file_not_exist" => tr!(
            "A torrent fájljai nem találhatók az eredeti nevükön és helyükön (valószínűleg át lettek nevezve vagy áthelyezve).",
            "The torrent files are not found under their original names/location (probably renamed or moved)."
        )
        .into(),
        "destination_not_exist" => tr!("A célmappa nem létezik.", "The destination folder does not exist.").into(),
        "destination_denied" => tr!("A célmappához nincs jogosultság.", "Permission denied for the destination folder.").into(),
        "disk_full" => tr!("Megtelt a lemez.", "The disk is full.").into(),
        "quota_reached" => tr!("Elérted a kvótát.", "Quota reached.").into(),
        "broken_link" => tr!("A letöltési link érvénytelen.", "The download link is broken.").into(),
        "torrent_duplicate" => tr!("Ez a torrent már szerepel a listában.", "This torrent is already in the list.").into(),
        "timeout" => tr!("Időtúllépés történt.", "The operation timed out.").into(),
        other => other.to_string(),
    }
}

/// All task details Download Station reports (destination, URL, timestamps, …)
/// Returns the clicked file index if a file's open button was pressed.
fn task_detail(ui: &mut Ui, p: &Pal, t: &Task) -> Option<usize> {
    ui.spacing_mut().item_spacing.y = 6.0;
    let mut clicked_file = None;
    let dash = |s: &str| if s.trim().is_empty() { "–".to_string() } else { s.to_string() };
    let kind = if t.kind.is_empty() { "–".to_string() } else { t.kind.to_uppercase() };
    task_detail_row(ui, p, tr!("Fájlnév", "File name"), &dash(&t.title));
    task_detail_row(ui, p, tr!("Célállomás", "Destination"), &dash(&t.dest));
    task_detail_row(ui, p, tr!("Fájlméret", "File size"), &if t.size > 0 { fmt_bytes(t.size) } else { "–".into() });
    task_detail_row(ui, p, tr!("Típus", "Type"), &kind);
    task_detail_row(ui, p, tr!("Felhasználónév", "Username"), &dash(&t.username));
    task_detail_row(ui, p, tr!("URL", "URL"), &dash(&t.uri));
    task_detail_row(ui, p, tr!("Hozzáadva", "Added"), &fmt_ts(t.create_time));
    task_detail_row(ui, p, tr!("Befejezve", "Completed"), &fmt_ts(t.completed_time));
    task_detail_row(ui, p, tr!("Letöltve", "Downloaded"), &fmt_bytes(t.downloaded));
    if t.uploaded > 0 || matches!(t.status.as_str(), "seeding" | "finished") {
        task_detail_row(ui, p, tr!("Feltöltve", "Uploaded"), &fmt_bytes(t.uploaded));
    }
    if t.kind == "bt" {
        if t.popularity > 0.0 {
            task_detail_row(ui, p, tr!("Népszerűség", "Popularity"), &fmt_ratio(t.popularity));
        }
        let ratio_txt = if t.ratio > 1.0 {
            format!("{} (>1)", fmt_ratio(t.ratio))
        } else {
            fmt_ratio(t.ratio)
        };
        task_detail_row(ui, p, tr!("Arány", "Ratio"), &ratio_txt);
    }
    if !task_is_done_status(&t.status) {
        task_detail_row(ui, p, tr!("Becsült várakozási idő", "Estimated time left"), &task_eta(t));
    }
    if t.status == "error" || !t.error_detail.is_empty() {
        task_detail_row(ui, p, tr!("Hiba oka", "Error reason"), &error_detail_text(&t.error_detail));
        if t.status == "error" && (t.error_detail == "file_not_exist" || (t.size > 0 && t.downloaded >= t.size)) {
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(muted(
                    p,
                    tr!(
                        "Átnevezés vagy áthelyezés után a torrent csak akkor tudna seedelni, ha az eredeti fájlnevek és mappaszerkezet ismét megvannak. A hibás feladatot befejezettnek jelölheted, vagy törölheted a fájlok megtartásával.",
                        "After renaming/moving, the torrent can only seed again if the original file names and folder structure exist again. You can mark the errored task as finished, or delete it while keeping the files."
                    ),
                ))
                .wrap(true),
            );
        }
    }

    if !t.files.is_empty() || !t.title.trim().is_empty() {
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);
        let clicked = task_files_section(ui, p, t);
        if clicked.is_some() {
            clicked_file = clicked;
        }
    }

    if !t.trackers.is_empty() {
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);
        task_trackers_section(ui, p, t);
    }
    clicked_file
}

// ───────────────────────── Application ─────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Downloads,
    System,
    Maintenance,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TaskSource {
    DownloadStation,
    QBittorrent,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TaskFilter {
    All,
    Done,
    Unfinished,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum TrackerChoice {
    All,
    Hidden,
    Allowed,
    Tag(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TaskSort {
    Added,
    Name,
    Size,
    Downloaded,
    Completed,
    Progress,
    Speed,
    Eta,
}

impl TaskSort {
    const ALL: [TaskSort; 8] = [
        TaskSort::Added,
        TaskSort::Name,
        TaskSort::Size,
        TaskSort::Downloaded,
        TaskSort::Completed,
        TaskSort::Progress,
        TaskSort::Speed,
        TaskSort::Eta,
    ];

    fn label(self) -> &'static str {
        match self {
            TaskSort::Added => tr!("Hozzáadva", "Added"),
            TaskSort::Name => tr!("Név (ABC)", "Name (A-Z)"),
            TaskSort::Size => tr!("Méret", "Size"),
            TaskSort::Downloaded => tr!("Letöltve", "Downloaded"),
            TaskSort::Completed => tr!("Befejezve", "Completed"),
            TaskSort::Progress => tr!("Haladás", "Progress"),
            TaskSort::Speed => tr!("Sebesség", "Speed"),
            TaskSort::Eta => tr!("Hátralévő idő", "Time left"),
        }
    }

    fn default_desc(self) -> bool {
        !matches!(self, TaskSort::Name | TaskSort::Eta)
    }
}

fn cmp_tasks(a: &Task, b: &Task, sort: TaskSort) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match sort {
        TaskSort::Added => a.create_time.cmp(&b.create_time),
        TaskSort::Name => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
        TaskSort::Size => a.size.cmp(&b.size),
        TaskSort::Downloaded => a.downloaded.cmp(&b.downloaded),
        TaskSort::Completed => a.completed_time.cmp(&b.completed_time),
        TaskSort::Progress => {
            let pa = if a.size > 0 { a.downloaded as f64 / a.size as f64 } else { 0.0 };
            let pb = if b.size > 0 { b.downloaded as f64 / b.size as f64 } else { 0.0 };
            pa.partial_cmp(&pb).unwrap_or(Ordering::Equal)
        }
        TaskSort::Speed => a.speed_down.cmp(&b.speed_down),
        TaskSort::Eta => task_eta_secs(a)
            .unwrap_or(u64::MAX)
            .cmp(&task_eta_secs(b).unwrap_or(u64::MAX)),
    }
}

fn sort_tasks(tasks: &mut [Task], sort: TaskSort, desc: bool) {
    tasks.sort_by(|a, b| {
        let primary = if desc { cmp_tasks(b, a, sort) } else { cmp_tasks(a, b, sort) };
        primary.then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
}

#[derive(Clone, Copy, PartialEq, Default)]
enum PickerTarget {
    #[default]
    AddForm,
    EditDest,
}

#[derive(Clone, Default)]
struct FolderPicker {
    path: String,
    entries: Vec<FolderEntry>,
    loading: bool,
    error: Option<String>,
    target: PickerTarget,
    /// Warning shown when the typed/last folder was unavailable and we fell back
    notice: Option<String>,
    /// If the current request fails, try this next (None = root shares)
    fallback_request: Option<Option<String>>,
    retry_notice: Option<String>,
}

#[derive(Clone)]
struct EditDestReq {
    ids: Vec<String>,
    title: String,
    value: String,
}

fn folder_parent(path: &str) -> String {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(0) | None => String::new(),
        Some(i) => p[..i].to_string(),
    }
}

#[derive(Clone)]
struct DeleteReq {
    ids: Vec<String>,
    /// Subset of `ids` that has downloaded files on the NAS
    file_ids: Vec<String>,
    title: String,
    files: bool,
}

fn task_has_files(t: &Task) -> bool {
    t.downloaded > 0 || matches!(t.status.as_str(), "finished" | "seeding")
}

const CMD_DSM_CHECK: &str = "/usr/syno/sbin/synoupgrade --check";
const CMD_DSM_DOWNLOAD: &str = "/usr/syno/sbin/synoupgrade --download";
const CMD_DSM_START: &str = "/usr/syno/sbin/synoupgrade --start";
const CMD_PKG_UPGRADE: &str = "/usr/syno/bin/synopkg upgradeall";

#[derive(Clone, Copy, PartialEq)]
enum SshKind {
    DsmCheck,
    DsmDownload,
    DsmStart,
    PkgUpgrade,
    Container,
    Custom,
}

#[derive(Clone, Copy, PartialEq)]
enum ContOp {
    Start,
    Stop,
    Restart,
    Update,
}

impl ContOp {
    fn label(self) -> &'static str {
        match self {
            ContOp::Start => tr!("Indítás", "Start"),
            ContOp::Stop => tr!("Leállítás", "Stop"),
            ContOp::Restart => tr!("Újraindítás", "Restart"),
            ContOp::Update => tr!("Frissítés", "Update"),
        }
    }
}

/// Checks the container name before it ends up in a shell command (Docker only allows these characters)
fn safe_cname(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 128
        && !n.starts_with(['-', '.'])
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Shell command to update a Compose project: pull + up -d, then compare the image ID
fn update_script(name: &str, cp: &Compose) -> Result<String, String> {
    let path_ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || " /._-+@:~".contains(c));
    let ident = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    if cp.workdir.is_empty() {
        return Err(tr!("A Compose-projekt mappája ismeretlen, ezért nem tudom automatikusan frissíteni.", "The Compose project folder is unknown, so it cannot be updated automatically.").into());
    }
    if !ident(&cp.project) || !ident(&cp.service) || !path_ok(&cp.workdir) || !cp.files.iter().all(|f| path_ok(f)) {
        return Err(tr!("A Compose-projekt adatai szokatlan karaktereket tartalmaznak, ezért biztonsági okból nem frissítem automatikusan.", "The Compose project data contains unusual characters, so it is not updated automatically for safety.").into());
    }
    let files: String = cp.files.iter().map(|f| format!(" -f \"{}\"", f)).collect();
    Ok(format!(
        "if docker compose version >/dev/null 2>&1; then DC=\"docker compose\"; \
         elif command -v docker-compose >/dev/null 2>&1; then DC=docker-compose; \
         else echo \"{nodc}\"; exit 127; fi; \
         cd \"{wd}\" || exit 1; \
         B=$(docker inspect -f \"{{{{.Image}}}}\" {name} 2>/dev/null); \
         $DC -p \"{pr}\"{files} pull {sv} 2>&1 && $DC -p \"{pr}\"{files} up -d {sv} 2>&1; RC=$?; \
         A=$(docker inspect -f \"{{{{.Image}}}}\" {name} 2>/dev/null); \
         if [ \"$B\" != \"$A\" ]; then echo \"##RESULT updated\"; else echo \"##RESULT uptodate\"; fi; exit $RC",
        wd = cp.workdir,
        name = name,
        pr = cp.project,
        sv = cp.service,
        files = files,
        nodc = tr!("A docker compose nem található a NAS-on.", "docker compose was not found on the NAS."),
    ))
}

fn container_summary(label: &str, code: i32, out: &str) -> Summary {
    let res = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("##RESULT ").map(|r| r.trim().to_string()));
    let tail: Vec<String> = {
        let all: Vec<&str> = out
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty() && !l.starts_with("##RESULT"))
            .collect();
        let from = all.len().saturating_sub(5);
        all[from..].iter().map(|l| l.chars().take(180).collect()).collect()
    };
    if code != 0 {
        return Summary { ok: false, title: trf!("{}: hibával tért vissza (kód: {}).", "{}: finished with an error (code: {}).", label, code), lines: tail };
    }
    match res.as_deref() {
        Some("updated") => Summary { ok: true, title: trf!("{}: az image frissült, a konténer újra lett létrehozva.", "{}: the image was updated and the container was recreated.", label), lines: vec![] },
        Some("uptodate") => Summary { ok: true, title: trf!("{}: már a legfrissebb image fut, nem történt változás.", "{}: already running the latest image, nothing changed.", label), lines: vec![] },
        _ => Summary { ok: true, title: trf!("{}: kész.", "{}: done.", label), lines: vec![] },
    }
}

struct Summary {
    ok: bool,
    title: String,
    lines: Vec<String>,
}

struct App {
    metrics: Metrics,
    /// Time range of the charts in seconds
    range: f32,
    /// Expanded downloads / containers (chart details)
    exp_tasks: HashSet<String>,
    expanded: HashSet<String>,
    /// Previous counter values per container, for computing rates
    cum: HashMap<String, (Instant, f64, f64, f64, f64)>,
    confirm_cont: Option<(ContOp, String)>,
    cont_summary: Option<Summary>,
    cont_label: String,
    ssh_kind: SshKind,
    ssh_run_out: String,
    ssh_summary: Option<Summary>,
    probe: Option<Probe>,
    probe_err: Option<String>,
    probe_running: bool,
    probe_tried: bool,
    probe_auto: bool,
    probe_last: Instant,
    probe_at: String,
    cfg: Config,
    host: String,
    user: String,
    pass: String,
    otp: String,
    insecure: bool,
    smb_host: String,
    qb_use: bool,
    qb_url: String,
    qb_user: String,
    qb_pass: String,
    task_source: TaskSource,
    task_filter: TaskFilter,
    tracker_choice: TrackerChoice,
    ratio_over_one: bool,
    task_sort: TaskSort,
    task_sort_desc: bool,
    dark: bool,
    show_settings: bool,
    remember: bool,
    /// Editable tracker blacklist (checkbox list in Settings, applied on Save)
    tracker_blacklist_edit: Vec<String>,
    search: String,

    logged_in: bool,
    connecting: bool,
    status: String,
    status_is_error: bool,

    links: String,
    /// Local .torrent files waiting to be uploaded
    torrents: Vec<PathBuf>,
    dest: String,
    tasks: Vec<Task>,
    /// Multi-selected task IDs for batch actions
    selected: HashSet<String>,
    /// Torrent IDs for which automatic seeding was already requested this session
    auto_seed_attempted: HashSet<String>,
    /// Delete awaiting confirmation
    confirm_delete: Option<DeleteReq>,
    /// Graphical destination folder picker modal
    folder_picker: Option<FolderPicker>,
    /// Edit destination modal for existing task(s)
    edit_dest: Option<EditDestReq>,
    /// Last folder opened/chosen in the folder picker (File Station path, e.g. "/homes/user/Downloads")
    last_browse_path: String,
    tab: Tab,
    tasks_loaded: bool,
    sys: Option<SysInfo>,
    sys_pending: bool,
    last_sys: Instant,
    ssh_port: String,
    ssh_log: String,
    ssh_running: bool,
    ssh_cmd: String,
    ssh_sudo: bool,
    jellyfin_dir: String,
    jellyfin_config: String,
    confirm_upgrade: bool,

    tx: Sender<Cmd>,
    rx: Receiver<Event>,
    last_refresh: Instant,
    tray: Option<tray::Tray>,
    /// Window hidden to the tray (still polling/notifying in the background)
    hidden: bool,
    /// Real quit requested from the tray menu
    quitting: bool,
    last_metrics_save: Instant,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        let ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || worker(cmd_rx, ev_tx, ctx));
        // Low-frequency repaint tick so background polling and notifications also work when
        // the window is unfocused (without egui's broken repaint_after timer).
        let tick_ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            tick_ctx.request_repaint();
        });

        let cfg = load_config();
        let cfg_remember = cfg.remember;
        let cfg_dest = cfg.dest.clone();
        let cfg_ssh_cmd = cfg.ssh_cmd.clone();
        let cfg_jellyfin_dir = cfg.jellyfin_dir.clone();
        let cfg_jellyfin_config = cfg.jellyfin_config.clone();
        let initial_task_source = if cfg.qb_use { TaskSource::QBittorrent } else { TaskSource::DownloadStation };
        set_lang_en(cfg.lang == "en");
        setup_fonts(&cc.egui_ctx);
        apply_theme(&cc.egui_ctx, &Pal::new(cfg.dark), cfg.dark);
        let tray = tray::Tray::new(&cc.egui_ctx);
        single_instance::start_show_listener(cc.egui_ctx.clone());

        let mut metrics = Metrics::default();
        metrics.load_history();
        let mut app = App {
            metrics,
            range: 900.0,
            exp_tasks: HashSet::new(),
            expanded: HashSet::new(),
            cum: HashMap::new(),
            confirm_cont: None,
            cont_summary: None,
            cont_label: String::new(),
            ssh_kind: SshKind::Custom,
            ssh_run_out: String::new(),
            ssh_summary: None,
            probe: None,
            probe_err: None,
            probe_running: false,
            probe_tried: false,
            probe_auto: true,
            probe_last: Instant::now(),
            probe_at: String::new(),
            host: cfg.host.clone(),
            user: cfg.user.clone(),
            insecure: cfg.insecure,
            smb_host: cfg.smb_host.clone(),
            qb_use: cfg.qb_use,
            qb_url: cfg.qb_url.clone(),
            qb_user: cfg.qb_user.clone(),
            qb_pass: String::new(),
            task_source: initial_task_source,
            task_filter: TaskFilter::All,
            tracker_choice: TrackerChoice::All,
            ratio_over_one: false,
            task_sort: TaskSort::Added,
            task_sort_desc: true,
            ssh_port: cfg.ssh_port.clone(),
            dark: cfg.dark,
            show_settings: false,
            remember: cfg_remember,
            tracker_blacklist_edit: cfg.tracker_blacklist.clone(),
            search: String::new(),
            cfg,
            pass: String::new(),
            otp: String::new(),
            logged_in: false,
            connecting: false,
            status: tr!("Add meg a NAS adatait és jelentkezz be.", "Enter your NAS details and sign in.").into(),
            status_is_error: false,
            links: String::new(),
            torrents: Vec::new(),
            dest: cfg_dest,
            tasks: Vec::new(),
            selected: HashSet::new(),
            auto_seed_attempted: HashSet::new(),
            confirm_delete: None,
            folder_picker: None,
            edit_dest: None,
            last_browse_path: String::new(),
            tab: Tab::Downloads,
            tasks_loaded: false,
            sys: None,
            sys_pending: false,
            last_sys: Instant::now(),
            ssh_log: String::new(),
            ssh_running: false,
            ssh_cmd: cfg_ssh_cmd,
            ssh_sudo: true,
            jellyfin_dir: cfg_jellyfin_dir,
            jellyfin_config: cfg_jellyfin_config,
            confirm_upgrade: false,
            tx: cmd_tx,
            rx: ev_rx,
            last_refresh: Instant::now(),
            tray,
            hidden: false,
            quitting: false,
            last_metrics_save: Instant::now(),
        };
        #[cfg(windows)]
        migrate_legacy_did(&app.cfg, &app.did_key());
        if !app.qb_url.trim().is_empty() && !app.qb_user.trim().is_empty() {
            if let Some(pw) = secret::load(&app.qb_secret_key()) {
                app.qb_pass = pw;
            }
        }
        // Automatic sign-in if the password is saved
        if app.remember && !app.host.trim().is_empty() && !app.user.trim().is_empty() {
            if let Some(pw) = secret::load(&app.secret_key()) {
                app.pass = pw;
                app.connect();
            }
        }
        app
    }

    /// Key of the saved password in the credential manager
    fn secret_key(&self) -> String {
        format!("{}@{}", self.user.trim(), self.base_url())
    }

    /// Key of the saved 2FA device token in the credential manager
    fn did_key(&self) -> String {
        format!("{}@{}#did", self.user.trim(), self.base_url())
    }

    /// Key of the saved qBittorrent WebUI password in the credential manager
    fn qb_secret_key(&self) -> String {
        format!("qb:{}@{}", self.qb_user.trim(), self.qb_url.trim().trim_end_matches('/'))
    }

    fn qb_creds(&self) -> QbCreds {
        QbCreds {
            enabled: self.qb_use,
            url: self.qb_url.trim().trim_end_matches('/').to_string(),
            user: self.qb_user.trim().to_string(),
            pass: self.qb_pass.clone(),
            insecure: self.insecure,
        }
    }

    fn base_url(&self) -> String {
        let h = self.host.trim().trim_end_matches('/');
        if h.starts_with("http://") || h.starts_with("https://") {
            h.to_string()
        } else {
            format!("http://{}", h)
        }
    }

    fn info(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.status_is_error = false;
    }

    fn error(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.status_is_error = true;
    }

    fn connect(&mut self) {
        if self.host.trim().is_empty() || self.user.trim().is_empty() {
            self.error(tr!("A cím és a felhasználónév kötelező.", "Address and username are required."));
            return;
        }
        self.connecting = true;
        self.info(tr!("Kapcsolódás…", "Connecting…"));
        let _ = self.tx.send(Cmd::Login(Creds {
            base: self.base_url(),
            user: self.user.trim().to_string(),
            pass: self.pass.clone(),
            otp: self.otp.clone(),
            did: secret::load(&self.did_key()).unwrap_or_default(),
            insecure: self.insecure,
        }));
        let _ = self.tx.send(Cmd::SetQb(self.qb_creds()));
        let _ = self.tx.send(Cmd::SetSource(self.task_source));
    }

    fn poll_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::LoggedIn { did } => {
                    self.tasks_loaded = false;
                    self.selected.clear();
                    self.logged_in = true;
                    self.connecting = false;
                    self.otp.clear();
                    self.cfg.host = self.host.clone();
                    self.cfg.user = self.user.clone();
                    self.cfg.insecure = self.insecure;
                    self.cfg.smb_host = self.smb_host.clone();
                    self.cfg.dark = self.dark;
                    self.cfg.remember = self.remember;
                    self.cfg.dest = self.dest.trim().to_string();
                    let key = self.secret_key();
                    if self.remember {
                        secret::save(&key, &self.pass);
                    } else {
                        secret::delete(&key);
                    }
                    if let Some(d) = did {
                        if !d.trim().is_empty() {
                            secret::save(&self.did_key(), d.trim());
                        }
                    }
                    save_config(&self.cfg);
                    self.info(tr!("Csatlakozva.", "Connected."));
                    let _ = self.tx.send(Cmd::Refresh);
                    self.last_refresh = Instant::now();
                }
                Event::LoggedOut => {
                    self.logged_in = false;
                    self.connecting = false;
                    self.tasks.clear();
                    self.selected.clear();
                    self.auto_seed_attempted.clear();
                    self.confirm_delete = None;
                    self.folder_picker = None;
                    self.edit_dest = None;
                    self.last_browse_path.clear();
                    self.tasks_loaded = false;
                    self.metrics.save_history();
                    self.metrics = Metrics::default();
                    self.cum.clear();
                    self.expanded.clear();
                    self.exp_tasks.clear();
                    self.confirm_cont = None;
                    self.cont_summary = None;
                    self.probe_auto = true;
                    self.probe = None;
                    self.probe_err = None;
                    self.probe_running = false;
                    self.probe_tried = false;
                    self.sys = None;
                    self.sys_pending = false;
                    self.info(tr!("Kijelentkezve.", "Signed out."));
                }
                Event::Tasks(t) => {
                    let prev_status: HashMap<String, String> = self
                        .tasks
                        .iter()
                        .map(|x| (x.id.clone(), x.status.clone()))
                        .collect();
                    // Notify only on transitions to a finished/seeding state after an initial load
                    let notify_titles: Vec<String> = if self.tasks_loaded {
                        t.iter()
                            .filter_map(|x| {
                                let prev = prev_status.get(&x.id)?;
                                (!task_is_done_status(prev) && task_is_done_status(&x.status))
                                    .then(|| x.title.clone())
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let auto_seed = if self.tasks_loaded {
                        auto_seed_targets(&t, &prev_status, &self.auto_seed_attempted)
                    } else {
                        Vec::new()
                    };
                    self.metrics.begin();
                    let stat_prefix = task_source_prefix(self.task_source);
                    let (mut down, mut up) = (0.0f32, 0.0f32);
                    for x in &t {
                        down += x.speed_down as f32;
                        up += x.speed_up as f32;
                        if matches!(x.status.as_str(), "downloading" | "seeding") {
                            self.metrics.put(&task_series_key(self.task_source, &x.id, "down"), x.speed_down as f32);
                            self.metrics.put(&task_series_key(self.task_source, &x.id, "up"), x.speed_up as f32);
                        }
                    }
                    self.metrics.put(&format!("dl:{}:down", stat_prefix), down);
                    self.metrics.put(&format!("dl:{}:up", stat_prefix), up);
                    let live: HashSet<String> = t.iter().map(|x| x.id.clone()).collect();
                    self.selected.retain(|id| live.contains(id));
                    self.auto_seed_attempted.retain(|id| live.contains(id));
                    for id in &auto_seed {
                        self.auto_seed_attempted.insert(id.clone());
                    }
                    self.tasks = t;
                    self.tasks_loaded = true;
                    for title in notify_titles {
                        notify_download_done(&title);
                    }
                    if !auto_seed.is_empty() {
                        self.info(trf!(
                            "Automatikus seedelés indítása ({} torrent)…",
                            "Starting seeding automatically ({} torrent(s))…",
                            auto_seed.len()
                        ));
                        let _ = self.tx.send(Cmd::Resume(auto_seed));
                    }
                }
                Event::Info(s) => self.info(s),
                Event::Sys(s) => {
                    self.metrics.begin();
                    let m = &mut self.metrics;
                    if let Some(v) = s.cpu { m.put("cpu", v); }
                    if let Some(v) = s.mem { m.put("mem", v); }
                    if let Some(v) = s.swap { m.put("swap", v); }
                    if s.cpu.is_some() || s.mem.is_some() {
                        m.put("rx", s.rx as f32);
                        m.put("tx", s.tx as f32);
                    }
                    if let Some((a, b, c)) = s.load {
                        m.put("load:1", a);
                        m.put("load:5", b);
                        m.put("load:15", c);
                    }
                    if let Some(v) = s.disk_r { m.put("dio:r", v as f32); }
                    if let Some(v) = s.disk_w { m.put("dio:w", v as f32); }
                    if let Some(v) = s.disk_util { m.put("dio:util", v); }
                    if let Some(t) = s.temp { m.put("temp", t as f32); }
                    for d in &s.disks {
                        if let Some(t) = d.temp { m.put(&format!("dt:{}", d.name), t as f32); }
                    }
                    for v in &s.volumes {
                        if v.total > 0 {
                            m.put(&format!("vol:{}", v.name), 100.0 * v.used as f32 / v.total as f32);
                        }
                    }
                    m.gc();
                    self.sys = Some(s);
                    self.sys_pending = false;
                }
                Event::SshOut(t) => {
                    self.ssh_run_out.push_str(&t);
                    self.ssh_log.push_str(&t);
                    if self.ssh_log.len() > 200_000 {
                        let cut = self.ssh_log.len() - 150_000;
                        let cut = (cut..self.ssh_log.len()).find(|i| self.ssh_log.is_char_boundary(*i)).unwrap_or(0);
                        self.ssh_log.drain(..cut);
                    }
                }
                Event::SshDone(r) => {
                    self.ssh_running = false;
                    let container = self.ssh_kind == SshKind::Container;
                    match r {
                        Ok(code) => {
                            self.ssh_log.push_str(&trf!("\n[kilépési kód: {}]\n", "\n[exit code: {}]\n", code));
                            if container {
                                self.ssh_summary = None;
                                self.cont_summary = Some(container_summary(&self.cont_label, code, &self.ssh_run_out));
                            } else {
                                self.ssh_summary = summarize(self.ssh_kind, code, &self.ssh_run_out);
                            }
                            self.info(tr!("SSH parancs lefutott.", "SSH command finished."));
                        }
                        Err(e) => {
                            self.ssh_log.push_str(&trf!("\n[hiba] {}\n", "\n[error] {}\n", e));
                            let sm = Summary { ok: false, title: tr!("A parancs nem futott le", "The command did not run").into(), lines: vec![e.clone()] };
                            if container {
                                self.cont_summary = Some(Summary { title: trf!("{}: nem sikerült", "{}: failed", self.cont_label), ..sm });
                            } else {
                                self.ssh_summary = Some(sm);
                            }
                            self.error(e);
                        }
                    }
                    if container {
                        // Read the new state right away
                        self.probe_tried = false;
                    }
                }
                Event::Probe(r) => {
                    self.probe_running = false;
                    self.probe_last = Instant::now();
                    match r {
                        Ok(pr) => {
                            let mut merged = self.probe.take().unwrap_or_default();
                            let (has_docker, has_smart) = (pr.has_docker, pr.has_smart);
                            if has_docker {
                                let mut conts = pr.containers;
                                self.apply_rates(&mut conts);
                                self.record_containers(&conts);
                                merged.containers = conts;
                                merged.notes = pr.notes;
                            } else if !has_smart {
                                merged.notes = pr.notes;
                            }
                            if has_smart {
                                merged.smart = pr.smart;
                            }
                            self.probe = Some(merged);
                            self.probe_err = None;
                            self.probe_at = chrono::Local::now().format("%H:%M:%S").to_string();
                        }
                        Err(e) => {
                            // Don't retry over and over with wrong SSH credentials (DSM may ban the address)
                            if self.probe_auto {
                                self.probe_auto = false;
                                self.probe_err = Some(trf!("{} – az automatikus lekérdezést kikapcsoltam.", "{} – automatic polling has been turned off.", e));
                            } else {
                                self.probe_err = Some(e);
                            }
                        }
                    }
                }
                Event::SshFingerprint(fp) => {
                    self.cfg.ssh_fp = fp;
                    save_config(&self.cfg);
                }
                Event::Folders(r) => {
                    let mut retry: Option<Option<String>> = None;
                    let mut loaded_path: Option<String> = None;
                    if let Some(fp) = self.folder_picker.as_mut() {
                        match r {
                            Ok((path, entries)) => {
                                fp.path = path.clone();
                                fp.entries = entries;
                                fp.loading = false;
                                fp.error = None;
                                fp.fallback_request = None;
                                fp.retry_notice = None;
                                loaded_path = Some(path);
                            }
                            Err(e) => {
                                if let Some(next) = fp.fallback_request.take() {
                                    fp.notice = fp.retry_notice.take();
                                    fp.loading = true;
                                    fp.error = None;
                                    retry = Some(next);
                                } else {
                                    fp.loading = false;
                                    fp.error = Some(e);
                                }
                            }
                        }
                    }
                    if let Some(p) = loaded_path {
                        if !p.is_empty() {
                            self.last_browse_path = p;
                        }
                    }
                    if let Some(next) = retry {
                        let _ = self.tx.send(Cmd::ListFolders(next));
                    }
                }
                Event::Error(s) => {
                    self.connecting = false;
                    self.tasks_loaded = true;
                    self.error(s);
                }
            }
        }
    }

    /// Rate from network and disk counters (difference of two samples)
    fn apply_rates(&mut self, conts: &mut [ContainerInfo]) {
        let now = Instant::now();
        for c in conts.iter_mut() {
            if !c.has_stats {
                continue;
            }
            if let Some((t0, rx0, tx0, br0, bw0)) = self.cum.get(&c.name).copied() {
                let dt = now.duration_since(t0).as_secs_f64();
                if dt >= 1.0 {
                    // The counter resets on reboot: report 0 in that case
                    let rate = |cur: f64, prev: f64| if cur >= prev { (cur - prev) / dt } else { 0.0 };
                    c.rx_rate = Some(rate(c.rx_b, rx0));
                    c.tx_rate = Some(rate(c.tx_b, tx0));
                    c.br_rate = Some(rate(c.br_b, br0));
                    c.bw_rate = Some(rate(c.bw_b, bw0));
                }
            }
            self.cum.insert(c.name.clone(), (now, c.rx_b, c.tx_b, c.br_b, c.bw_b));
        }
    }

    fn record_containers(&mut self, conts: &[ContainerInfo]) {
        self.metrics.begin();
        let (mut cpu, mut mem) = (0.0f32, 0.0f32);
        let (mut rx, mut tx, mut br, mut bw) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let (mut any_net, mut any_blk) = (false, false);
        for c in conts.iter().filter(|c| c.has_stats) {
            let m = &mut self.metrics;
            m.put(&ck(&c.name, "cpu"), c.cpu_pct);
            m.put(&ck(&c.name, "mem"), c.mem_b as f32);
            cpu += c.cpu_pct;
            mem += c.mem_b as f32;
            if let (Some(a), Some(b)) = (c.rx_rate, c.tx_rate) {
                m.put(&ck(&c.name, "rx"), a as f32);
                m.put(&ck(&c.name, "tx"), b as f32);
                rx += a;
                tx += b;
                any_net = true;
            }
            if let (Some(a), Some(b)) = (c.br_rate, c.bw_rate) {
                m.put(&ck(&c.name, "br"), a as f32);
                m.put(&ck(&c.name, "bw"), b as f32);
                br += a;
                bw += b;
                any_blk = true;
            }
        }
        let m = &mut self.metrics;
        if conts.iter().any(|c| c.has_stats) {
            m.put("docker:cpu", cpu);
            m.put("docker:mem", mem);
        }
        if any_net {
            m.put("docker:rx", rx as f32);
            m.put("docker:tx", tx as f32);
        }
        if any_blk {
            m.put("docker:br", br as f32);
            m.put("docker:bw", bw as f32);
        }
    }

    fn run_container_op(&mut self, op: ContOp, name: &str) {
        if self.ssh_running {
            return;
        }
        if !safe_cname(name) {
            self.error(tr!("Érvénytelen konténernév.", "Invalid container name."));
            return;
        }
        let body = match op {
            ContOp::Start => format!("docker start {} 2>&1", name),
            ContOp::Stop => format!("docker stop {} 2>&1", name),
            ContOp::Restart => format!("docker restart {} 2>&1", name),
            ContOp::Update => {
                let cp = self
                    .probe
                    .as_ref()
                    .and_then(|p| p.containers.iter().find(|c| c.name == name))
                    .and_then(|c| c.compose.clone());
                match cp {
                    Some(cp) => match update_script(name, &cp) {
                        Ok(sc) => sc,
                        Err(e) => {
                            self.error(e);
                            return;
                        }
                    },
                    None => {
                        self.error(tr!("Ez a konténer nem Docker Compose projekt része, ezért innen nem frissíthető.", "This container is not part of a Docker Compose project, so it cannot be updated from here."));
                        return;
                    }
                }
            }
        };
        self.cont_label = format!("{} – {}", op.label(), name);
        self.cont_summary = None;
        let cmd = format!("sh -c '{}{}'", SH_PATH, body);
        self.start_ssh_as(SshKind::Container, &cmd, true);
    }

    /// Switches the UI language between Hungarian and English and saves the choice
    fn switch_lang(&mut self) {
        let en = !is_en();
        set_lang_en(en);
        self.cfg.lang = if en { "en" } else { "hu" }.to_string();
        save_config(&self.cfg);
    }

    fn set_dark(&mut self, ctx: &egui::Context, dark: bool) {
        self.dark = dark;
        self.cfg.dark = dark;
        apply_theme(ctx, &Pal::new(dark), dark);
        save_config(&self.cfg);
    }

    fn persist_dest(&mut self) {
        let dest = self.dest.trim().to_string();
        if self.cfg.dest != dest {
            self.cfg.dest = dest;
            save_config(&self.cfg);
        }
    }

    fn open_folder_picker(&mut self, typed_dest: &str, target: PickerTarget) {
        let typed = typed_dest
            .trim()
            .trim_matches(['/', '\\'])
            .replace('\\', "/");
        let last = self.last_browse_path.clone();
        let (request, fallback, retry_notice) = if !typed.is_empty() {
            let typed_path = format!("/{}", typed);
            let msg = if last.is_empty() {
                trf!(
                    "A megadott célmappa nem található vagy nem érhető el: {}. A megosztott mappák listája jelenik meg.",
                    "The typed destination folder was not found or is not accessible: {}. Showing shared folders.",
                    typed_path
                )
            } else {
                trf!(
                    "A megadott célmappa nem található vagy nem érhető el: {}. A legutóbbi mappából indulunk.",
                    "The typed destination folder was not found or is not accessible: {}. Starting from the last folder.",
                    typed_path
                )
            };
            (
                Some(typed_path),
                Some(if last.is_empty() { None } else { Some(last) }),
                Some(msg),
            )
        } else if !last.is_empty() {
            let msg = trf!(
                "A legutóbbi mappa már nem érhető el: {}. A megosztott mappák listája jelenik meg.",
                "The last folder is no longer available: {}. Showing shared folders.",
                last
            );
            (Some(last), Some(None), Some(msg))
        } else {
            (None, None, None)
        };
        self.folder_picker = Some(FolderPicker {
            loading: true,
            target,
            fallback_request: fallback,
            retry_notice,
            ..Default::default()
        });
        let _ = self.tx.send(Cmd::ListFolders(request));
    }

    fn tray_status_text(&self) -> String {
        if !self.logged_in {
            return tr!("SynoDash – nincs bejelentkezve", "SynoDash – not signed in").into();
        }
        let active = self.tasks.iter().filter(|t| t.status == "downloading").count();
        let paused = self.tasks.iter().filter(|t| t.status == "paused").count();
        let down: u64 = self.tasks.iter().map(|t| t.speed_down).sum();
        let up: u64 = self.tasks.iter().map(|t| t.speed_up).sum();
        let mut s = if self.tasks.is_empty() {
            tr!("SynoDash – nincs letöltés", "SynoDash – no downloads").to_string()
        } else {
            let mut h = trf!(
                "SynoDash – {} aktív · ↓ {}/s",
                "SynoDash – {} active · ↓ {}/s",
                active,
                fmt_bytes(down)
            );
            if up > 0 {
                h += &format!(" ↑ {}/s", fmt_bytes(up));
            }
            if paused > 0 {
                h += &trf!(" · {} szünetel", " · {} paused", paused);
            }
            h
        };
        if let Some(t) = self.tasks.iter().find(|t| t.status == "downloading") {
            let pct = if t.size > 0 {
                ((t.downloaded as f64 / t.size as f64) * 100.0).floor() as u32
            } else {
                0
            };
            let short: String = if t.title.chars().count() > 46 {
                format!("{}…", t.title.chars().take(45).collect::<String>())
            } else {
                t.title.clone()
            };
            s.push_str(&format!("\n{} – {}%", short, pct));
        }
        s
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        Pal::new(self.dark).bg.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();
        if single_instance::take_show_request() {
            self.hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        // Closing the window with the tray icon present hides it to the tray instead of exiting.
        // The tray menu's Quit item sets `quitting` and lets the close go through.
        let close_req = ctx.input(|i| i.viewport().close_requested());
        if close_req && self.tray.is_some() && !self.quitting {
            self.metrics.save_history();
            self.persist_dest();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden = true;
            self.info(tr!(
                "SynoDash a tálcán fut tovább. Kilépés: jobb klikk a tálca ikonon → Kilépés.",
                "SynoDash keeps running in the tray. To exit: right-click the tray icon → Quit."
            ));
        } else if close_req && self.tray.is_none() {
            self.metrics.save_history();
            self.persist_dest();
        }

        if self.logged_in {
            let dropped: Vec<PathBuf> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            });
            if !dropped.is_empty() {
                let mut added = 0;
                let mut wrong = false;
                for path in dropped {
                    let is_torrent = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("torrent"))
                        .unwrap_or(false);
                    if is_torrent {
                        if !self.torrents.contains(&path) {
                            self.torrents.push(path);
                            added += 1;
                        }
                    } else {
                        wrong = true;
                    }
                }
                if added > 0 {
                    self.tab = Tab::Downloads;
                    self.info(trf!(
                        "{} torrent fájl kiválasztva. Nyomd meg a Hozzáadás gombot a feltöltéshez.",
                        "{} torrent file(s) selected. Click Add to upload.",
                        added
                    ));
                } else if wrong {
                    self.error(tr!("Csak .torrent fájl tölthető fel.", "Only .torrent files can be uploaded."));
                }
            }
        }

        // Refresh faster when focused; slower in the background so tray status and
        // completion notifications keep working while the window is not focused.
        let focused = ctx.input(|i| i.focused);
        let refresh_every = if focused { 3 } else { 10 };
        if self.logged_in && self.last_refresh.elapsed() > Duration::from_secs(refresh_every) {
            let _ = self.tx.send(Cmd::Refresh);
            self.last_refresh = Instant::now();
        }

        // Tray icon: update the tooltip/status line and handle clicks/menu actions
        let tray_status = self.tray_status_text();
        let tray_action = if let Some(tray) = self.tray.as_mut() {
            tray.set_status(&tray_status);
            tray.poll()
        } else {
            tray::Action::None
        };
        match tray_action {
            tray::Action::Show => {
                self.hidden = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            tray::Action::PauseAll => {
                if self.logged_in {
                    let ids: Vec<String> = self
                        .tasks
                        .iter()
                        .filter(|t| can_pause(&t.status))
                        .map(|t| t.id.clone())
                        .collect();
                    if !ids.is_empty() {
                        let _ = self.tx.send(Cmd::Pause(ids));
                    }
                }
            }
            tray::Action::ResumeAll => {
                if self.logged_in {
                    let ids: Vec<String> = self
                        .tasks
                        .iter()
                        .filter(|t| can_resume(&t.status) || can_seed(t))
                        .map(|t| t.id.clone())
                        .collect();
                    if !ids.is_empty() {
                        let _ = self.tx.send(Cmd::Resume(ids));
                    }
                }
            }
            tray::Action::Quit => {
                // The window may be hidden to the tray, where ViewportCommand::Close does not
                // reliably end the process. Persist state, drop the tray icon and exit directly.
                self.metrics.save_history();
                self.persist_dest();
                self.quitting = true;
                self.tray = None;
                std::process::exit(0);
            }
            tray::Action::None => {}
        }
        // For the history we also collect data in the background (less often if the NAS tab isn't open)
        let sys_every = if self.tab == Tab::System { 5 } else { 15 };
        if self.logged_in
            && focused
            && !self.sys_pending
            && (self.sys.is_none() || self.last_sys.elapsed() > Duration::from_secs(sys_every))
        {
            self.sys_pending = true;
            self.last_sys = Instant::now();
            let _ = self.tx.send(Cmd::SysInfo);
        }
        // Docker: refreshed every 15 s on the NAS tab, less often in the background (only if Auto is on).
        // S.M.A.R.T. runs only on first load and manual refresh (so we don't wake the disks).
        let probe_every = if self.tab == Tab::System { 15 } else { 60 };
        if self.logged_in && focused && !self.probe_running {
            if self.tab == Tab::System && !self.probe_tried {
                let smart = self.probe.as_ref().map_or(true, |p| !p.has_smart && p.smart.is_empty());
                self.start_probe(true, smart);
            } else if self.probe_auto
                && self.probe.is_some()
                && self.probe_last.elapsed() > Duration::from_secs(probe_every)
            {
                self.start_probe(true, false);
            }
        }
        if !self.hidden && focused && (self.connecting || self.probe_running || self.ssh_running) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // Periodically persist the chart history (also while hidden to the tray)
        if self.last_metrics_save.elapsed() > Duration::from_secs(15) && !self.metrics.map.is_empty() {
            self.metrics.save_history();
            self.last_metrics_save = Instant::now();
        }

        // Hidden to the tray: keep polling/notifications above, but don't draw the window
        if self.hidden {
            return;
        }

        let p = Pal::new(self.dark);

        // Status bar
        egui::TopBottomPanel::bottom("status")
            .frame(Frame::none().fill(p.card).inner_margin(Margin::symmetric(16.0, 8.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                    let dot = if self.status_is_error {
                        p.destructive
                    } else if self.logged_in {
                        p.ok
                    } else {
                        p.muted_fg
                    };
                    ui.painter().circle_filled(r.center(), 3.5, dot);
                    let col = if self.status_is_error { p.destructive } else { p.muted_fg };
                    ui.label(RichText::new(&self.status).size(12.5).color(col));
                });
            });

        // Batch actions for selected tasks, pinned above the status bar so no scrolling is needed
        self.selection_bar_ui(ctx, &p);

        // Content
        let content_w = if self.logged_in { 960.0 } else { 420.0 };
        egui::CentralPanel::default()
            .frame(Frame::none().fill(p.bg))
            .show(ctx, |ui| {
                let side = ((ui.available_width() - content_w) / 2.0).max(20.0);
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    Frame::none()
                        .inner_margin(Margin { left: side, right: side, top: 24.0, bottom: 24.0 })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            if !self.logged_in && self.connecting {
                                self.loading_ui(ui, &p);
                            } else if !self.logged_in {
                                self.login_ui(ui, &p);
                            } else {
                                self.main_ui(ui, ctx, &p);
                            }
                        });
                });
            });

        self.delete_dialog(ctx, &p);
        self.upgrade_dialog(ctx, &p);
        self.cont_dialog(ctx, &p);
        if self.folder_picker.is_none() {
            self.edit_dest_dialog(ctx, &p);
        }
        self.folder_picker_dialog(ctx, &p);
    }
}

impl App {
    fn loading_ui(&mut self, ui: &mut Ui, p: &Pal) {
        ui.add_space(120.0);
        ui.vertical_centered(|ui| {
            loading_spinner(ui, 32.0, p.fg);
            ui.add_space(12.0);
            ui.label(RichText::new(tr!("Kapcsolódás a NAS-hoz…", "Connecting to the NAS…")).font(bold(16.0)).color(p.fg));
            ui.label(muted(p, self.host.trim().to_string()));
        });
    }

    fn login_ui(&mut self, ui: &mut Ui, p: &Pal) {
        let mut toggle_lang = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, p, tr!("English", "Magyar"), Variant::Ghost, true, false).on_hover_text(tr!("Switch to English", "Váltás magyarra")).clicked() {
                    toggle_lang = true;
                }
            });
        });
        if toggle_lang {
            self.switch_lang();
        }
        ui.add_space(8.0);
        ui.label(RichText::new("SynoDash").font(bold(24.0)).color(p.fg));
        ui.label(muted(p, "Download Station / qBittorrent"));
        ui.label(muted(p, tr!("Jelentkezz be a NAS-odra a letöltések kezeléséhez.", "Sign in to your NAS to manage your downloads.")));
        ui.add_space(8.0);

        let mut submit = false;
        card(ui, p, 20.0, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            field(ui, p, tr!("NAS címe", "NAS address"), &mut self.host, tr!("pl. 192.0.2.10:5000 vagy https://nas.example.com:5001", "e.g. 192.0.2.10:5000 or https://nas.example.com:5001"), false);
            ui.add_space(8.0);
            field(ui, p, tr!("Felhasználó", "Username"), &mut self.user, "", false);
            ui.add_space(8.0);
            let r1 = field(ui, p, tr!("Jelszó", "Password"), &mut self.pass, "", true);
            ui.add_space(8.0);
            let r2 = field(ui, p, tr!("2FA kód", "2FA code"), &mut self.otp, tr!("csak 2 lépcsős azonosításnál", "only for 2-step verification"), false);
            ui.add_space(8.0);
            field(
                ui,
                p,
                tr!("Hálózati mappa (mappák megnyitásához)", "Network folder (for opening folders)"),
                &mut self.smb_host,
                tr!("pl. MYNAS  (üresen a NAS címét használja)", "e.g. MYNAS  (leave empty to use the NAS address)"),
                false,
            );
            ui.add_space(10.0);
            ui.checkbox(
                &mut self.insecure,
                RichText::new(tr!("Önaláírt HTTPS tanúsítvány elfogadása", "Accept self-signed HTTPS certificate")).size(13.0),
            );
            ui.add_space(4.0);
            ui.checkbox(
                &mut self.remember,
                RichText::new(tr!("Emlékezz rám (automatikus belépés indításkor)", "Remember me (sign in automatically on startup)")).size(13.0),
            );
            ui.add_space(8.0);
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter && (!self.host.trim().is_empty() || !self.user.trim().is_empty() || r1.has_focus() || r2.has_focus()) {
                submit = true;
            }
            if button(ui, p, tr!("Bejelentkezés", "Sign in"), Variant::Primary, !self.connecting, true).clicked() {
                submit = true;
            }
        });
        if submit && !self.connecting {
            self.connect();
        }
    }

    fn main_ui(&mut self, ui: &mut Ui, ctx: &egui::Context, p: &Pal) {
        let active = self.tasks.iter().filter(|t| t.status == "downloading").count();
        let mut logout = false;
        let mut toggle_theme = false;
        let mut toggle_lang = false;
        let mut toggle_settings = false;
        let mut save_settings = false;

        // Header
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(tr!("Letöltések", "Downloads")).font(bold(24.0)).color(p.fg));
                ui.label(muted(p, trf!("{} feladat · {} aktív letöltés", "{} tasks · {} active downloads", self.tasks.len(), active)));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, p, tr!("Kijelentkezés", "Sign out"), Variant::Outline, true, false).on_hover_text(tr!("Kilép a NAS-ról (a mentett jelszó megmarad, ha az „Emlékezz rám” be van jelölve)", "Signs out of the NAS (the saved password is kept if “Remember me” is checked)")).clicked() {
                    logout = true;
                }
                if button(ui, p, tr!("Beállítások", "Settings"), Variant::Ghost, true, false).on_hover_text(tr!("Hálózati mappa és SSH port beállítása", "Set the network folder and SSH port")).clicked() {
                    toggle_settings = true;
                }
                let label = if self.dark { tr!("Világos téma", "Light theme") } else { tr!("Sötét téma", "Dark theme") };
                if button(ui, p, label, Variant::Ghost, true, false).on_hover_text(tr!("Világos/sötét téma váltása", "Switch between light and dark theme")).clicked() {
                    toggle_theme = true;
                }
                if button(ui, p, tr!("English", "Magyar"), Variant::Ghost, true, false).on_hover_text(tr!("Switch to English", "Váltás magyarra")).clicked() {
                    toggle_lang = true;
                }
            });
        });
        ui.add_space(8.0);

        if self.show_settings {
            let example = self
                .tasks
                .iter()
                .find(|t| !t.dest.is_empty())
                .map(|t| resolve_folder(&self.smb_host, &host_of(&self.base_url()), &t.dest).unwrap_or_default());
            card(ui, p, 16.0, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.label(RichText::new(tr!("Mappa megnyitása", "Open folder")).font(bold(15.0)).color(p.fg));
                ui.label(muted(
                    p,
                    tr!("Add meg a NAS gépnevét vagy IP-jét (pl. MYNAS), vagy egy megosztást (\\\\MYNAS\\homes), vagy egy hálózati meghajtó betűjelét (Z:). Üresen a bejelentkezési cím gépneve lesz.", "Enter the NAS host name or IP (e.g. MYNAS), a share (\\\\MYNAS\\homes) or a network drive letter (Z:). If left empty, the host name from the sign-in address is used."),
                ));
                ui.add(
                    TextEdit::singleline(&mut self.smb_host)
                        .hint_text(tr!("pl. MYNAS", "e.g. MYNAS"))
                        .desired_width(f32::INFINITY)
                        .margin(vec2(10.0, 8.0)),
                );
                ui.add_space(4.0);
                ui.label(RichText::new(tr!("SSH port (a Karbantartás fülhöz)", "SSH port (for the Maintenance tab)")).font(bold(13.0)).color(p.fg));
                ui.add(
                    TextEdit::singleline(&mut self.ssh_port)
                        .hint_text("22")
                        .desired_width(120.0)
                        .margin(vec2(10.0, 8.0)),
                );
                ui.add_space(8.0);
                ui.separator();
                ui.label(RichText::new(tr!("Letöltéskezelés qBittorrenttel", "Manage downloads with qBittorrent")).font(bold(15.0)).color(p.fg));
                ui.checkbox(
                    &mut self.qb_use,
                    RichText::new(tr!(
                        "qBittorrent használata a Download Station helyett",
                        "Use qBittorrent instead of Download Station"
                    ))
                    .size(13.0),
                );
                ui.add_space(6.0);
                field(
                    ui,
                    p,
                    tr!("qBittorrent WebUI URL", "qBittorrent WebUI URL"),
                    &mut self.qb_url,
                    "http://192.0.2.10:8080",
                    false,
                );
                ui.add_space(8.0);
                field(
                    ui,
                    p,
                    tr!("qBittorrent felhasználónév", "qBittorrent username"),
                    &mut self.qb_user,
                    "admin",
                    false,
                );
                ui.add_space(8.0);
                field(
                    ui,
                    p,
                    tr!("qBittorrent jelszó", "qBittorrent password"),
                    &mut self.qb_pass,
                    "",
                    true,
                );
                ui.label(muted(
                    p,
                    tr!(
                        "A jelszó a Windows Credential Managerbe kerül (nem a config.json-ba).",
                        "The password is stored in the Windows Credential Manager (not in config.json)."
                    ),
                ));
                ui.add_space(8.0);
                ui.separator();
                ui.label(
                    RichText::new(tr!(
                        "Trackerek a Mutatás listájában",
                        "Trackers in the Show dropdown"
                    ))
                    .font(bold(15.0))
                    .color(p.fg),
                );
                ui.label(muted(
                    p,
                    tr!(
                        "Pipáld be azokat a trackereket, amelyek megjelenjenek a Mutatás tracker listájában; a kipipálatlanok elrejtődnek. A sorokon és a keresőben továbbra is látszanak.",
                        "Tick the trackers that should appear in the Show tracker dropdown; unticked ones are hidden. They still show on task rows and remain searchable."
                    ),
                ));
                let mut all_tags: Vec<String> = Vec::new();
                for t in &self.tasks {
                    for tag in task_tracker_tags(t) {
                        if !all_tags.iter().any(|x| x.eq_ignore_ascii_case(&tag)) {
                            all_tags.push(tag);
                        }
                    }
                }
                for tag in &self.tracker_blacklist_edit {
                    let tag = tag.trim();
                    if !tag.is_empty() && !all_tags.iter().any(|x| x.eq_ignore_ascii_case(tag)) {
                        all_tags.push(tag.to_string());
                    }
                }
                all_tags.sort_by_key(|s| s.to_lowercase());
                if all_tags.is_empty() {
                    ui.label(muted(
                        p,
                        tr!(
                            "Jelenleg nincs ismert tracker (a lista a betöltött feladatokból épül fel).",
                            "No trackers known yet (the list is built from loaded tasks)."
                        ),
                    ));
                } else {
                    ui.label(muted(
                        p,
                        trf!("{} tracker", "{} trackers", all_tags.len()),
                    ));
                    ui.scope(|ui| {
                        // egui draws scroll handles with the widget inactive fill, which equals
                        // the card background in this theme; use the border color so the
                        // always-visible handle can actually be seen.
                        ui.visuals_mut().widgets.inactive.bg_fill = p.border;
                        egui::ScrollArea::vertical()
                            .id_source("tracker_blacklist_list")
                            .max_height(170.0)
                            .auto_shrink([false, true])
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                            )
                            .show(ui, |ui| {
                                for tag in &all_tags {
                                    let mut visible =
                                        !tracker_is_blacklisted(tag, &self.tracker_blacklist_edit);
                                    if ui.checkbox(&mut visible, tag).changed() {
                                        set_tracker_hidden(
                                            &mut self.tracker_blacklist_edit,
                                            tag,
                                            !visible,
                                        );
                                    }
                                }
                            });
                    });
                }
                ui.add_space(6.0);
                if let Some(e) = &example {
                    ui.label(muted(p, trf!("Így nyílik meg az első feladat mappája: {}", "This is how the first task's folder will open: {}", e)));
                }
                ui.add_space(2.0);
                if button(ui, p, tr!("Mentés", "Save"), Variant::Primary, true, false).on_hover_text(tr!("A beállítások mentése", "Save settings")).clicked() {
                    save_settings = true;
                }
            });
            ui.add_space(8.0);
        }

        // Tabs
        ui.horizontal(|ui| {
            for (t, label) in [
                (Tab::Downloads, tr!("Letöltések", "Downloads")),
                (Tab::System, tr!("NAS állapot", "NAS status")),
                (Tab::Maintenance, tr!("Karbantartás (SSH)", "Maintenance (SSH)")),
            ] {
                let v = if self.tab == t { Variant::Primary } else { Variant::Ghost };
                let tip = match t {
                    Tab::Downloads => tr!("Letöltések kezelése", "Manage downloads"),
                    Tab::System => tr!("A NAS terhelése, tárhelye, lemezei és konténerei", "NAS load, storage, disks and containers"),
                    Tab::Maintenance => tr!("DSM- és csomagfrissítés SSH-n keresztül", "DSM and package updates over SSH"),
                };
                if button(ui, p, label, v, true, false).on_hover_text(tip).clicked() {
                    self.tab = t;
                }
            }
        });
        ui.add_space(8.0);

        // Header actions
        if logout {
            let _ = self.tx.send(Cmd::Logout);
        }
        if toggle_settings {
            self.show_settings = !self.show_settings;
        }
        if save_settings {
            let prev_qb = self.cfg.qb_use;
            self.cfg.smb_host = self.smb_host.clone();
            self.cfg.ssh_port = self.ssh_port.clone();
            self.cfg.dest = self.dest.trim().to_string();
            self.cfg.qb_use = self.qb_use;
            self.cfg.qb_url = self.qb_url.trim().trim_end_matches('/').to_string();
            self.cfg.qb_user = self.qb_user.trim().to_string();
            self.cfg.tracker_blacklist = normalize_tracker_blacklist(&self.tracker_blacklist_edit);
            self.tracker_blacklist_edit = self.cfg.tracker_blacklist.clone();
            match &self.tracker_choice {
                TrackerChoice::Tag(tag)
                    if tracker_is_blacklisted(tag, &self.cfg.tracker_blacklist) =>
                {
                    self.tracker_choice = TrackerChoice::All;
                }
                TrackerChoice::Hidden | TrackerChoice::Allowed
                    if self.cfg.tracker_blacklist.is_empty() =>
                {
                    self.tracker_choice = TrackerChoice::All;
                }
                _ => {}
            }
            let qk = self.qb_secret_key();
            if !self.cfg.qb_url.is_empty() && !self.cfg.qb_user.is_empty() {
                if self.qb_pass.is_empty() {
                    secret::delete(&qk);
                } else {
                    secret::save(&qk, &self.qb_pass);
                }
            }
            save_config(&self.cfg);
            self.show_settings = false;
            if prev_qb != self.cfg.qb_use || (!self.cfg.qb_use && self.task_source == TaskSource::QBittorrent) {
                self.task_source = if self.cfg.qb_use {
                    TaskSource::QBittorrent
                } else {
                    TaskSource::DownloadStation
                };
                self.tasks.clear();
                self.selected.clear();
                self.tasks_loaded = false;
            }
            let _ = self.tx.send(Cmd::SetQb(self.qb_creds()));
            let _ = self.tx.send(Cmd::SetSource(self.task_source));
            if self.logged_in {
                let _ = self.tx.send(Cmd::Refresh);
                self.last_refresh = Instant::now();
            }
            self.info(tr!("Beállítások elmentve.", "Settings saved."));
        }
        if toggle_lang {
            self.switch_lang();
        }
        if toggle_theme {
            let d = !self.dark;
            self.set_dark(ctx, d);
        }
        match self.tab {
            Tab::Downloads => self.downloads_ui(ui, p),
            Tab::System => self.system_ui(ui, p),
            Tab::Maintenance => self.maintenance_ui(ui, p),
        }
    }

    fn selection_bar_ui(&mut self, ctx: &egui::Context, p: &Pal) {
        if self.selected.is_empty() {
            return;
        }
        let tasks = self.tasks.clone();
        let selected_tasks: Vec<&Task> = tasks.iter().filter(|t| self.selected.contains(&t.id)).collect();
        if selected_tasks.is_empty() {
            return;
        }
        let count = selected_tasks.len();
        let pause_ids = eligible_ids(&selected_tasks, |t| can_pause(&t.status));
        let resume_ids = eligible_ids(&selected_tasks, |t| can_resume(&t.status) || can_seed(t));
        let ids: Vec<String> = selected_tasks.iter().map(|t| t.id.clone()).collect();
        let file_ids: Vec<String> = selected_tasks
            .iter()
            .filter(|t| task_has_files(t))
            .map(|t| t.id.clone())
            .collect();
        let (mut do_pause, mut do_resume, mut do_delete, mut clear, mut do_edit_dest) =
            (false, false, false, false, false);
        // Align the bar with the centered content/cards (same side margin as the page content)
        egui::TopBottomPanel::bottom("selection_bar")
            .frame(
                Frame::none()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(Margin {
                        left: 0.0,
                        right: 0.0,
                        top: 10.0,
                        bottom: 10.0,
                    }),
            )
            .show(ctx, |ui| {
                let side = ((ui.available_width() - 960.0) / 2.0).max(20.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(side);
                    flat_label(
                        ui,
                        &trf!("{} kijelölve", "{} selected", count),
                        bold(13.0),
                        p.fg,
                    );
                    if button(ui, p, tr!("Szüneteltetés", "Pause"), Variant::Outline, !pause_ids.is_empty(), false)
                        .on_hover_text(tr!("A kijelölt, szüneteltethető feladatok szüneteltetése", "Pause the selected pausable tasks"))
                        .clicked()
                    {
                        do_pause = true;
                    }
                    if button(ui, p, tr!("Folytatás / feltöltés", "Resume / seed"), Variant::Outline, !resume_ids.is_empty(), false)
                        .on_hover_text(tr!("A kijelölt szüneteltetett feladatok folytatása, illetve a kész torrentek feltöltése (seedelése); a nem alkalmas feladatok kimaradnak", "Resume the selected paused tasks, or start seeding finished torrents; ineligible tasks are skipped"))
                        .clicked()
                    {
                        do_resume = true;
                    }
                    let dest_label = if self.task_source == TaskSource::QBittorrent {
                        tr!("Áthelyezés…", "Move…")
                    } else {
                        tr!("Célmappa…", "Destination…")
                    };
                    if button(ui, p, dest_label, Variant::Outline, true, false)
                        .on_hover_text(tr!(
                            "A kijelölt feladatok célmappájának módosítása / áthelyezése",
                            "Change the destination folder / move the selected tasks"
                        ))
                        .clicked()
                    {
                        do_edit_dest = true;
                    }
                    if button(ui, p, tr!("Törlés", "Delete"), Variant::Destructive, true, false)
                        .on_hover_text(tr!("A kijelölt feladatok törlése (fájlokkal vagy anélkül)", "Delete the selected tasks (with or without files)"))
                        .clicked()
                    {
                        do_delete = true;
                    }
                    if button(ui, p, tr!("Kijelölés törlése", "Clear selection"), Variant::Ghost, true, false).clicked() {
                        clear = true;
                    }
                });
            });
        if do_pause && !pause_ids.is_empty() {
            let _ = self.tx.send(Cmd::Pause(pause_ids));
        }
        if do_resume && !resume_ids.is_empty() {
            let _ = self.tx.send(Cmd::Resume(resume_ids));
        }
        if do_delete && !ids.is_empty() {
            self.confirm_delete = Some(DeleteReq {
                title: trf!("{} kijelölt feladat", "{} selected tasks", ids.len()),
                ids: ids.clone(),
                file_ids,
                files: false,
            });
        }
        if do_edit_dest && !ids.is_empty() {
            let same = selected_tasks.iter().all(|t| t.dest == selected_tasks[0].dest);
            let value = if same { selected_tasks[0].dest.clone() } else { String::new() };
            let title = if ids.len() > 1 {
                trf!("{} kijelölt feladat", "{} selected tasks", ids.len())
            } else {
                selected_tasks[0].title.clone()
            };
            self.edit_dest = Some(EditDestReq { ids, title, value });
        }
        if clear {
            self.selected.clear();
        }
    }

    fn downloads_ui(&mut self, ui: &mut Ui, p: &Pal) {
        if self.qb_use {
            ui.horizontal(|ui| {
                flat_label(
                    ui,
                    tr!("Letöltéskezelő:", "Download client:"),
                    FontId::new(13.0, FontFamily::Proportional),
                    p.muted_fg,
                );
                for (src, label) in [
                    (TaskSource::DownloadStation, "Download Station"),
                    (TaskSource::QBittorrent, "qBittorrent"),
                ] {
                    let v = if self.task_source == src { Variant::Primary } else { Variant::Ghost };
                    if button(ui, p, label, v, true, false).clicked() && self.task_source != src {
                        self.task_source = src;
                        self.tasks.clear();
                        self.selected.clear();
                        self.tracker_choice = TrackerChoice::All;
                        self.ratio_over_one = false;
                        self.auto_seed_attempted.clear();
                        self.expanded.clear();
                        self.exp_tasks.clear();
                        self.tasks_loaded = false;
                        let _ = self.tx.send(Cmd::SetSource(src));
                        let _ = self.tx.send(Cmd::Refresh);
                        self.last_refresh = Instant::now();
                    }
                }
            });
            ui.add_space(8.0);
        }
        // New download
        let mut add_links = false;
        let mut upload_torrents = false;
        let mut pick_torrents = false;
        let mut browse_dest = false;
        let mut save_dest = false;
        let has_torrents = !self.torrents.is_empty();
        let up_label = if has_torrents {
            trf!("Torrentek hozzáadása ({})", "Add torrents ({})", self.torrents.len())
        } else {
            tr!("Torrentek hozzáadása", "Add torrents").to_string()
        };
        card(ui, p, 16.0, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(RichText::new(tr!("Új letöltés", "New download")).font(bold(15.0)).color(p.fg));
            if self.task_source == TaskSource::QBittorrent {
                ui.label(muted(
                    p,
                    tr!(
                        "Linkek/magnetek vagy torrent fájlok hozzáadása a qBittorrenthez.",
                        "Add links/magnets or torrent files to qBittorrent."
                    ),
                ));
            } else {
                ui.label(muted(
                    p,
                    tr!(
                        "Linkek/magnetek vagy torrent fájlok hozzáadása a Download Station-höz.",
                        "Add links/magnets or torrent files to Download Station."
                    ),
                ));
            }
            ui.add_space(2.0);
            ui.columns(2, |cols| {
                // Left column: links and magnets
                cols[0].spacing_mut().item_spacing.y = 6.0;
                cols[0].label(RichText::new(tr!("Link / magnet", "Link / magnet")).font(bold(13.0)).color(p.fg));
                let left_frame_h = Frame::none()
                    .fill(p.faint)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .rounding(Rounding::same(6.0))
                    .inner_margin(Margin::same(10.0))
                    .show(&mut cols[0], |ui| {
                        ui.set_min_width(ui.available_width());
                        let links_resp = ui.add(
                            TextEdit::multiline(&mut self.links)
                                .desired_rows(4)
                                .desired_width(f32::INFINITY)
                                .hint_text(tr!("https://…  vagy  magnet:?xt=…", "https://…  or  magnet:?xt=…"))
                                .margin(vec2(10.0, 8.0)),
                        );
                        if links_resp.has_focus()
                            && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter))
                            && !self.links.trim().is_empty()
                        {
                            add_links = true;
                        }
                        ui.add_space(4.0);
                        let has_links = !self.links.trim().is_empty();
                        if button(ui, p, tr!("Linkek hozzáadása", "Add links"), Variant::Primary, has_links, false)
                            .on_hover_text(tr!(
                                "A megadott linkek/magnetek elküldése a beállított letöltéskezelőnek",
                                "Send the given links/magnets to the selected download client"
                            ))
                            .clicked()
                        {
                            add_links = true;
                        }
                    })
                    .response
                    .rect
                    .height();

                // Right column: torrent files
                cols[1].spacing_mut().item_spacing.y = 6.0;
                cols[1].label(RichText::new(tr!("Torrent fájl", "Torrent file")).font(bold(13.0)).color(p.fg));
                Frame::none()
                    .fill(p.faint)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .rounding(Rounding::same(6.0))
                    .inner_margin(Margin::same(10.0))
                    .show(&mut cols[1], |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            if button(
                                ui,
                                p,
                                tr!("Fájl kiválasztása…", "Choose file…"),
                                Variant::Outline,
                                true,
                                false,
                            )
                            .on_hover_text(tr!(
                                "Egy vagy több helyi .torrent fájl kiválasztása feltöltéshez",
                                "Choose one or more local .torrent files to upload"
                            ))
                            .clicked()
                            {
                                pick_torrents = true;
                            }
                            flat_label(
                                ui,
                                tr!("vagy húzd ide a .torrent fájlt", "or drop a .torrent file here"),
                                FontId::new(13.0, FontFamily::Proportional),
                                p.muted_fg,
                            );
                        });
                        if !self.torrents.is_empty() {
                            ui.add_space(2.0);
                            ui.label(muted(
                                p,
                                trf!("{} fájl kiválasztva", "{} file(s) selected", self.torrents.len()),
                            ));
                            let mut remove_idx: Option<usize> = None;
                            egui::ScrollArea::vertical()
                                .id_source("torrent_list")
                                .max_height(132.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for (i, path) in self.torrents.iter().enumerate() {
                                        let name = path
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("?")
                                            .to_string();
                                        ui.horizontal(|ui| {
                                            let name_w = (ui.available_width() - 30.0).max(60.0);
                                            let g = ellipsized(
                                                ui,
                                                &name,
                                                FontId::new(12.5, FontFamily::Proportional),
                                                p.fg,
                                                name_w,
                                            );
                                            let (r, resp) = ui.allocate_exact_size(vec2(name_w, 24.0), Sense::hover());
                                            ui.painter().galley(
                                                pos2(r.left(), r.center().y - g.size().y / 2.0),
                                                g,
                                                p.fg,
                                            );
                                            let _ = resp.on_hover_text(path.display().to_string());
                                            let (_, br) = ui.allocate_space(vec2(24.0, 24.0));
                                            if icon_button_at(
                                                ui,
                                                p,
                                                br,
                                                ui.id().with(("rm_torrent", i)),
                                                Icon::Trash,
                                                tr!("Eltávolítás", "Remove"),
                                                true,
                                                true,
                                            ) {
                                                remove_idx = Some(i);
                                            }
                                        });
                                    }
                                });
                            if let Some(i) = remove_idx {
                                self.torrents.remove(i);
                            }
                        }
                        ui.add_space(4.0);
                        // Match the left box height so both boxes end on the same line
                        let right_used = ui.min_rect().height();
                        let right_target = (left_frame_h - 20.0).max(right_used);
                        if right_target > right_used {
                            ui.add_space(right_target - right_used - 34.0);
                        }
                        if button(ui, p, &up_label, Variant::Primary, has_torrents, false)
                            .on_hover_text(tr!(
                                "A kiválasztott torrent fájlok hozzáadása a beállított letöltéskezelőhöz",
                                "Add the selected torrent files to the selected download client"
                            ))
                            .clicked()
                        {
                            upload_torrents = true;
                        }
                        let _ = right_target;
                    });
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(tr!("Célmappa (opcionális)", "Destination folder (optional)"))
                    .font(bold(13.0))
                    .color(p.fg),
            );
            ui.horizontal(|ui| {
                let gap = ui.spacing().item_spacing.x;
                let btn_w = 112.0;
                let w = (ui.available_width() - btn_w - gap).max(120.0);
                let dest_resp = ui.add(
                    TextEdit::singleline(&mut self.dest)
                        .hint_text(tr!(
                            "pl. video/filmek – üresen a kliens alapértelmezett mappája",
                            "e.g. video/movies – leave empty for the client's default folder"
                        ))
                        .desired_width(w)
                        .margin(vec2(10.0, 8.0)),
                );
                if dest_resp.lost_focus() {
                    save_dest = true;
                }
                if button(ui, p, tr!("Tallózás…", "Browse…"), Variant::Outline, true, false)
                    .on_hover_text(tr!(
                        "Célmappa grafikus kiválasztása a NAS mappái közül",
                        "Choose the destination folder graphically from the NAS folders"
                    ))
                    .clicked()
                {
                    browse_dest = true;
                }
            });
        });
        if save_dest {
            self.persist_dest();
        }
        if browse_dest {
            let typed = self.dest.clone();
            self.open_folder_picker(&typed, PickerTarget::AddForm);
        }
        if pick_torrents {
            if let Some(paths) = rfd::FileDialog::new()
                .add_filter(tr!("Torrent fájl", "Torrent file"), &["torrent"])
                .pick_files()
            {
                for path in paths {
                    if !self.torrents.contains(&path) {
                        self.torrents.push(path);
                    }
                }
            }
        }
        ui.add_space(8.0);

        // Total transfer speed – separate time series/history per download client
        let (down_key, up_key, client_name) = match self.task_source {
            TaskSource::DownloadStation => ("dl:ds:down", "dl:ds:up", "Download Station"),
            TaskSource::QBittorrent => ("dl:qb:down", "dl:qb:up", "qBittorrent"),
        };
        if self.metrics.get(down_key).map_or(false, |q| q.len() >= 2) {
            ui.horizontal(|ui| {
                flat_label(ui, tr!("Átviteli sebesség", "Transfer speed"), bold(15.0), p.fg);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| range_picker(ui, &mut self.range));
            });
            let ch = Chart::new(
                &trf!("Összes letöltés – {}", "All downloads – {}", client_name),
                vec![
                    cs(tr!("Letöltés", "Download"), down_key, p.ok),
                    cs(tr!("Feltöltés", "Upload"), up_key, pal_color(2)),
                ],
                f_rate,
            )
            .sub(&trf!(
                "A(z) {} összesített átviteli sebessége",
                "Combined transfer speed of {}",
                client_name
            ))
            .height(110.0);
            chart(ui, p, &self.metrics, self.range, &ch);
            ui.add_space(8.0);
        }

        // Task list
        let tasks = self.tasks.clone();
        let q = self.search.trim().to_lowercase();
        let active_filter = self.task_filter;
        let blacklist = self.cfg.tracker_blacklist.clone();
        let mut tracker_tags: Vec<String> = Vec::new();
        for t in &tasks {
            for tag in task_tracker_tags(t) {
                if tracker_is_blacklisted(&tag, &blacklist) {
                    continue;
                }
                if !tracker_tags.contains(&tag) {
                    tracker_tags.push(tag);
                }
            }
        }
        tracker_tags.sort_by_key(|s| s.to_lowercase());
        // Keep a selected tag filter even if this frame has no matching tag (e.g. a
        // transient tracker-list refresh failure); the user can switch back to All.
        let active_tracker_choice = self.tracker_choice.clone();
        let active_ratio_one = self.ratio_over_one;
        let has_bt = tasks.iter().any(|t| t.kind == "bt");
        let mut shown: Vec<Task> = tasks
            .iter()
            .filter(|t| {
                let text_ok = task_matches_search(t, &q);
                let done = task_is_done_status(&t.status);
                let filter_ok = match active_filter {
                    TaskFilter::All => true,
                    TaskFilter::Done => done,
                    TaskFilter::Unfinished => !done,
                };
                text_ok
                    && filter_ok
                    && tracker_choice_matches(t, &active_tracker_choice, &blacklist)
                    && ratio_filter_matches(t, active_ratio_one)
            })
            .cloned()
            .collect();
        sort_tasks(&mut shown, self.task_sort, self.task_sort_desc);
        let any_active = tasks.iter().any(|t| can_pause(&t.status));
        let any_paused = tasks.iter().any(|t| can_resume(&t.status) || can_seed(t));
        let mut pause_all = false;
        let mut resume_all = false;
        let mut refresh = false;
        let mut row_act: Option<(usize, RowAction)> = None;
        let mut file_act: Option<(usize, usize)> = None;
        let mut edit_dest_req: Option<EditDestReq> = None;
        let mut complete_ids: Vec<String> = Vec::new();
        let mut delete_keep_req: Option<DeleteReq> = None;
        let mut toggle_select_all = false;
        let mut select_preset: Option<Vec<String>> = None;
        let mut new_filter: Option<TaskFilter> = None;
        let mut toggle_ratio_one = false;
        let all_selected = !shown.is_empty() && shown.iter().all(|t| self.selected.contains(&t.id));
        let any_finished = shown.iter().any(|t| task_is_done_status(&t.status));
        let any_unfinished = shown.iter().any(|t| !task_is_done_status(&t.status));
        let loaded = self.tasks_loaded;

        card(ui, p, 0.0, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            Frame::none().inner_margin(Margin::symmetric(16.0, 10.0)).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.set_min_height(34.0);
                    flat_label(ui, tr!("Feladatok", "Tasks"), bold(15.0), p.fg);
                    ui.add_space(2.0);
                    ui.add(
                        TextEdit::singleline(&mut self.search)
                            .hint_text(tr!("Keresés a letöltések között…", "Search downloads…"))
                            .desired_width(230.0)
                            .margin(vec2(10.0, 8.0)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if button(ui, p, tr!("Frissítés", "Refresh"), Variant::Ghost, true, false).on_hover_text(tr!("A letöltéslista azonnali frissítése (egyébként aktív ablaknál 3 mp-enként automatikus)", "Refresh the download list now (otherwise automatic every 3 s while the window is active)")).clicked() {
                            refresh = true;
                        }
                        if button(ui, p, tr!("Összes folytatása", "Resume all"), Variant::Ghost, any_paused, false).on_hover_text(tr!("Az összes szüneteltetett letöltés folytatása és a kész torrentek feltöltése (seedelése)", "Resume all paused downloads and start seeding finished torrents")).clicked() {
                            resume_all = true;
                        }
                        if button(ui, p, tr!("Összes szüneteltetése", "Pause all"), Variant::Ghost, any_active, false).on_hover_text(tr!("Az összes aktív letöltés szüneteltetése", "Pause all active downloads")).clicked() {
                            pause_all = true;
                        }
                        let sel_label = if all_selected {
                            tr!("Kijelölés törlése", "Clear selection")
                        } else {
                            tr!("Összes kijelölése", "Select all")
                        };
                        if button(ui, p, sel_label, Variant::Ghost, !shown.is_empty(), false)
                            .on_hover_text(tr!(
                                "Az összes látható letöltés kijelölése vagy a kijelölés törlése",
                                "Select all visible downloads or clear the selection"
                            ))
                            .clicked()
                        {
                            toggle_select_all = true;
                        }
                    });
                });
            });
            let r = ui.available_rect_before_wrap();
            ui.painter()
                .hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0_f32, p.border));
            ui.add_space(1.0);

            if !tasks.is_empty() {
                Frame::none().inner_margin(Margin::symmetric(16.0, 8.0)).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    // Single-line filter row needs ~740 px (plus ~130 px for the
                    // Ratio > 1 toggle and wider tracker dropdown); below that sort
                    // moves to a second row.
                    let need_wide = if has_bt { 870.0 } else { 740.0 };
                    let narrow = ui.available_width() < need_wide;
                    ui.horizontal(|ui| {
                        flat_label(
                            ui,
                            tr!("Mutatás:", "Show:"),
                            FontId::new(13.0, FontFamily::Proportional),
                            p.muted_fg,
                        );
                        for (f, label) in [
                            (TaskFilter::All, tr!("Mind", "All")),
                            (TaskFilter::Done, tr!("Kész", "Done")),
                            (TaskFilter::Unfinished, tr!("Nem kész", "Unfinished")),
                        ] {
                            let v = if self.task_filter == f { Variant::Primary } else { Variant::Ghost };
                            if button(ui, p, label, v, true, false).clicked() {
                                new_filter = Some(f);
                            }
                        }
                        if has_bt {
                            let v = if self.ratio_over_one { Variant::Primary } else { Variant::Ghost };
                            if button(ui, p, tr!("Arány > 1", "Ratio > 1"), v, true, false)
                                .on_hover_text(tr!(
                                    "Csak az 1 feletti arányú (feltöltés/töltés) torrentek mutatása",
                                    "Show only torrents with a ratio above 1"
                                ))
                                .clicked()
                            {
                                toggle_ratio_one = true;
                            }
                        }
                        if !tracker_tags.is_empty()
                            || !blacklist.is_empty()
                            || self.tracker_choice != TrackerChoice::All
                        {
                            let current = self.tracker_choice.clone();
                            let selected_text = match &current {
                                TrackerChoice::All => tr!("Trackerek", "Trackers").to_string(),
                                TrackerChoice::Hidden => {
                                    tr!("Csak rejtett", "Hidden only").to_string()
                                }
                                TrackerChoice::Allowed => {
                                    tr!("Csak engedélyezett", "Allowed only").to_string()
                                }
                                TrackerChoice::Tag(tag) => tag.clone(),
                            };
                            let mut choice = current.clone();
                            ui.scope(|ui| {
                                ui.spacing_mut().interact_size.y = 34.0;
                                ui.spacing_mut().button_padding = vec2(10.0, 8.0);
                                ui.style_mut().text_styles.insert(egui::TextStyle::Button, bold(13.0));
                                let combo = egui::ComboBox::from_id_source("tracker_filter")
                                    .selected_text(selected_text)
                                    .width(180.0)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut choice,
                                            TrackerChoice::All,
                                            tr!("Minden tracker", "All trackers"),
                                        );
                                        if !blacklist.is_empty() {
                                            ui.selectable_value(
                                                &mut choice,
                                                TrackerChoice::Hidden,
                                                tr!("Csak rejtett trackerek", "Hidden trackers only"),
                                            );
                                            ui.selectable_value(
                                                &mut choice,
                                                TrackerChoice::Allowed,
                                                tr!("Csak engedélyezett trackerek", "Allowed trackers only"),
                                            );
                                        }
                                        for tag in &tracker_tags {
                                            ui.selectable_value(
                                                &mut choice,
                                                TrackerChoice::Tag(tag.clone()),
                                                tag,
                                            );
                                        }
                                    });
                                let _ = combo.response.on_hover_text(tr!(
                                    "Csak rejtett: legalább egy rejtett trackerrel rendelkező feladatok. Csak engedélyezett: legalább egy engedélyezett trackerrel rendelkező feladatok (tracker nélküli letöltések nem jelennek meg).",
                                    "Hidden only: tasks with at least one hidden tracker. Allowed only: tasks with at least one enabled tracker (downloads without trackers are not listed)."
                                ));
                            });
                            if choice != current {
                                self.tracker_choice = choice;
                                self.selected.clear();
                            }
                        }
                        if !narrow {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                task_sort_controls(
                                    ui,
                                    p,
                                    &mut self.task_sort,
                                    &mut self.task_sort_desc,
                                );
                            });
                        }
                    });
                    if narrow {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                task_sort_controls(
                                    ui,
                                    p,
                                    &mut self.task_sort,
                                    &mut self.task_sort_desc,
                                );
                            });
                        });
                    }
                });
                let r = ui.available_rect_before_wrap();
                ui.painter()
                    .hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0_f32, p.border));
                ui.add_space(1.0);
            }

            if !tasks.is_empty() {
                let finished_ids: Vec<String> = shown
                    .iter()
                    .filter(|t| task_is_done_status(&t.status))
                    .map(|t| t.id.clone())
                    .collect();
                let unfinished_ids: Vec<String> = shown
                    .iter()
                    .filter(|t| !task_is_done_status(&t.status))
                    .map(|t| t.id.clone())
                    .collect();
                let all_ids: Vec<String> = shown.iter().map(|t| t.id.clone()).collect();
                let finished_active = selection_matches(&self.selected, &finished_ids);
                let unfinished_active = selection_matches(&self.selected, &unfinished_ids);
                let all_active = selection_matches(&self.selected, &all_ids);
                Frame::none().inner_margin(Margin::symmetric(16.0, 8.0)).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        flat_label(
                            ui,
                            tr!("Kijelölés:", "Select:"),
                            FontId::new(13.0, FontFamily::Proportional),
                            p.muted_fg,
                        );
                        // Outline (not Primary) so the active selection preset is visually
                        // distinct from the active status filter above.
                        let preset_variant = |active: bool| if active { Variant::Outline } else { Variant::Ghost };
                        if button(ui, p, tr!("Kész", "Finished"), preset_variant(finished_active), any_finished, false)
                            .on_hover_text(if finished_active {
                                tr!("A kijelölés törlése (kattints újra)", "Clear the selection (click again)")
                            } else {
                                tr!("Az összes látható befejezett letöltés kijelölése", "Select all visible finished downloads")
                            })
                            .clicked()
                        {
                            select_preset = Some(finished_ids.clone());
                        }
                        if button(ui, p, tr!("Nem kész", "Unfinished"), preset_variant(unfinished_active), any_unfinished, false)
                            .on_hover_text(if unfinished_active {
                                tr!("A kijelölés törlése (kattints újra)", "Clear the selection (click again)")
                            } else {
                                tr!("Az összes látható, még nem befejezett letöltés kijelölése", "Select all visible unfinished downloads")
                            })
                            .clicked()
                        {
                            select_preset = Some(unfinished_ids.clone());
                        }
                        if button(ui, p, tr!("Mind", "All"), preset_variant(all_active), !shown.is_empty(), false)
                            .on_hover_text(if all_active {
                                tr!("A kijelölés törlése (kattints újra)", "Clear the selection (click again)")
                            } else {
                                tr!("Az összes látható letöltés kijelölése", "Select all visible downloads")
                            })
                            .clicked()
                        {
                            select_preset = Some(all_ids.clone());
                        }
                    });
                });
                let r = ui.available_rect_before_wrap();
                ui.painter()
                    .hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0_f32, p.border));
                ui.add_space(1.0);
            }

            if shown.is_empty() {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    if !loaded {
                        loading_spinner(ui, 24.0, p.fg);
                        ui.label(muted(p, tr!("Letöltések betöltése…", "Loading downloads…")));
                    } else if tasks.is_empty() {
                        ui.label(RichText::new(tr!("Még nincs letöltés", "No downloads yet")).font(bold(14.0)).color(p.fg));
                        ui.label(muted(p, tr!("Adj hozzá egy linket vagy magnetet fent, és itt fog megjelenni.", "Add a link or magnet above and it will show up here.")));
                    } else if q.is_empty() {
                        ui.label(RichText::new(tr!("Nincs találat", "No results")).font(bold(14.0)).color(p.fg));
                        ui.label(muted(p, tr!("A kiválasztott szűrőnek egyetlen letöltés sem felel meg.", "No download matches the selected filter.")));
                    } else {
                        ui.label(RichText::new(tr!("Nincs találat", "No results")).font(bold(14.0)).color(p.fg));
                        ui.label(muted(p, tr!("Egy letöltés neve, célmappája vagy trackere sem tartalmazza a keresett szöveget.", "No download name, destination or tracker contains the search text.")));
                    }
                });
                ui.add_space(28.0);
            } else {
                let n = shown.len();
                for (i, t) in shown.iter().enumerate() {
                    let open = self.exp_tasks.contains(&t.id);
                    let selected = self.selected.contains(&t.id);
                    if let Some(a) = task_row(ui, p, t, i + 1 == n && !open, open, selected) {
                        row_act = Some((i, a));
                    }
                    if open {
                        Frame::none().fill(p.faint).inner_margin(Margin::symmetric(28.0, 18.0)).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            if let Some(fi) = task_detail(ui, p, t) {
                                file_act = Some((i, fi));
                            }
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                let dest_label = if self.task_source == TaskSource::QBittorrent {
                                    tr!("Áthelyezés…", "Move…")
                                } else {
                                    tr!("Célmappa módosítása…", "Change destination…")
                                };
                                if button(ui, p, dest_label, Variant::Outline, true, false)
                                    .on_hover_text(tr!(
                                        "A feladat célmappájának átírása / áthelyezése (pl. ha áthelyezted a fájlokat)",
                                        "Change the task's destination folder / move it (e.g. if you moved the files)"
                                    ))
                                    .clicked()
                                {
                                    edit_dest_req = Some(EditDestReq {
                                        ids: vec![t.id.clone()],
                                        title: t.title.clone(),
                                        value: t.dest.clone(),
                                    });
                                }
                                if t.status == "error" && self.task_source == TaskSource::DownloadStation {
                                        if button(ui, p, tr!("Befejezettnek jelölése", "Mark as finished"), Variant::Outline, true, false)
                                            .on_hover_text(tr!(
                                                "A hibás feladat lezárása anélkül, hogy az eredeti fájlneveket vissza kellene állítani",
                                                "Close the errored task without restoring the original file names"
                                            ))
                                            .clicked()
                                        {
                                            complete_ids.push(t.id.clone());
                                        }
                                        if button(ui, p, tr!("Törlés (fájlok megtartása)", "Delete (keep files)"), Variant::Outline, true, false)
                                            .on_hover_text(tr!(
                                                "A feladat eltávolítása a Download Stationből, a fájlok a NAS-on maradnak",
                                                "Remove the task from Download Station; the files stay on the NAS"
                                            ))
                                            .clicked()
                                        {
                                            delete_keep_req = Some(DeleteReq {
                                                ids: vec![t.id.clone()],
                                                title: t.title.clone(),
                                                file_ids: Vec::new(),
                                                files: false,
                                            });
                                        }
                                    }
                            });
                            if t.status != "finished" {
                                ui.add_space(10.0);
                                let ch = Chart::new(
                                    tr!("Sebesség", "Speed"),
                                    vec![
                                        cs(tr!("Letöltés", "Download"), task_series_key(self.task_source, &t.id, "down"), p.ok),
                                        cs(tr!("Feltöltés", "Upload"), task_series_key(self.task_source, &t.id, "up"), pal_color(2)),
                                    ],
                                    f_rate,
                                )
                                .bare()
                                .height(90.0);
                                chart(ui, p, &self.metrics, self.range, &ch);
                            }
                        });
                        if i + 1 != n {
                            let r = ui.available_rect_before_wrap();
                            ui.painter().hline(r.x_range(), r.top() - 0.5, Stroke::new(1.0_f32, p.border));
                        }
                    }
                }
            }
        });

        // Executing actions
        if add_links {
            let uris: Vec<String> = self
                .links
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if !uris.is_empty() {
                self.persist_dest();
                let _ = self.tx.send(Cmd::Add { uris, files: Vec::new(), dest: self.dest.clone() });
                self.links.clear();
            }
        }
        if upload_torrents {
            let files = std::mem::take(&mut self.torrents);
            if !files.is_empty() {
                self.persist_dest();
                let _ = self.tx.send(Cmd::Add { uris: Vec::new(), files, dest: self.dest.clone() });
            }
        }
        if refresh {
            let _ = self.tx.send(Cmd::Refresh);
            self.last_refresh = Instant::now();
        }
        if pause_all {
            let ids: Vec<String> = tasks.iter().filter(|t| can_pause(&t.status)).map(|t| t.id.clone()).collect();
            let _ = self.tx.send(Cmd::Pause(ids));
        }
        if resume_all {
            let refs: Vec<&Task> = tasks.iter().collect();
            let ids = eligible_ids(&refs, |t| can_resume(&t.status) || can_seed(t));
            if !ids.is_empty() {
                let _ = self.tx.send(Cmd::Resume(ids));
            }
        }
        if let Some(ids) = select_preset {
            toggle_selection_preset(&mut self.selected, &ids);
        }
        if let Some(f) = new_filter {
            if self.task_filter != f {
                self.task_filter = f;
                self.selected.clear();
            }
        }
        if toggle_ratio_one {
            self.ratio_over_one = !self.ratio_over_one;
            self.selected.clear();
        }
        if toggle_select_all {
            if all_selected {
                self.selected.clear();
            } else {
                for t in &shown {
                    self.selected.insert(t.id.clone());
                }
            }
        }
        if let Some((i, a)) = row_act {
            let t = &shown[i];
            match a {
                RowAction::Pause => {
                    let _ = self.tx.send(Cmd::Pause(vec![t.id.clone()]));
                }
                RowAction::Resume => {
                    if can_seed(t) {
                        self.info(tr!("Seedelés indítása…", "Starting seeding…"));
                    }
                    let _ = self.tx.send(Cmd::Resume(vec![t.id.clone()]));
                }
                RowAction::Delete => {
                    self.confirm_delete = Some(DeleteReq {
                        ids: vec![t.id.clone()],
                        file_ids: if task_has_files(t) { vec![t.id.clone()] } else { Vec::new() },
                        title: t.title.clone(),
                        files: false,
                    });
                }
                RowAction::Select => {
                    if !self.selected.remove(&t.id) {
                        self.selected.insert(t.id.clone());
                    }
                }
                RowAction::Toggle => {
                    if !self.exp_tasks.remove(&t.id) {
                        self.exp_tasks.insert(t.id.clone());
                    }
                }
                RowAction::Folder => match open_folder(&self.smb_host, &host_of(&self.base_url()), &t.dest, &t.title) {
                    Ok(path) => self.info(trf!("Mappa megnyitva: {}", "Folder opened: {}", path)),
                    Err(e) => self.error(e),
                },
            }
        }
        if let Some((ti, fi)) = file_act {
            let t = &shown[ti];
            match open_task_file(&self.smb_host, &host_of(&self.base_url()), t, fi) {
                Ok(path) => self.info(trf!("Megnyitva: {}", "Opened: {}", path)),
                Err(e) => self.error(e),
            }
        }
        if let Some(req) = edit_dest_req {
            self.edit_dest = Some(req);
        }
        if !complete_ids.is_empty() {
            let _ = self.tx.send(Cmd::Complete(complete_ids));
        }
        if let Some(req) = delete_keep_req {
            self.confirm_delete = Some(req);
        }
    }

    fn ssh_job(&self, command: String, sudo: bool, quiet: bool) -> SshJob {
        SshJob {
            host: host_of(&self.base_url()),
            port: self.ssh_port.trim().parse::<u16>().unwrap_or(22),
            user: self.user.trim().to_string(),
            pass: self.pass.clone(),
            fp: self.cfg.ssh_fp.clone(),
            command,
            sudo,
            quiet,
            stdin_data: None,
        }
    }

    fn start_ssh(&mut self, command: &str, sudo: bool) {
        if self.ssh_running {
            return;
        }
        let kind = match command {
            CMD_DSM_CHECK => SshKind::DsmCheck,
            CMD_DSM_DOWNLOAD => SshKind::DsmDownload,
            CMD_DSM_START => SshKind::DsmStart,
            CMD_PKG_UPGRADE => SshKind::PkgUpgrade,
            _ => SshKind::Custom,
        };
        self.start_ssh_as(kind, command, sudo);
    }

    fn start_ssh_as(&mut self, kind: SshKind, command: &str, sudo: bool) {
        if self.ssh_running {
            return;
        }
        self.ssh_kind = kind;
        self.ssh_run_out.clear();
        self.ssh_summary = None;
        self.ssh_running = true;
        self.ssh_log.push_str(&format!("\n$ {}{}\n", if sudo { "sudo " } else { "" }, command));
        let job = self.ssh_job(command.to_string(), sudo, false);
        let _ = self.tx.send(Cmd::Ssh(job));
    }

    fn start_ssh_install(&mut self, command: &str, script: &str) {
        if self.ssh_running {
            return;
        }
        self.ssh_kind = SshKind::Custom;
        self.ssh_run_out.clear();
        self.ssh_summary = None;
        self.ssh_running = true;
        self.ssh_log.push_str(&format!("\n$ sudo {}\n", command));
        let mut job = self.ssh_job(command.to_string(), true, false);
        job.stdin_data = Some(script.to_string());
        let _ = self.tx.send(Cmd::Ssh(job));
    }

    fn start_probe(&mut self, docker: bool, smart: bool) {
        self.probe_running = true;
        self.probe_tried = true;
        self.probe_last = Instant::now();
        let job = self.ssh_job(format!("sh -c '{}'", probe_script(docker, smart)), true, true);
        let _ = self.tx.send(Cmd::Ssh(job));
    }

    fn system_ui(&mut self, ui: &mut Ui, p: &Pal) {
        let Some(s) = self.sys.clone() else {
            card(ui, p, 20.0, |ui| {
                ui.label(muted(p, tr!("Adatok betöltése…", "Loading data…")));
            });
            return;
        };
        let dash = |t: &str| if t.is_empty() { "–".to_string() } else { t.to_string() };
        card(ui, p, 16.0, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(RichText::new(tr!("NAS állapota", "NAS status")).font(bold(15.0)).color(p.fg));
            ui.columns(4, |c| {
                stat(&mut c[0], p, tr!("Modell", "Model"), &dash(&s.model));
                stat(&mut c[1], p, tr!("DSM verzió", "DSM version"), &dash(&s.firmware));
                stat(&mut c[2], p, tr!("Üzemidő", "Uptime"), &dash(&s.uptime));
                let temp = s.temp.map(|t| format!("{} °C", t)).unwrap_or_else(|| "–".into());
                stat(&mut c[3], p, tr!("Hőmérséklet", "Temperature"), &temp);
            });
            if let Some(cpu) = s.cpu {
                meter(ui, p, tr!("Processzor", "Processor"), cpu / 100.0, &format!("{:.0}%", cpu));
            }
            if let Some(m) = s.mem {
                let total = s.ram_mb.map(|mb| format!(" · {}", fmt_bytes(mb * 1024 * 1024))).unwrap_or_default();
                meter(ui, p, tr!("Memória", "Memory"), m / 100.0, &format!("{:.0}%{}", m, total));
            }
            if let Some(sw) = s.swap {
                meter(ui, p, "Swap", sw / 100.0, &format!("{:.0}%", sw));
            }
            if s.rx > 0 || s.tx > 0 || s.cpu.is_some() {
                let mut line = trf!("Hálózat: ↓ {}/s   ↑ {}/s", "Network: ↓ {}/s   ↑ {}/s", fmt_bytes(s.rx), fmt_bytes(s.tx));
                if let (Some(r), Some(w)) = (s.disk_r, s.disk_w) {
                    line += &trf!("   ·   Lemez: olvasás {}/s   írás {}/s", "   ·   Disk: read {}/s   write {}/s", fmt_bytes(r), fmt_bytes(w));
                }
                if let Some((a, b, c)) = s.load {
                    line += &trf!("   ·   Terhelés: {:.2} / {:.2} / {:.2}", "   ·   Load: {:.2} / {:.2} / {:.2}", a, b, c);
                }
                ui.label(muted(p, line));
            }
        });

        // ── History: a chart for every metric
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Előzmények", "History")).font(bold(15.0)).color(p.fg));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| range_picker(ui, &mut self.range));
        });
        {
            let (blue, purple, amber, orange, teal) = (pal_color(0), pal_color(3), pal_color(2), pal_color(8), pal_color(9));
            let mut temp_series = vec![cs(tr!("Rendszer", "System"), "temp", pal_color(4))];
            for (i, d) in s.disks.iter().enumerate() {
                temp_series.push(cs(&d.name, format!("dt:{}", d.name), pal_color(i)));
            }
            let vol_series: Vec<ChartSeries> = s
                .volumes
                .iter()
                .enumerate()
                .map(|(i, v)| cs(&v.name, format!("vol:{}", v.name), pal_color(i)))
                .collect();
            let charts = vec![
                Chart::new(tr!("Processzor", "Processor"), vec![cs(tr!("Processzor", "Processor"), "cpu", blue)], f_pct).max(100.0).sub(tr!("A NAS teljes CPU-használata", "Total CPU usage of the NAS")),
                Chart::new(tr!("Memória", "Memory"), vec![cs(tr!("Memória", "Memory"), "mem", purple), cs("Swap", "swap", amber)], f_pct)
                    .max(100.0)
                    .sub(tr!("Valós memóriahasználat és swap", "Real memory usage and swap")),
                Chart::new(tr!("Hálózat", "Network"), vec![cs(tr!("Letöltés", "Download"), "rx", p.ok), cs(tr!("Feltöltés", "Upload"), "tx", amber)], f_rate).sub(tr!("A NAS forgalma", "NAS traffic")),
                Chart::new(tr!("Lemez I/O", "Disk I/O"), vec![cs(tr!("Olvasás", "Read"), "dio:r", blue), cs(tr!("Írás", "Write"), "dio:w", orange)], f_rate).sub(tr!("Az összes lemez átviteli sebessége", "Transfer rate of all disks")),
                Chart::new(tr!("Lemez kihasználtság", "Disk utilization"), vec![cs(tr!("Kihasználtság", "Utilization"), "dio:util", teal)], f_pct).max(100.0),
                Chart::new(
                    tr!("Terhelés (load average)", "Load (load average)"),
                    vec![cs(tr!("1 perc", "1 min"), "load:1", blue), cs(tr!("5 perc", "5 min"), "load:5", purple), cs(tr!("15 perc", "15 min"), "load:15", amber)],
                    f_load,
                ),
                Chart::new(tr!("Hőmérséklet", "Temperature"), temp_series, f_temp).sub(tr!("Rendszer és lemezek", "System and disks")),
                Chart::new(tr!("Kötethasználat", "Volume usage"), vol_series, f_pct).max(100.0).sub(tr!("Foglalt hely a köteteken", "Used space on volumes")),
            ];
            chart_grid(ui, p, &self.metrics, self.range, "sys", charts);
        }

        if !s.volumes.is_empty() || !s.disks.is_empty() {
            ui.add_space(8.0);
            card(ui, p, 16.0, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                ui.label(RichText::new(tr!("Tárhely és lemezek", "Storage and disks")).font(bold(15.0)).color(p.fg));
                for v in &s.volumes {
                    let frac = if v.total > 0 { v.used as f32 / v.total as f32 } else { 0.0 };
                    meter(
                        ui,
                        p,
                        &v.name,
                        frac,
                        &format!("{} / {} · {}", fmt_bytes(v.used), fmt_bytes(v.total), v.status),
                    );
                }
                for d in &s.disks {
                    let temp = d.temp.map(|t| format!("{} °C", t)).unwrap_or_else(|| "–".into());
                    ui.label(muted(p, format!("{}  {}  ·  {}  ·  {}", d.name, d.model, temp, d.status)));
                }
            });
        }
        ui.add_space(8.0);
        self.probe_ui(ui, p);
        if !s.warnings.is_empty() {
            ui.add_space(8.0);
            card(ui, p, 16.0, |ui| {
                for w in &s.warnings {
                    ui.label(RichText::new(w).size(13.0).color(p.destructive));
                }
            });
        }
    }

    fn probe_ui(&mut self, ui: &mut Ui, p: &Pal) {
        let probe = self.probe.clone();
        let err = self.probe_err.clone();
        let running = self.probe_running;
        let busy = self.ssh_running;
        let op_running = busy && self.ssh_kind == SshKind::Container;
        let mut reload = false;
        let mut act: Option<(ContOp, String)> = None;

        // ── Header: status, refresh, Auto
        card(ui, p, 16.0, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(tr!("Konténerek és S.M.A.R.T.", "Containers and S.M.A.R.T.")).font(bold(15.0)).color(p.fg));
                    let sub = if running {
                        tr!("Lekérdezés SSH-n keresztül…", "Querying over SSH…").to_string()
                    } else if self.probe_at.is_empty() {
                        tr!("SSH-n keresztül (Docker és smartctl)", "Over SSH (Docker and smartctl)").to_string()
                    } else {
                        trf!("Utoljára frissítve: {}", "Last updated: {}", self.probe_at)
                    };
                    ui.label(muted(p, sub));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button(ui, p, tr!("Frissítés", "Refresh"), Variant::Outline, !running, false)
                        .on_hover_text(tr!("Konténerek és lemezek (S.M.A.R.T.) lekérdezése a NAS-ról SSH-n keresztül", "Query containers and disks (S.M.A.R.T.) from the NAS over SSH"))
                        .clicked()
                    {
                        reload = true;
                    }
                    ui.checkbox(&mut self.probe_auto, RichText::new(tr!("Auto (15 mp)", "Auto (15 s)")).size(13.0))
                        .on_hover_text(tr!("A konténerek adatait 15 másodpercenként újra lekérdezi (a grafikonokhoz). Minden lekérdezés egy SSH-belépés a NAS naplójában. A lemezeket (S.M.A.R.T.) nem ébreszti fel, azok csak a kézi frissítéskor frissülnek.", "Re-queries container data every 15 seconds (for the charts). Each query is one SSH login in the NAS log. Disks (S.M.A.R.T.) are not woken up; they only refresh on manual refresh."));
                });
            });
            if let Some(e) = &err {
                ui.label(RichText::new(e).size(13.0).color(p.destructive));
            }
            if let Some(pr) = &probe {
                for n in &pr.notes {
                    ui.label(RichText::new(n).size(13.0).color(p.destructive));
                }
            }
            if op_running {
                ui.horizontal(|ui| {
                    loading_spinner(ui, 16.0, p.fg);
                    ui.label(muted(p, trf!("Fut: {}… (a kimenet a Karbantartás fülön is látszik)", "Running: {}… (the output is also visible on the Maintenance tab)", self.cont_label)));
                });
            }
            if let Some(sm) = &self.cont_summary {
                summary_box(ui, p, sm);
            }
            if probe.is_none() && running {
                loading_spinner(ui, 20.0, p.fg);
            }
        });

        let Some(pr) = &probe else {
            if reload && !self.probe_running {
                self.start_probe(true, true);
            }
            return;
        };

        // ── Docker summary charts
        let live: Vec<&ContainerInfo> = pr.containers.iter().filter(|c| c.running).collect();
        if !live.is_empty() {
            ui.add_space(8.0);
            let per = |what: &str| -> Vec<ChartSeries> {
                live.iter().map(|c| cs(&c.name, ck(&c.name, what), name_color(&c.name))).collect()
            };
            let (blue, orange) = (pal_color(0), pal_color(8));
            let charts = vec![
                Chart::new("Docker – CPU", per("cpu"), f_pct_auto).stacked().sub(tr!("Konténerenként, halmozva", "Per container, stacked")),
                Chart::new(tr!("Docker – memória", "Docker – memory"), per("mem"), f_bytes).stacked().sub(tr!("Konténerenként, halmozva", "Per container, stacked")),
                Chart::new(tr!("Docker – hálózat", "Docker – network"), vec![cs(tr!("Letöltés", "Download"), "docker:rx", p.ok), cs(tr!("Feltöltés", "Upload"), "docker:tx", pal_color(2))], f_rate)
                    .sub(tr!("Az összes konténer forgalma", "Traffic of all containers")),
                Chart::new(tr!("Docker – lemez I/O", "Docker – disk I/O"), vec![cs(tr!("Olvasás", "Read"), "docker:br", blue), cs(tr!("Írás", "Write"), "docker:bw", orange)], f_rate)
                    .sub(tr!("Az összes konténer blokk I/O-ja", "Block I/O of all containers")),
            ];
            chart_grid(ui, p, &self.metrics, self.range, "docker", charts);
        }

        // ── Containers: rows with buttons, details and charts when expanded
        if !pr.containers.is_empty() {
            ui.add_space(8.0);
            card(ui, p, 0.0, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                Frame::none().inner_margin(Margin::symmetric(16.0, 12.0)).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(trf!("Konténerek ({})", "Containers ({})", pr.containers.len())).font(bold(15.0)).color(p.fg));
                        ui.label(muted(p, tr!("Kattints egy sorra a részletekért és grafikonokért.", "Click a row for details and charts.")));
                    });
                });
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0_f32, p.border));
                ui.add_space(1.0);
                for c in &pr.containers {
                    let open = self.expanded.contains(&c.name);
                    match container_row(ui, p, c, open, busy) {
                        Some(ContAct::Toggle) => {
                            if open {
                                self.expanded.remove(&c.name);
                            } else {
                                self.expanded.insert(c.name.clone());
                            }
                        }
                        Some(ContAct::Op(op)) => act = Some((op, c.name.clone())),
                        None => {}
                    }
                    if open {
                        container_detail(ui, p, &self.metrics, self.range, c);
                    }
                }
            });
        }

        // ── S.M.A.R.T.
        if !pr.smart.is_empty() {
            ui.add_space(8.0);
            card(ui, p, 16.0, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                let head = |ui: &mut Ui, t: &str| {
                    ui.label(RichText::new(t).font(bold(12.5)).color(p.muted_fg));
                };
                ui.label(RichText::new("S.M.A.R.T.").font(bold(15.0)).color(p.fg));
                egui::ScrollArea::horizontal().id_source("smart_scroll").show(ui, |ui| {
                    egui::Grid::new("smart_grid").num_columns(8).spacing([22.0, 8.0]).striped(true).show(ui, |ui| {
                        for h in [tr!("Eszköz", "Device"), tr!("Modell", "Model"), tr!("Kapacitás", "Capacity"), tr!("Állapot", "Status"), tr!("Típus", "Type"), tr!("Üzemidő", "Uptime"), tr!("Ciklusok", "Cycles"), tr!("Hőmérséklet", "Temperature")] {
                            head(ui, h);
                        }
                        ui.end_row();
                        for d in &pr.smart {
                            ui.label(RichText::new(&d.dev).font(bold(13.0)).color(p.fg));
                            ui.label(RichText::new(&d.model).size(13.0).color(p.fg));
                            ui.label(RichText::new(&d.capacity).size(13.0).color(p.fg));
                            let good = matches!(d.health.to_uppercase().as_str(), "PASSED" | "OK");
                            let hc = if d.health.is_empty() { p.muted_fg } else if good { p.ok } else { p.destructive };
                            ui.label(RichText::new(if d.health.is_empty() { "–" } else { &d.health }).font(bold(12.5)).color(hc));
                            ui.label(RichText::new(&d.kind).size(12.5).color(p.muted_fg));
                            let po = d
                                .power_on
                                .map(|h| trf!("{} óra ({} nap)", "{} h ({} days)", h, h / 24))
                                .unwrap_or_else(|| "–".into());
                            ui.label(RichText::new(po).size(13.0).color(p.fg));
                            ui.label(RichText::new(d.cycles.map(|c| c.to_string()).unwrap_or_else(|| "–".into())).size(13.0).color(p.fg));
                            ui.label(RichText::new(d.temp.map(|t| format!("{} °C", t)).unwrap_or_else(|| "–".into())).size(13.0).color(p.fg));
                            ui.end_row();
                        }
                    });
                });
            });
        }

        if reload && !self.probe_running {
            self.start_probe(true, true);
        }
        if let Some((op, name)) = act {
            if op == ContOp::Start {
                self.run_container_op(op, &name);
            } else {
                self.confirm_cont = Some((op, name));
            }
        }
    }

    fn maintenance_ui(&mut self, ui: &mut Ui, p: &Pal) {
        let mut run: Option<(String, bool)> = None;
        let mut ask_upgrade = false;
        let mut install_jellyfin = false;
        let mut run_jellyfin = false;
        let busy = self.ssh_running;
        card(ui, p, 16.0, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(tr!("Jellyfin metaadatok", "Jellyfin metadata")).font(bold(15.0)).color(p.fg));
            ui.label(muted(
                p,
                tr!(
                    "A SynoDash-be épített fix_series_metadata.py script telepíthető a NAS-ra és innen futtatható (SSH + sudo, DSM fiókkal). A megadott mappában legyenek a FILMEK és SOROZATOK könyvtárak.",
                    "The fix_series_metadata.py script bundled with SynoDash can be installed to the NAS and run from here (SSH + sudo with your DSM account). The given folder must contain the FILMEK and SOROZATOK folders."
                ),
            ));
            ui.add_space(4.0);
            field(
                ui,
                p,
                tr!("Jellyfin könyvtár a NAS-on", "Jellyfin folder on the NAS"),
                &mut self.jellyfin_dir,
                "/volume1/video/jellyfin",
                false,
            );
            ui.add_space(6.0);
            field(
                ui,
                p,
                tr!("Jellyfin config útvonal (opcionális)", "Jellyfin config path (optional)"),
                &mut self.jellyfin_config,
                "/root/.config/jellyfin_metadata.json",
                false,
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if button(ui, p, tr!("Script telepítése a NAS-ra", "Install script to NAS"), Variant::Outline, !busy, false)
                    .on_hover_text(tr!(
                        "A beépített fix_series_metadata.py felmásolása a megadott Jellyfin könyvtárba (a meglévő változat mentése .bak_pre_install néven)",
                        "Copy the bundled fix_series_metadata.py into the given Jellyfin folder (existing version saved as .bak_pre_install)"
                    ))
                    .clicked()
                {
                    install_jellyfin = true;
                }
                if button(ui, p, tr!("Jellyfin frissítés futtatása", "Run Jellyfin update"), Variant::Primary, !busy, false)
                    .on_hover_text(tr!(
                        "A telepített script futtatása: --apply --nfo --images --only-new (majd Jellyfin Library/Refresh)",
                        "Run the installed script: --apply --nfo --images --only-new (then Jellyfin Library/Refresh)"
                    ))
                    .clicked()
                {
                    run_jellyfin = true;
                }
            });
        });
        ui.add_space(8.0);
        card(ui, p, 16.0, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(tr!("Frissítés SSH-n keresztül", "Update over SSH")).font(bold(15.0)).color(p.fg));
            ui.label(muted(
                p,
                tr!("A DSM-bejelentkezés adataival csatlakozik. A DSM-ben be kell kapcsolni az SSH-t (Vezérlőpult → Terminál és SNMP), és a fióknak adminisztrátornak kell lennie.", "It connects with your DSM sign-in credentials. SSH must be enabled in DSM (Control Panel → Terminal & SNMP) and the account must be an administrator."),
            ));
            ui.horizontal_wrapped(|ui| {
                if button(ui, p, tr!("DSM-frissítés keresése", "Check for DSM update"), Variant::Outline, !busy, false).on_hover_text(tr!("Megnézi, van-e újabb DSM-verzió (synoupgrade --check). Nem telepít semmit.", "Checks whether a newer DSM version is available (synoupgrade --check). Installs nothing.")).clicked() {
                    run = Some((CMD_DSM_CHECK.into(), true));
                }
                if button(ui, p, tr!("DSM-frissítés letöltése", "Download DSM update"), Variant::Outline, !busy, false).on_hover_text(tr!("Letölti a legújabb DSM-frissítést a NAS-ra, de még nem telepíti (synoupgrade --download).", "Downloads the latest DSM update to the NAS without installing it (synoupgrade --download).")).clicked() {
                    run = Some((CMD_DSM_DOWNLOAD.into(), true));
                }
                if button(ui, p, tr!("Csomagok frissítése", "Update packages"), Variant::Outline, !busy, false).on_hover_text(tr!("Frissíti az összes telepített csomagot (synopkg upgradeall). Egyes csomagok rövid időre újraindulhatnak.", "Updates all installed packages (synopkg upgradeall). Some packages may restart briefly.")).clicked() {
                    run = Some((CMD_PKG_UPGRADE.into(), true));
                }
                if button(ui, p, tr!("DSM telepítése…", "Install DSM…"), Variant::Destructive, !busy, false).on_hover_text(tr!("A letöltött DSM-frissítést telepíti (synoupgrade --start). A NAS újraindulhat, a letöltések megszakadnak.", "Installs the downloaded DSM update (synoupgrade --start). The NAS may restart and downloads will be interrupted.")).clicked() {
                    ask_upgrade = true;
                }
            });
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::singleline(&mut self.ssh_cmd)
                        .hint_text(tr!("Egyéni parancs, pl. uptime", "Custom command, e.g. uptime"))
                        .desired_width(380.0)
                        .margin(vec2(10.0, 8.0)),
                );
                ui.checkbox(&mut self.ssh_sudo, RichText::new("sudo").size(13.0))
                    .on_hover_text(tr!("A parancs rendszergazdai joggal fut (a DSM-jelszavaddal)", "The command runs with administrator rights (using your DSM password)"));
                let has = !self.ssh_cmd.trim().is_empty();
                if button(ui, p, tr!("Futtatás", "Run"), Variant::Primary, has && !busy, false).on_hover_text(tr!("Az egyéni parancs futtatása a NAS-on SSH-n keresztül", "Run the custom command on the NAS over SSH")).clicked() {
                    let cmd = self.ssh_cmd.trim().to_string();
                    if self.cfg.ssh_cmd != cmd {
                        self.cfg.ssh_cmd = cmd.clone();
                        save_config(&self.cfg);
                    }
                    run = Some((cmd, self.ssh_sudo));
                }
            });
            if busy {
                ui.label(muted(p, tr!("Fut…", "Running…")));
            }
            if let Some(sm) = &self.ssh_summary {
                summary_box(ui, p, sm);
            }
            ui.label(muted(p, tr!("Nyers kimenet", "Raw output")));
            Frame::none()
                .fill(p.faint)
                .stroke(Stroke::new(1.0_f32, p.border))
                .rounding(Rounding::same(6.0))
                .inner_margin(Margin::same(10.0))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .max_height(340.0)
                        .auto_shrink([false, true])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            let txt = if self.ssh_log.is_empty() { tr!("A parancsok kimenete itt jelenik meg.", "Command output will appear here.") } else { &self.ssh_log };
                            ui.add(egui::Label::new(RichText::new(txt).monospace().size(12.5).color(p.fg)).wrap(true));
                        });
                });
        });
        if ask_upgrade {
            self.confirm_upgrade = true;
        }
        if install_jellyfin && !busy {
            self.cfg.jellyfin_dir = self.jellyfin_dir.trim().trim_end_matches('/').to_string();
            self.cfg.jellyfin_config = self.jellyfin_config.trim().to_string();
            save_config(&self.cfg);
            if self.cfg.jellyfin_dir.is_empty() {
                self.error(tr!(
                    "Add meg a Jellyfin könyvtárat a NAS-on.",
                    "Enter the Jellyfin folder on the NAS."
                ));
            } else {
                let script_path = format!("{}/fix_series_metadata.py", self.cfg.jellyfin_dir);
                let cmd = format!(
                    "sh -c 'p=\"$1\"; d=$(dirname \"$p\"); mkdir -p \"$d\"; if [ -f \"$p\" ]; then cp -p \"$p\" \"$p.bak_pre_install\"; fi; cat > \"$p\"; chmod 755 \"$p\"; echo \"Installed: $p\"' sh {}",
                    sh_single_quote(&script_path)
                );
                self.start_ssh_install(&cmd, JELLYFIN_SCRIPT);
            }
        }
        if run_jellyfin && !busy {
            self.cfg.jellyfin_dir = self.jellyfin_dir.trim().trim_end_matches('/').to_string();
            self.cfg.jellyfin_config = self.jellyfin_config.trim().to_string();
            save_config(&self.cfg);
            if self.cfg.jellyfin_dir.is_empty() {
                self.error(tr!(
                    "Add meg a Jellyfin könyvtárat a NAS-on.",
                    "Enter the Jellyfin folder on the NAS."
                ));
            } else {
                let script_path = format!("{}/fix_series_metadata.py", self.cfg.jellyfin_dir);
                let mut cmd = format!(
                    "python3 {} --apply --nfo --images --only-new",
                    sh_single_quote(&script_path)
                );
                if !self.cfg.jellyfin_config.is_empty() {
                    cmd.push_str(" --jellyfin-config ");
                    cmd.push_str(&sh_single_quote(&self.cfg.jellyfin_config));
                }
                self.start_ssh(&cmd, true);
            }
        }
        if let Some((c, sudo)) = run {
            self.start_ssh(&c, sudo);
        }
    }

    fn edit_dest_dialog(&mut self, ctx: &egui::Context, p: &Pal) {
        let Some(req) = self.edit_dest.clone() else {
            return;
        };
        let (mut save, mut cancel, mut browse) = (false, false, false);
        let mut value = req.value.clone();
        let esc = modal_w(ctx, p, self.dark, "edit_dest", 440.0, |ui| {
            ui.label(
                RichText::new(tr!("Célmappa módosítása", "Change destination folder"))
                    .font(bold(16.0))
                    .color(p.fg),
            );
            ui.add(egui::Label::new(muted(p, format!("„{}”", req.title))).wrap(true));
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(muted(
                    p,
                    tr!(
                        "Add meg az új célmappát a NAS megosztott mappájához viszonyítva, pl. homes/user/Downloads, vagy válaszd ki tallózással.",
                        "Enter the new destination relative to a NAS shared folder, e.g. homes/user/Downloads, or choose it with Browse."
                    ),
                ))
                .wrap(true),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let gap = ui.spacing().item_spacing.x;
                let btn_w = 112.0;
                let w = (ui.available_width() - btn_w - gap).max(140.0);
                let value_resp = ui.add(
                    TextEdit::singleline(&mut value)
                        .hint_text(tr!("pl. homes/nev/Downloads", "e.g. homes/name/Downloads"))
                        .desired_width(w)
                        .margin(vec2(10.0, 8.0)),
                );
                if value_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !value.trim().is_empty() {
                    save = true;
                }
                if button(ui, p, tr!("Tallózás…", "Browse…"), Variant::Outline, true, false).clicked() {
                    browse = true;
                }
            });
            ui.add_space(12.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 34.0), Layout::right_to_left(Align::Center), |ui| {
                if button(ui, p, tr!("Mentés", "Save"), Variant::Primary, !value.trim().is_empty(), false).clicked() {
                    save = true;
                }
                if button(ui, p, tr!("Mégse", "Cancel"), Variant::Outline, true, false).clicked() {
                    cancel = true;
                }
            });
        });
        if browse {
            let mut req = req;
            req.value = value.clone();
            self.edit_dest = Some(req);
            self.open_folder_picker(&value, PickerTarget::EditDest);
        } else if save {
            let dest = value.trim().trim_matches(['/', '\\']).replace('\\', "/");
            if !dest.is_empty() {
                let _ = self.tx.send(Cmd::EditDest { ids: req.ids, dest });
                self.edit_dest = None;
                self.info(tr!("Célmappa módosítása…", "Changing destination…"));
            }
        } else if cancel || esc {
            self.edit_dest = None;
        } else {
            let mut req = req;
            req.value = value;
            self.edit_dest = Some(req);
        }
    }

    fn folder_picker_dialog(&mut self, ctx: &egui::Context, p: &Pal) {
        let Some(fp) = self.folder_picker.clone() else {
            return;
        };
        let (mut choose, mut cancel) = (false, false);
        let mut nav: Option<Option<String>> = None;
        let esc = modal_w(ctx, p, self.dark, "folder_picker", 480.0, |ui| {
            ui.label(
                RichText::new(tr!("Célmappa kiválasztása", "Choose destination folder"))
                    .font(bold(16.0))
                    .color(p.fg),
            );
            ui.label(muted(
                p,
                tr!(
                    "Kattints egy mappára a megnyitásához, majd válaszd ki az aktuális mappát.",
                    "Click a folder to open it, then select the current folder."
                ),
            ));
            ui.add_space(6.0);
            if let Some(n) = &fp.notice {
                ui.add(egui::Label::new(RichText::new(n).size(12.5).color(p.destructive)).wrap(true));
                ui.add_space(4.0);
            }
            let shown = if fp.path.is_empty() { "/" } else { fp.path.as_str() };
            Frame::none()
                .fill(p.faint)
                .stroke(Stroke::new(1.0_f32, p.border))
                .rounding(Rounding::same(6.0))
                .inner_margin(Margin::same(8.0))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(trf!("Hely: {}", "Location: {}", shown))
                            .size(13.0)
                            .color(p.fg),
                    );
                });
            ui.add_space(4.0);
            let parent = if fp.path.is_empty() {
                None
            } else {
                Some(folder_parent(&fp.path))
            };
            ui.horizontal(|ui| {
                if button(ui, p, tr!("↑ Egy szinttel fel", "↑ Up one level"), Variant::Outline, parent.is_some() && !fp.loading, false).clicked() {
                    if let Some(par) = parent {
                        nav = Some(if par.is_empty() { None } else { Some(par) });
                    }
                }
            });
            ui.add_space(4.0);
            Frame::none()
                .fill(p.faint)
                .stroke(Stroke::new(1.0_f32, p.border))
                .rounding(Rounding::same(8.0))
                .inner_margin(Margin::same(8.0))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if fp.loading {
                        ui.horizontal(|ui| {
                            loading_spinner(ui, 18.0, p.fg);
                            ui.label(muted(p, tr!("Mappák betöltése…", "Loading folders…")));
                        });
                    } else if let Some(e) = &fp.error {
                        ui.add(egui::Label::new(RichText::new(e).size(13.0).color(p.destructive)).wrap(true));
                    } else if fp.entries.is_empty() {
                        ui.label(muted(p, tr!("Nincs almappa ebben a mappában.", "No subfolders in this folder.")));
                    } else {
                        egui::ScrollArea::vertical()
                            .id_source("folder_picker_list")
                            .max_height(260.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for f in &fp.entries {
                                    if folder_row(ui, p, &f.name) {
                                        nav = Some(Some(f.path.clone()));
                                    }
                                }
                            });
                    }
                });
            ui.add_space(10.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 34.0), Layout::right_to_left(Align::Center), |ui| {
                let can_choose = !fp.path.is_empty() && !fp.loading;
                if button(ui, p, tr!("Mappa kiválasztása", "Use this folder"), Variant::Primary, can_choose, false)
                    .on_hover_text(tr!("Az aktuális mappa legyen a letöltés célmappája", "Use the current folder as the download destination"))
                    .clicked()
                {
                    choose = true;
                }
                if button(ui, p, tr!("Mégse", "Cancel"), Variant::Outline, true, false).clicked() {
                    cancel = true;
                }
            });
        });
        if let Some(next) = nav {
            if let Some(pick) = self.folder_picker.as_mut() {
                pick.loading = true;
                pick.error = None;
                pick.notice = None;
                pick.fallback_request = None;
                pick.retry_notice = None;
            }
            let _ = self.tx.send(Cmd::ListFolders(next));
        } else if choose {
            if !fp.path.is_empty() {
                let dest = fp.path.trim_start_matches('/').trim_end_matches('/').to_string();
                self.last_browse_path = fp.path.clone();
                self.folder_picker = None;
                match fp.target {
                    PickerTarget::AddForm => {
                        self.dest = dest.clone();
                        self.persist_dest();
                        self.info(trf!("Célmappa kiválasztva: {}", "Destination folder selected: {}", dest));
                    }
                    PickerTarget::EditDest => {
                        if let Some(edit) = self.edit_dest.as_mut() {
                            edit.value = dest;
                        }
                    }
                }
            }
        } else if cancel || esc {
            self.folder_picker = None;
        }
    }

    fn delete_dialog(&mut self, ctx: &egui::Context, p: &Pal) {
        let Some(mut req) = self.confirm_delete.clone() else { return };
        let can_delete_files = !req.file_ids.is_empty();
        if !can_delete_files {
            req.files = false;
        }
        let (mut confirm, mut cancel) = (false, false);
        let esc = modal(ctx, p, self.dark, "del", |ui| {
            let heading = if req.ids.len() > 1 {
                trf!("Törlöd a kijelölt letöltéseket? ({})", "Delete the selected downloads? ({})", req.ids.len())
            } else {
                tr!("Törlöd a letöltést?", "Delete the download?").to_string()
            };
            ui.label(RichText::new(heading).font(bold(16.0)).color(p.fg));
            ui.add(egui::Label::new(muted(p, format!("„{}”", req.title))).wrap(true));
            ui.add_space(6.0);
            ui.radio_value(&mut req.files, false, RichText::new(tr!("Csak a feladat", "Task only")).size(14.0));
            ui.add(egui::Label::new(muted(p, tr!("Eltűnik a letöltéskezelő listájából, a letöltött fájlok a NAS-on maradnak.", "It disappears from the download client list; downloaded files stay on the NAS."))).wrap(true));
            ui.add_space(4.0);
            if can_delete_files {
                ui.radio_value(&mut req.files, true, RichText::new(tr!("A feladat és a letöltött fájlok", "The task and downloaded files")).size(14.0));
                if req.ids.len() > req.file_ids.len() {
                    ui.add(egui::Label::new(muted(p, tr!("A még nem letöltött feladatoknál nincs mit törölni, azok csak a listából tűnnek el.", "The tasks that have not downloaded anything yet have no files to delete; they only disappear from the list."))).wrap(true));
                } else {
                    ui.add(egui::Label::new(muted(p, tr!("A fájlok is törlődnek a NAS-ról. Ez nem visszavonható.", "The files are also deleted from the NAS. This cannot be undone."))).wrap(true));
                }
            } else {
                ui.add(egui::Label::new(muted(p, tr!("Ehhez még nincs letöltött fájl a NAS-on, ezért csak a feladat törölhető.", "There are no downloaded files on the NAS yet, so only the task can be removed."))).wrap(true));
            }
            ui.add_space(12.0);
            // Fixed-height row: otherwise `with_layout` would take up the whole window height
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 34.0), Layout::right_to_left(Align::Center), |ui| {
                let label = if req.files && can_delete_files {
                    tr!("Törlés fájlokkal", "Delete with files")
                } else if req.ids.len() > 1 {
                    tr!("Feladatok törlése", "Delete tasks")
                } else {
                    tr!("Feladat törlése", "Delete task")
                };
                if button(ui, p, label, Variant::Destructive, true, false).clicked() {
                    confirm = true;
                }
                if button(ui, p, tr!("Mégse", "Cancel"), Variant::Outline, true, false).clicked() {
                    cancel = true;
                }
            });
        });
        if confirm {
            for id in &req.ids {
                self.selected.remove(id);
            }
            let _ = self.tx.send(Cmd::Delete {
                ids: req.ids,
                files: req.files && can_delete_files,
                file_ids: req.file_ids,
            });
            self.confirm_delete = None;
        } else if cancel || esc {
            self.confirm_delete = None;
        } else {
            self.confirm_delete = Some(req);
        }
    }

    fn cont_dialog(&mut self, ctx: &egui::Context, p: &Pal) {
        let Some((op, name)) = self.confirm_cont.clone() else { return };
        let (mut confirm, mut cancel) = (false, false);
        let esc = modal(ctx, p, self.dark, "cont", |ui| {
            ui.label(RichText::new(format!("{}: {}?", op.label(), name)).font(bold(16.0)).color(p.fg));
            let text = match op {
                ContOp::Stop => tr!("A konténer leáll, a benne futó szolgáltatás addig nem lesz elérhető.", "The container will stop and its service will be unavailable until it is started again."),
                ContOp::Restart => tr!("A konténer újraindul, rövid időre elérhetetlen lesz.", "The container will restart and be unavailable for a short time."),
                ContOp::Update => tr!("Lefut a docker compose pull és up -d ennek a projektnek a szolgáltatásán: ha van újabb image, letölti, és újra létrehozza a konténert (a köteteken lévő adatok megmaradnak). Ez rövid leállással jár.", "Runs docker compose pull and up -d for this project's service: if a newer image exists it is downloaded and the container is recreated (data on volumes is kept). This causes a short downtime."),
                ContOp::Start => "",
            };
            ui.add(egui::Label::new(muted(p, text)).wrap(true));
            ui.add_space(12.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 34.0), Layout::right_to_left(Align::Center), |ui| {
                let v = if op == ContOp::Update { Variant::Primary } else { Variant::Destructive };
                if button(ui, p, op.label(), v, !self.ssh_running, false).clicked() {
                    confirm = true;
                }
                if button(ui, p, tr!("Mégse", "Cancel"), Variant::Outline, true, false).clicked() {
                    cancel = true;
                }
            });
        });
        if confirm {
            self.confirm_cont = None;
            self.run_container_op(op, &name);
        } else if cancel || esc {
            self.confirm_cont = None;
        }
    }

    fn upgrade_dialog(&mut self, ctx: &egui::Context, p: &Pal) {
        if !self.confirm_upgrade {
            return;
        }
        let (mut confirm, mut cancel) = (false, false);
        let esc = modal(ctx, p, self.dark, "upg", |ui| {
            ui.label(RichText::new(tr!("Telepíted a DSM-frissítést?", "Install the DSM update?")).font(bold(16.0)).color(p.fg));
            ui.add(
                egui::Label::new(muted(
                    p,
                    trf!(
                        "Futtatandó parancs: sudo {}\nA NAS újraindulhat, a futó letöltések megszakadnak. Előtte érdemes a „DSM-frissítés letöltése” gombbal letölteni a frissítést.", "Command to run: sudo {}\nThe NAS may restart and running downloads will be interrupted. It is worth downloading the update first with the “Download DSM update” button.",
                        CMD_DSM_START
                    ),
                ))
                .wrap(true),
            );
            ui.add_space(12.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 34.0), Layout::right_to_left(Align::Center), |ui| {
                if button(ui, p, tr!("Telepítés", "Install"), Variant::Destructive, true, false).clicked() {
                    confirm = true;
                }
                if button(ui, p, tr!("Mégse", "Cancel"), Variant::Outline, true, false).clicked() {
                    cancel = true;
                }
            });
        });
        if confirm {
            self.confirm_upgrade = false;
            self.start_ssh(CMD_DSM_START, true);
        } else if cancel || esc {
            self.confirm_upgrade = false;
        }
    }
}

/// Common modal window: dimmed backdrop + centered card. True if Escape was pressed.
fn modal(ctx: &egui::Context, p: &Pal, dark: bool, key: &str, add: impl FnOnce(&mut Ui)) -> bool {
    modal_w(ctx, p, dark, key, 380.0, add)
}

fn modal_w(ctx: &egui::Context, p: &Pal, dark: bool, key: &str, width: f32, add: impl FnOnce(&mut Ui)) -> bool {
    let screen = ctx.screen_rect();
    egui::Area::new(Id::new((key, "scrim")))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            ui.allocate_rect(screen, Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(if dark { 150 } else { 90 }));
        });
    // IMPORTANT: egui doesn't allow clicks on the Tooltip layer, so Foreground is needed
    egui::Area::new(Id::new((key, "dialog")))
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            Frame::none()
                .fill(p.card)
                .stroke(Stroke::new(1.0_f32, p.border))
                .rounding(Rounding::same(10.0))
                .inner_margin(Margin::same(20.0))
                .shadow(egui::epaint::Shadow {
                    offset: vec2(0.0, 8.0),
                    blur: 24.0,
                    spread: 0.0,
                    color: Color32::from_black_alpha(70),
                })
                .show(ui, |ui| {
                    ui.set_width(width);
                    add(ui);
                });
        });
    ctx.input(|i| i.key_pressed(egui::Key::Escape))
}

// ───────────────────────── Time series and charts ─────────────────────────

/// Seconds of history we keep (the largest selectable time range)
const HIST_MAX: f32 = 3600.0;

#[derive(Clone, Copy)]
struct Pt {
    t: Instant,
    wall: chrono::DateTime<chrono::Local>,
    v: f32,
}

#[derive(Serialize, Deserialize, Default)]
struct HistoryFile {
    #[serde(default)]
    series: HashMap<String, Vec<(i64, f32)>>,
}

/// Named time series (key → samples). Every chart is drawn from this.
#[derive(Default)]
struct Metrics {
    map: HashMap<String, VecDeque<Pt>>,
    stamp: Option<(Instant, chrono::DateTime<chrono::Local>)>,
}

impl Metrics {
    fn load_history(&mut self) {
        self.load_history_from(&history_path());
    }

    fn load_history_from(&mut self, path: &std::path::Path) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(file) = serde_json::from_str::<HistoryFile>(&text) else {
            return;
        };
        let now = Instant::now();
        let now_wall = chrono::Local::now();
        for (orig_key, mut samples) in file.series {
            if orig_key.starts_with("t:") || samples.is_empty() {
                continue;
            }
            // Old shared transfer series cannot be attributed to a client; drop them.
            let key = match orig_key.as_str() {
                "dl:down" | "dl:up" => continue,
                _ => orig_key,
            };
            samples.sort_by_key(|x| x.0);
            let mut q = VecDeque::new();
            for (ts, v) in samples {
                if !v.is_finite() {
                    continue;
                }
                let age = (now_wall.timestamp() - ts) as f32;
                if age < -300.0 || age > HIST_MAX + 60.0 {
                    continue;
                }
                let age = age.max(0.0);
                let t = now.checked_sub(Duration::from_secs_f32(age)).unwrap_or(now);
                let wall = chrono::Local.timestamp_opt(ts, 0).single().unwrap_or(now_wall);
                q.push_back(Pt { t, wall, v });
            }
            if !q.is_empty() {
                self.map.insert(key, q);
            }
        }
    }

    fn save_history(&self) {
        self.save_history_to(&history_path());
    }

    fn save_history_to(&self, path: &std::path::Path) {
        let now_ts = chrono::Local::now().timestamp();
        let mut file = HistoryFile::default();
        for (key, q) in &self.map {
            if key.starts_with("t:") {
                continue;
            }
            let mut pts: Vec<(i64, f32)> = q
                .iter()
                .filter_map(|p| {
                    let ts = p.wall.timestamp();
                    let age = (now_ts - ts).max(0) as f32;
                    (age <= HIST_MAX + 60.0).then_some((ts, p.v))
                })
                .collect();
            if !pts.is_empty() {
                pts.sort_by_key(|x| x.0);
                file.series.insert(key.clone(), pts);
            }
        }
        if file.series.is_empty() {
            return;
        }
        if let Ok(s) = serde_json::to_string(&file) {
            let _ = std::fs::write(path, s);
        }
    }

    /// New measurement round: the following `put` calls all get the same timestamp
    fn begin(&mut self) {
        self.stamp = Some((Instant::now(), chrono::Local::now()));
    }

    fn put(&mut self, key: &str, v: f32) {
        if !v.is_finite() {
            return;
        }
        let (t, wall) = self.stamp.unwrap_or_else(|| (Instant::now(), chrono::Local::now()));
        let q = self.map.entry(key.to_string()).or_default();
        q.push_back(Pt { t, wall, v });
        while q.front().map_or(false, |x| t.duration_since(x.t).as_secs_f32() > HIST_MAX + 60.0) {
            q.pop_front();
        }
    }

    /// Drops series that no longer update (e.g. removed container, finished download)
    fn gc(&mut self) {
        let now = Instant::now();
        self.map
            .retain(|_, q| q.back().map_or(false, |x| now.duration_since(x.t).as_secs_f32() <= HIST_MAX));
    }

    fn get(&self, key: &str) -> Option<&VecDeque<Pt>> {
        self.map.get(key)
    }
}

/// Key of a container's time series
fn ck(name: &str, what: &str) -> String {
    format!("c:{}:{}", name, what)
}

type Fmt = fn(f32) -> String;

fn f_pct(v: f32) -> String {
    format!("{:.0}%", v)
}
fn f_pct_auto(v: f32) -> String {
    if v >= 10.0 {
        format!("{:.0}%", v)
    } else if v >= 1.0 {
        format!("{:.1}%", v)
    } else {
        format!("{:.2}%", v)
    }
}
fn f_rate(v: f32) -> String {
    format!("{}/s", fmt_bytes(v.max(0.0) as u64))
}
fn f_bytes(v: f32) -> String {
    fmt_bytes(v.max(0.0) as u64)
}
fn f_temp(v: f32) -> String {
    format!("{:.0} °C", v)
}
fn f_load(v: f32) -> String {
    format!("{:.2}", v)
}

const PALETTE: [(u8, u8, u8); 12] = [
    (59, 130, 246),
    (34, 197, 94),
    (245, 158, 11),
    (168, 85, 247),
    (239, 68, 68),
    (6, 182, 212),
    (236, 72, 153),
    (132, 204, 22),
    (249, 115, 22),
    (20, 184, 166),
    (99, 102, 241),
    (234, 179, 8),
];

fn pal_color(i: usize) -> Color32 {
    let (r, g, b) = PALETTE[i % PALETTE.len()];
    Color32::from_rgb(r, g, b)
}

/// Stable color from a name (a container always keeps the same color)
fn name_color(name: &str) -> Color32 {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    pal_color(h as usize)
}

fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

struct ChartSeries {
    name: String,
    key: String,
    color: Color32,
}

fn cs(name: &str, key: impl Into<String>, color: Color32) -> ChartSeries {
    ChartSeries { name: name.to_string(), key: key.into(), color }
}

struct Chart {
    title: String,
    sub: String,
    series: Vec<ChartSeries>,
    fmt: Fmt,
    fixed_max: Option<f32>,
    stacked: bool,
    height: f32,
    /// Without a card (for embedded use)
    bare: bool,
}

impl Chart {
    fn new(title: &str, series: Vec<ChartSeries>, fmt: Fmt) -> Self {
        Chart {
            title: title.to_string(),
            sub: String::new(),
            series,
            fmt,
            fixed_max: None,
            stacked: false,
            height: 120.0,
            bare: false,
        }
    }
    fn max(mut self, v: f32) -> Self {
        self.fixed_max = Some(v);
        self
    }
    fn sub(mut self, s: &str) -> Self {
        self.sub = s.to_string();
        self
    }
    fn stacked(mut self) -> Self {
        self.stacked = true;
        self
    }
    fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }
    fn bare(mut self) -> Self {
        self.bare = true;
        self
    }
}

#[derive(Clone, Copy)]
struct LPt {
    t: Instant,
    wall: chrono::DateTime<chrono::Local>,
    v: f32,
    base: f32,
}

struct Line {
    name: String,
    color: Color32,
    pts: Vec<LPt>,
}

fn dt_secs(a: Instant, b: Instant) -> f32 {
    if a > b { a.duration_since(b) } else { b.duration_since(a) }.as_secs_f32()
}

/// Rounded-up "nice" upper bound for the vertical axis
fn nice_ceil(v: f32) -> f32 {
    if !(v > 0.0) {
        return 1.0;
    }
    let e = 10f32.powf(v.log10().floor());
    let f = v / e;
    let n = if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 2.5 {
        2.5
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    };
    n * e
}

fn build_lines(m: &Metrics, c: &Chart) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for s in &c.series {
        if let Some(q) = m.get(&s.key) {
            lines.push(Line {
                name: s.name.clone(),
                color: s.color,
                pts: q.iter().map(|p| LPt { t: p.t, wall: p.wall, v: p.v, base: 0.0 }).collect(),
            });
        }
    }
    if c.stacked && lines.len() > 1 {
        // For stacking, align the series to common timestamps
        let mut times: BTreeMap<Instant, chrono::DateTime<chrono::Local>> = BTreeMap::new();
        for l in &lines {
            for p in &l.pts {
                times.entry(p.t).or_insert(p.wall);
            }
        }
        let mut cum: BTreeMap<Instant, f32> = times.keys().map(|t| (*t, 0.0)).collect();
        for l in lines.iter_mut() {
            let by_t: HashMap<Instant, f32> = l.pts.iter().map(|p| (p.t, p.v)).collect();
            let mut out = Vec::with_capacity(times.len());
            for (t, wall) in &times {
                let v = by_t.get(t).copied().unwrap_or(0.0);
                let base = cum.get(t).copied().unwrap_or(0.0);
                out.push(LPt { t: *t, wall: *wall, v, base });
                cum.insert(*t, base + v);
            }
            l.pts = out;
        }
    }
    lines
}

fn area_mesh(top: &[egui::Pos2], bot: &[egui::Pos2], c_top: Color32, c_bot: Color32) -> Shape {
    let mut mesh = egui::epaint::Mesh::default();
    for i in 0..top.len() {
        mesh.colored_vertex(top[i], c_top);
        mesh.colored_vertex(bot[i], c_bot);
    }
    for i in 0..top.len().saturating_sub(1) {
        let a = (2 * i) as u32;
        mesh.add_triangle(a, a + 1, a + 2);
        mesh.add_triangle(a + 1, a + 3, a + 2);
    }
    Shape::mesh(mesh)
}

/// Custom tooltip: appears right next to the mouse cursor (flips over at the screen edge)
fn draw_tooltip(ctx: &egui::Context, p: &Pal, at: egui::Pos2, head: &str, rows: &[(Color32, String, String)]) {
    let layer = egui::LayerId::new(egui::Order::Tooltip, Id::new("chart_tooltip"));
    let painter = ctx.layer_painter(layer);
    let normal = FontId::new(12.5, FontFamily::Proportional);
    let strong = bold(12.5);
    let head_g = painter.layout_no_wrap(head.to_string(), strong.clone(), p.fg);
    let mut w = head_g.size().x;
    let mut glyphs = Vec::new();
    for (col, name, val) in rows {
        let a = painter.layout_no_wrap(format!("{}: ", name), normal.clone(), p.muted_fg);
        let b = painter.layout_no_wrap(val.clone(), strong.clone(), p.fg);
        w = w.max(14.0 + a.size().x + b.size().x);
        glyphs.push((*col, a, b));
    }
    let (pad, row_h) = (9.0, 17.0);
    let size = vec2(
        w + 2.0 * pad,
        2.0 * pad + head_g.size().y + if rows.is_empty() { 0.0 } else { 4.0 } + row_h * rows.len() as f32,
    );
    let screen = ctx.screen_rect();
    let mut pos = at + vec2(14.0, 16.0);
    if pos.x + size.x > screen.right() - 4.0 {
        pos.x = at.x - 14.0 - size.x;
    }
    if pos.y + size.y > screen.bottom() - 4.0 {
        pos.y = at.y - 12.0 - size.y;
    }
    pos.x = pos.x.max(4.0);
    pos.y = pos.y.max(4.0);
    let r = Rect::from_min_size(pos, size);
    painter.rect(r, Rounding::same(8.0), p.card, Stroke::new(1.0_f32, p.border));
    painter.galley(r.min + vec2(pad, pad), head_g.clone(), p.fg);
    let mut y = r.top() + pad + head_g.size().y + 4.0;
    for (col, a, b) in glyphs {
        painter.circle_filled(pos2(r.left() + pad + 4.0, y + row_h / 2.0), 3.5, col);
        let ax = r.left() + pad + 14.0;
        painter.galley(pos2(ax, y + (row_h - a.size().y) / 2.0), a.clone(), p.muted_fg);
        painter.galley(pos2(ax + a.size().x, y + (row_h - b.size().y) / 2.0), b, p.fg);
        y += row_h;
    }
}

/// A chart (area + line). When hovering with the mouse, the values of the nearest sample
/// appear right next to the cursor.
fn chart(ui: &mut Ui, p: &Pal, m: &Metrics, range: f32, c: &Chart) {
    chart_sized(ui, p, m, range, c, 0.0);
}

/// Like `chart`, but with content at least `min_h` tall; returns the natural height
fn chart_sized(ui: &mut Ui, p: &Pal, m: &Metrics, range: f32, c: &Chart, min_h: f32) -> f32 {
    let lines = build_lines(m, c);
    if c.bare {
        chart_body(ui, p, range, c, &lines, min_h)
    } else {
        card(ui, p, 14.0, |ui| chart_body(ui, p, range, c, &lines, min_h))
    }
}

fn chart_body(ui: &mut Ui, p: &Pal, range: f32, c: &Chart, lines: &[Line], min_h: f32) -> f32 {
    let now = Instant::now();
    let now_wall = chrono::Local::now();
    let range = range.max(30.0);
    let age_of = |t: Instant| now.duration_since(t).as_secs_f32();
    ui.spacing_mut().item_spacing.y = 6.0;

    // Header: title + current value(s)
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(&c.title).font(bold(14.0)).color(p.fg));
            if !c.sub.is_empty() {
                ui.label(RichText::new(&c.sub).size(12.0).color(p.muted_fg));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let fresh: Vec<(&Line, f32)> = lines
                .iter()
                .filter_map(|l| l.pts.last().filter(|q| age_of(q.t) <= 180.0).map(|q| (l, q.v)))
                .collect();
            let txt = if fresh.is_empty() {
                String::new()
            } else if c.stacked {
                trf!("Összesen {}", "Total {}", (c.fmt)(fresh.iter().map(|x| x.1).sum()))
            } else if fresh.len() <= 2 {
                fresh
                    .iter()
                    .map(|(l, v)| {
                        if c.series.len() == 1 { (c.fmt)(*v) } else { format!("{} {}", l.name, (c.fmt)(*v)) }
                    })
                    .collect::<Vec<_>>()
                    .join("   ")
            } else {
                String::new()
            };
            if !txt.is_empty() {
                ui.label(RichText::new(txt).font(bold(13.5)).color(p.fg));
            }
        });
    });

    // Plot area
    let (gutter_l, gutter_b) = (64.0, 16.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), c.height), Sense::hover());
    let plot = Rect::from_min_max(
        pos2(rect.left() + gutter_l, rect.top() + 6.0),
        pos2(rect.right() - 4.0, rect.bottom() - gutter_b),
    );
    let in_view = ui.is_rect_visible(rect);
    if in_view {
        let painter = ui.painter().with_clip_rect(rect);
        let small = FontId::new(11.0, FontFamily::Proportional);

        let data_max = lines
            .iter()
            .flat_map(|l| l.pts.iter().filter(|q| age_of(q.t) <= range).map(|q| q.v + q.base))
            .fold(0.0f32, f32::max);
        let maxv = c.fixed_max.unwrap_or_else(|| nice_ceil(data_max * 1.1));
        let pos = |t: Instant, v: f32| -> egui::Pos2 {
            pos2(
                plot.right() - plot.width() * (age_of(t) / range).clamp(0.0, 1.0),
                plot.bottom() - plot.height() * (v / maxv).clamp(0.0, 1.0),
            )
        };

        // Grid and vertical axis labels
        for (i, f) in [0.0f32, 0.5, 1.0].iter().enumerate() {
            let y = plot.bottom() - plot.height() * f;
            let col = if i == 0 { p.border } else { p.border.gamma_multiply(0.6) };
            painter.hline(plot.x_range(), y, Stroke::new(1.0_f32, col));
            painter.text(pos2(plot.left() - 6.0, y), Align2::RIGHT_CENTER, (c.fmt)(maxv * f), small.clone(), p.muted_fg);
        }
        // Horizontal axis: timestamps
        let tfmt = if range <= 400.0 { "%H:%M:%S" } else { "%H:%M" };
        for i in 0..=4 {
            let f = i as f32 / 4.0;
            let w = now_wall - chrono::Duration::milliseconds((range * (1.0 - f) * 1000.0) as i64);
            let (al, x) = match i {
                0 => (Align2::LEFT_TOP, plot.left()),
                4 => (Align2::RIGHT_TOP, plot.right()),
                _ => (Align2::CENTER_TOP, plot.left() + plot.width() * f),
            };
            painter.text(pos2(x, plot.bottom() + 3.0), al, w.format(tfmt).to_string(), small.clone(), p.muted_fg);
        }

        // Data series
        let mut any = false;
        for l in lines {
            let vis: Vec<&LPt> = l.pts.iter().filter(|q| age_of(q.t) <= range).collect();
            let top: Vec<egui::Pos2> = vis.iter().map(|q| pos(q.t, q.v + q.base)).collect();
            let bot: Vec<egui::Pos2> = vis.iter().map(|q| pos(q.t, q.base)).collect();
            if top.len() >= 2 {
                any = true;
                let (a_top, a_bot) = if c.stacked { (200, 150) } else { (95, 6) };
                painter.add(area_mesh(&top, &bot, with_alpha(l.color, a_top), with_alpha(l.color, a_bot)));
                painter.add(Shape::line(top, Stroke::new(1.5_f32, l.color)));
            } else if top.len() == 1 {
                any = true;
                painter.circle_filled(top[0], 2.5, l.color);
            }
        }
        if !any {
            painter.text(plot.center(), Align2::CENTER_CENTER, tr!("Még nincs adat", "No data yet"), FontId::new(12.5, FontFamily::Proportional), p.muted_fg);
        }

        // Hover: nearest sample, values next to the cursor
        if let Some(hp) = resp.hover_pos() {
            if hp.x >= plot.left() && hp.x <= plot.right() {
                let age_h = (plot.right() - hp.x) / plot.width() * range;
                let mut best: Option<(f32, Instant, chrono::DateTime<chrono::Local>)> = None;
                for l in lines {
                    for q in &l.pts {
                        let a = age_of(q.t);
                        if a > range {
                            continue;
                        }
                        let d = (a - age_h).abs();
                        if best.map_or(true, |b| d < b.0) {
                            best = Some((d, q.t, q.wall));
                        }
                    }
                }
                if let Some((_, bt, bwall)) = best {
                    let x = pos(bt, 0.0).x;
                    painter.vline(x, plot.y_range(), Stroke::new(1.0_f32, p.muted_fg.gamma_multiply(0.7)));
                    let mut rows: Vec<(f32, Color32, String, String)> = Vec::new();
                    let mut total = 0.0f32;
                    for l in lines {
                        let near = l.pts.iter().min_by(|a, b| {
                            dt_secs(a.t, bt).partial_cmp(&dt_secs(b.t, bt)).unwrap_or(std::cmp::Ordering::Equal)
                        });
                        if let Some(q) = near {
                            if dt_secs(q.t, bt) <= 45.0 {
                                painter.circle_filled(pos(q.t, q.v + q.base), 3.5, l.color);
                                total += q.v;
                                rows.push((q.v, l.color, l.name.clone(), (c.fmt)(q.v)));
                            }
                        }
                    }
                    if c.stacked {
                        rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                        rows.truncate(14);
                    }
                    let mut rows: Vec<(Color32, String, String)> = rows.into_iter().map(|(_, c, n, v)| (c, n, v)).collect();
                    if c.stacked && rows.len() > 1 {
                        rows.push((p.muted_fg, tr!("Összesen", "Total").to_string(), (c.fmt)(total)));
                    }
                    let ago = age_of(bt);
                    let head = if ago < 2.0 {
                        trf!("{}  (most)", "{}  (now)", bwall.format("%H:%M:%S"))
                    } else {
                        trf!("{}  ({} ezelőtt)", "{}  ({} ago)", bwall.format("%H:%M:%S"), fmt_eta(ago as u64))
                    };
                    draw_tooltip(ui.ctx(), p, hp, &head, &rows);
                }
            }
        }
    }

    // Legend for multiple series: wrapped by hand so it never widens the card
    if lines.len() >= 2 {
        let font = FontId::new(12.0, FontFamily::Proportional);
        let avail = ui.available_width();
        let items: Vec<(std::sync::Arc<egui::Galley>, Color32)> = lines
            .iter()
            .map(|l| (ui.painter().layout_no_wrap(l.name.clone(), font.clone(), p.muted_fg), l.color))
            .collect();
        let (row_h, gap) = (16.0f32, 12.0f32);
        let (mut x, mut y) = (0.0f32, 0.0f32);
        let mut offs: Vec<egui::Vec2> = Vec::with_capacity(items.len());
        for (g, _) in &items {
            let w = 12.0 + g.size().x;
            if x > 0.0 && x + w > avail {
                x = 0.0;
                y += row_h;
            }
            offs.push(vec2(x, y));
            x += w + gap;
        }
        let (r, _) = ui.allocate_exact_size(vec2(avail, y + row_h), Sense::hover());
        let painter = ui.painter().with_clip_rect(r);
        for ((g, col), o) in items.iter().zip(offs) {
            let o = r.min + o;
            painter.circle_filled(pos2(o.x + 4.0, o.y + row_h / 2.0), 4.0, *col);
            painter.galley(pos2(o.x + 12.0, o.y + (row_h - g.size().y) / 2.0), g.clone(), p.muted_fg);
        }
    }

    // The card's natural height; shorter cards are aligned to the tallest one
    let natural = ui.min_rect().height();
    let pad = min_h - natural - ui.spacing().item_spacing.y;
    if pad > 0.0 {
        ui.add_space(pad);
    }
    natural
}

/// Charts in two columns; skips any that has no data yet
fn chart_grid(ui: &mut Ui, p: &Pal, m: &Metrics, range: f32, key: &str, charts: Vec<Chart>) {
    let charts: Vec<Chart> = charts
        .into_iter()
        .filter(|c| c.series.iter().any(|s| m.get(&s.key).map_or(false, |q| !q.is_empty())))
        .collect();
    if charts.is_empty() {
        return;
    }
    // All cards match the tallest card in the grid (based on the previous frame's value)
    let id = Id::new(("chart_grid_h", key));
    let min_h = ui.ctx().data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let mut tallest = 0.0f32;
    for pair in charts.chunks(2) {
        ui.columns(2, |cols| {
            for (i, c) in pair.iter().enumerate() {
                let h = chart_sized(&mut cols[i], p, m, range, c, min_h);
                tallest = tallest.max(h);
            }
        });
    }
    if (tallest - min_h).abs() > 0.5 {
        ui.ctx().data_mut(|d| d.insert_temp(id, tallest));
        ui.ctx().request_repaint();
    }
}

/// Time range selector (5 min / 15 min / 1 hour)
fn range_picker(ui: &mut Ui, range: &mut f32) {
    for (secs, label) in [(3600.0f32, tr!("1 óra", "1 hour")), (900.0, tr!("15 perc", "15 min")), (300.0, tr!("5 perc", "5 min"))] {
        ui.selectable_value(range, secs, label);
    }
}

/// Builds a readable summary from the output of the commands started by buttons
fn summarize(kind: SshKind, code: i32, out: &str) -> Option<Summary> {
    if kind == SshKind::Custom {
        return None;
    }
    let json = out.lines().find_map(|l| {
        l.trim()
            .strip_prefix("Result:")
            .and_then(|r| serde_json::from_str::<Value>(r.trim()).ok())
    });
    if kind == SshKind::DsmCheck {
        if let Some(j) = &json {
            if let Some(avail) = j["available"].as_bool() {
                if !avail {
                    return Some(Summary { ok: true, title: tr!("A DSM naprakész, nincs elérhető frissítés.", "DSM is up to date; no update is available.").into(), lines: vec![] });
                }
                let mut lines = Vec::new();
                let ver = j["version"].as_str().unwrap_or(tr!("ismeretlen", "unknown"));
                lines.push(trf!("Verzió: {}", "Version: {}", ver));
                if let Some(t) = j["type"].as_str() {
                    let hu = match t {
                        "nano" => tr!("kisebb frissítés (Update)", "minor update"),
                        "smallpatch" => tr!("javítócsomag", "patch"),
                        "critical" => tr!("kritikus frissítés", "critical update"),
                        other => other,
                    };
                    lines.push(trf!("Típus: {}", "Type: {}", hu));
                }
                if let Some(b) = j["version_details"]["isSecurityVersion"].as_bool() {
                    lines.push(trf!("Biztonsági frissítés: {}", "Security update: {}", if b { tr!("igen", "yes") } else { tr!("nem", "no") }));
                }
                match j["reboot"].as_str() {
                    Some("now") => lines.push(tr!("A telepítés után a NAS újraindul.", "The NAS will restart after installation.").into()),
                    Some("later") => lines.push(tr!("Újraindítás később szükséges.", "A restart will be required later.").into()),
                    Some("none") | None => {}
                    Some(o) => lines.push(trf!("Újraindítás: {}", "Restart: {}", o)),
                }
                match j["restart"].as_str() {
                    Some("some") => lines.push(tr!("Néhány szolgáltatás újraindul.", "Some services will restart.").into()),
                    Some("all") => lines.push(tr!("Minden szolgáltatás újraindul.", "All services will restart.").into()),
                    _ => {}
                }
                lines.push(tr!("Letöltés: „DSM-frissítés letöltése”, majd „DSM telepítése…”.", "To update: “Download DSM update”, then “Install DSM…”.").into());
                return Some(Summary { ok: true, title: tr!("Új DSM-frissítés érhető el!", "A new DSM update is available!").into(), lines });
            }
        }
    }
    let last = out.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).last().unwrap_or("").to_string();
    let mut lines = Vec::new();
    if !last.is_empty() && last.chars().count() < 160 && !last.starts_with("Result:") {
        lines.push(last);
    }
    let title = if code == 0 {
        match kind {
            SshKind::DsmDownload => tr!("A parancs lefutott (a letöltés elindult vagy kész).", "The command finished (the download has started or is complete)."),
            SshKind::DsmStart => tr!("A telepítés elindult.", "Installation has started."),
            SshKind::PkgUpgrade => tr!("A csomagfrissítés lefutott.", "The package update finished."),
            _ => tr!("A parancs sikeresen lefutott.", "The command completed successfully."),
        }
        .to_string()
    } else {
        trf!("A parancs hibával tért vissza (kód: {}).", "The command returned an error (code: {}).", code)
    };
    Some(Summary { ok: code == 0, title, lines })
}

fn summary_box(ui: &mut Ui, p: &Pal, sm: &Summary) {
    Frame::none()
        .fill(p.faint)
        .stroke(Stroke::new(1.0_f32, if sm.ok { p.ok } else { p.destructive }))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(RichText::new(&sm.title).font(bold(14.5)).color(if sm.ok { p.fg } else { p.destructive }));
            for l in &sm.lines {
                ui.label(muted(p, l.clone()));
            }
        });
}

enum ContAct {
    Toggle,
    Op(ContOp),
}

/// A container row: status, current resource usage and action buttons
fn container_row(ui: &mut Ui, p: &Pal, c: &ContainerInfo, expanded: bool, busy: bool) -> Option<ContAct> {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 62.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let mut act = None;
    if ui.rect_contains_pointer(rect) {
        ui.painter().rect_filled(rect.shrink2(vec2(6.0, 3.0)), Rounding::same(6.0), p.faint);
    }
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0_f32, p.border));

    // Expand arrow
    let cc = pos2(rect.left() + 18.0, rect.center().y);
    let chev = Stroke::new(1.6_f32, p.muted_fg);
    if expanded {
        ui.painter().add(Shape::line(vec![pos2(cc.x - 4.0, cc.y - 2.0), pos2(cc.x, cc.y + 2.5), pos2(cc.x + 4.0, cc.y - 2.0)], chev));
    } else {
        ui.painter().add(Shape::line(vec![pos2(cc.x - 2.0, cc.y - 4.0), pos2(cc.x + 2.5, cc.y), pos2(cc.x - 2.0, cc.y + 4.0)], chev));
    }

    let (btn, gap) = (30.0, 4.0);
    let btns_w = 4.0 * btn + 3.0 * gap;
    let left_x = rect.left() + 36.0;
    let right_x = rect.right() - 16.0;
    let left_w = (right_x - btns_w - 14.0 - left_x).max(120.0);
    let top = rect.top() + 10.0;

    // Row 1: status dot, name, health
    let dot = if !c.running {
        p.muted_fg
    } else if c.health == "unhealthy" {
        p.destructive
    } else {
        p.ok
    };
    ui.painter().circle_filled(pos2(left_x + 4.0, top + 10.0), 4.0, dot);
    let name_col = if c.running { p.fg } else { p.muted_fg };
    let name_g = ellipsized(ui, &c.name, bold(14.5), name_col, (left_w - 16.0 - 90.0).max(60.0));
    let name_w = name_g.size().x;
    ui.painter().galley(pos2(left_x + 16.0, top), name_g, name_col);
    if !c.health.is_empty() {
        let hc = match c.health.as_str() {
            "healthy" => p.ok,
            "unhealthy" => p.destructive,
            _ => p.muted_fg,
        };
        let g = ui.painter().layout_no_wrap(c.health.clone(), bold(11.0), hc);
        let br = Rect::from_min_size(pos2(left_x + 16.0 + name_w + 8.0, top + 1.0), vec2(g.size().x + 14.0, 18.0));
        ui.painter().rect_stroke(br, Rounding::same(9.0), Stroke::new(1.0_f32, hc));
        ui.painter().galley(br.center() - g.size() / 2.0, g, hc);
    }

    // Row 2: resource usage
    let line2 = if c.running && c.has_stats {
        let mem = if c.mem_limit.is_empty() {
            c.mem.clone()
        } else {
            format!("{} / {} ({})", c.mem, c.mem_limit, c.mem_pct)
        };
        let mut s = format!("CPU {}   ·   RAM {}", c.cpu, mem);
        if let (Some(a), Some(b)) = (c.rx_rate, c.tx_rate) {
            s += &format!("   ·   ↓ {}/s  ↑ {}/s", fmt_bytes(a as u64), fmt_bytes(b as u64));
        }
        s
    } else {
        c.status.clone()
    };
    let g = ellipsized(ui, &line2, FontId::new(12.5, FontFamily::Proportional), p.muted_fg, left_w - 16.0);
    ui.painter().galley(pos2(left_x + 16.0, top + 26.0), g, p.muted_fg);

    // Action buttons
    let bx0 = right_x - btns_w;
    let cy = rect.center().y;
    let slot = |i: usize| Rect::from_center_size(pos2(bx0 + btn / 2.0 + i as f32 * (btn + gap), cy), vec2(btn, btn));
    let base = ui.id();
    let id = |k: &str| base.with((k, &c.name));
    if icon_button_at(ui, p, slot(0), id("start"), Icon::Play, tr!("Indítás", "Start"), !c.running && !busy, false) {
        act = Some(ContAct::Op(ContOp::Start));
    }
    if icon_button_at(ui, p, slot(1), id("stop"), Icon::Stop, tr!("Leállítás", "Stop"), c.running && !busy, true) {
        act = Some(ContAct::Op(ContOp::Stop));
    }
    if icon_button_at(ui, p, slot(2), id("restart"), Icon::Restart, tr!("Újraindítás", "Restart"), !busy, false) {
        act = Some(ContAct::Op(ContOp::Restart));
    }
    let upd_tip = if c.compose.is_some() {
        tr!("Frissítés: új image letöltése és a konténer újralétrehozása (docker compose pull + up -d)", "Update: pull a new image and recreate the container (docker compose pull + up -d)")
    } else {
        tr!("Csak Docker Compose-szal (Container Manager → Projekt) létrehozott konténer frissíthető innen", "Only containers created with Docker Compose (Container Manager → Project) can be updated from here")
    };
    if icon_button_at(ui, p, slot(3), id("update"), Icon::Update, upd_tip, c.compose.is_some() && !busy, false) {
        act = Some(ContAct::Op(ContOp::Update));
    }
    if act.is_none() && resp.clicked() {
        act = Some(ContAct::Toggle);
    }
    act
}

/// Details of the expanded container: full resource usage and charts
fn container_detail(ui: &mut Ui, p: &Pal, m: &Metrics, range: f32, c: &ContainerInfo) {
    Frame::none().fill(p.faint).inner_margin(Margin::symmetric(16.0, 12.0)).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 10.0;
        let dash = |t: &str| if t.is_empty() { "–".to_string() } else { t.to_string() };
        ui.columns(3, |cols| {
            stat(&mut cols[0], p, "Image", &dash(&c.image));
            stat(&mut cols[1], p, tr!("Állapot", "Status"), &dash(&c.status));
            stat(&mut cols[2], p, tr!("Portok", "Ports"), &dash(&c.ports));
        });
        ui.columns(3, |cols| {
            let (pr, sv) = c
                .compose
                .as_ref()
                .map(|x| (x.project.clone(), x.service.clone()))
                .unwrap_or_default();
            stat(&mut cols[0], p, tr!("Compose-projekt", "Compose project"), &dash(&pr));
            stat(&mut cols[1], p, tr!("Szolgáltatás", "Service"), &dash(&sv));
            stat(&mut cols[2], p, tr!("Azonosító", "ID"), &dash(&c.id));
        });
        if c.running && c.has_stats {
            meter(ui, p, "CPU", c.cpu_pct / 100.0, &dash(&c.cpu));
            let mem = if c.mem_limit.is_empty() {
                c.mem.clone()
            } else {
                format!("{} / {}  ({})", c.mem, c.mem_limit, c.mem_pct)
            };
            meter(ui, p, tr!("Memória", "Memory"), c.mem_pct_f / 100.0, &mem);
            ui.label(muted(
                p,
                trf!(
                    "Hálózat (összesen): ↓ {} / ↑ {}   ·   Lemez (összesen): olvasás {} / írás {}   ·   Folyamatok: {}", "Network (total): ↓ {} / ↑ {}   ·   Disk (total): read {} / write {}   ·   Processes: {}",
                    fmt_bytes(c.rx_b as u64),
                    fmt_bytes(c.tx_b as u64),
                    fmt_bytes(c.br_b as u64),
                    fmt_bytes(c.bw_b as u64),
                    dash(&c.pids),
                ),
            ));
        } else {
            ui.label(muted(p, tr!("A konténer nem fut, ezért nincs élő erőforrás-adat.", "The container is not running, so there is no live resource data.")));
        }
        let n = &c.name;
        let charts = vec![
            Chart::new("CPU", vec![cs("CPU", ck(n, "cpu"), pal_color(0))], f_pct_auto).bare().height(90.0),
            Chart::new(tr!("Memória", "Memory"), vec![cs(tr!("Memória", "Memory"), ck(n, "mem"), pal_color(3))], f_bytes).bare().height(90.0),
            Chart::new(
                tr!("Hálózat", "Network"),
                vec![cs(tr!("Letöltés", "Download"), ck(n, "rx"), p.ok), cs(tr!("Feltöltés", "Upload"), ck(n, "tx"), pal_color(2))],
                f_rate,
            )
            .bare()
            .height(90.0),
            Chart::new(
                tr!("Lemez I/O", "Disk I/O"),
                vec![cs(tr!("Olvasás", "Read"), ck(n, "br"), pal_color(0)), cs(tr!("Írás", "Write"), ck(n, "bw"), pal_color(8))],
                f_rate,
            )
            .bare()
            .height(90.0),
        ];
        chart_grid(ui, p, m, range, &format!("cd:{}", c.name), charts);
    });
}

fn stat(ui: &mut Ui, p: &Pal, label: &str, value: &str) {
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.label(muted(p, label));
    // Long values (image name, port list) are truncated so they don't widen the window; full text on hover
    ui.add(egui::Label::new(RichText::new(value).font(bold(15.0)).color(p.fg)).truncate(true))
        .on_hover_text(value);
}

fn meter(ui: &mut Ui, p: &Pal, label: &str, frac: f32, right: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).font(bold(13.0)).color(p.fg));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(muted(p, right));
        });
    });
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    ui.painter().rect_filled(r, Rounding::same(3.0), p.border);
    let frac = frac.clamp(0.0, 1.0);
    let col = if frac > 0.9 {
        p.destructive
    } else if frac > 0.75 {
        Color32::from_rgb(245, 158, 11)
    } else {
        p.ok
    };
    if frac > 0.0 {
        ui.painter().rect_filled(
            Rect::from_min_size(r.min, vec2((r.width() * frac).max(6.0), 6.0)),
            Rounding::same(3.0),
            col,
        );
    }
}

fn main() -> Result<(), eframe::Error> {
    // Only one SynoDash may run at a time; a second launch restores the existing
    // window (also from the tray) and exits immediately.
    let _single_instance = match single_instance::Guard::acquire() {
        Some(guard) => guard,
        None => {
            // Wake the running instance (so it clears its hidden-to-tray flag and
            // repaints) and restore the native window as an immediate fallback.
            single_instance::signal_show();
            single_instance::focus_existing();
            return Ok(());
        }
    };
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    #[cfg(target_os = "windows")]
    {
        // DX12 on the integrated GPU avoids hybrid-GPU/OpenGL presentation flicker.
        // WGPU_BACKEND / WGPU_POWER_PREF can still override this for diagnostics.
        if std::env::var_os("WGPU_BACKEND").is_none() {
            wgpu_options.supported_backends = eframe::wgpu::Backends::DX12;
        }
        if std::env::var_os("WGPU_POWER_PREF").is_none() {
            wgpu_options.power_preference = eframe::wgpu::PowerPreference::LowPower;
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1000.0, 680.0])
            .with_min_inner_size([680.0, 460.0])
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon_128.rgba").to_vec(),
                width: 128,
                height: 128,
            }),
        // The app stores its own dark/light choice; system theme events must not override it
        follow_system_theme: false,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        ..Default::default()
    };
    eframe::run_native(
        "SynoDash",
        options,
        Box::new(|cc| Box::new(App::new(cc))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsm_check_summary() {
        let out = "UPGRADE_CHECKNEWDSM\nResult: {\"available\":true,\"reboot\":\"now\",\"restart\":\"some\",\"type\":\"nano\",\"version\":\"DSM 7.4.1-90080 Update 2\",\"version_details\":{\"buildnumber\":90080,\"isSecurityVersion\":true,\"major\":7,\"micro\":1,\"minor\":4,\"nano\":2,\"os_name\":\"DSM\"}}\n";
        let sm = summarize(SshKind::DsmCheck, 0, out).unwrap();
        assert!(sm.title.contains("Új DSM"));
        assert!(sm.lines.iter().any(|l| l.contains("DSM 7.4.1-90080 Update 2")));
        assert!(sm.lines.iter().any(|l| l.contains("Biztonsági frissítés: igen")));
        let none = summarize(SshKind::DsmCheck, 0, "Result: {\"available\":false}\n").unwrap();
        assert!(none.title.contains("naprakész"));
    }

    #[test]
    fn task_detail_parse() {
        let v: Value = serde_json::from_str(r#"{
            "tasks": [{
                "id": "dbid_1",
                "type": "bt",
                "title": "movie.mkv",
                "size": "123456",
                "status": "downloading",
                "status_extra": { "error_detail": "file_not_exist" },
                "additional": {
                    "detail": {
                        "destination": "MYNAS/FILMEK",
                        "create_time": 1781000000,
                        "completed_time": 0,
                        "uri": "https://example.test/movie.torrent",
                        "username": "demo"
                    },
                    "transfer": {
                        "size_downloaded": "1000",
                        "size_uploaded": 200,
                        "speed_download": 100,
                        "speed_upload": 50
                    },
                    "file": [{
                        "filename": "movie.mkv",
                        "size": "123456",
                        "size_downloaded": "1000",
                        "priority": "normal"
                    }],
                    "tracker": [{
                        "url": "udp://tracker.example.test:1337/announce",
                        "status": "Success",
                        "seeds": 12,
                        "peers": 3
                    }, {
                        "url": "https://bad.example.test/announce",
                        "status": "Error",
                        "seeds": 0,
                        "peers": 0
                    }]
                }
            }]
        }"#).unwrap();
        let t = &parse_tasks(&v)[0];
        assert_eq!(t.title, "movie.mkv");
        assert_eq!(t.kind, "bt");
        assert_eq!(t.size, 123456);
        assert_eq!(t.downloaded, 1000);
        assert_eq!(t.speed_down, 100);
        assert_eq!(t.speed_up, 50);
        assert_eq!(t.uploaded, 200);
        assert!((t.ratio - 0.2).abs() < 1e-9);
        assert_eq!(fmt_ratio(t.ratio), "0.20");
        assert_eq!(fmt_ratio(-1.0), "–");
        assert_eq!(t.dest, "MYNAS/FILMEK");
        assert_eq!(t.uri, "https://example.test/movie.torrent");
        assert_eq!(t.username, "demo");
        assert_eq!(t.create_time, 1781000000);
        assert_eq!(t.completed_time, 0);
        assert_eq!(t.error_detail, "file_not_exist");
        assert_eq!(t.files.len(), 1);
        assert_eq!(t.files[0].filename, "movie.mkv");
        assert_eq!(t.files[0].size, 123456);
        assert_eq!(t.files[0].downloaded, 1000);
        assert_eq!(t.trackers.len(), 2);
        assert_eq!(t.trackers[0].seeds, 12);
        assert_eq!(t.trackers[0].peers, 3);
        assert!(tracker_status_ok(&t.trackers[0].status));
        assert!(tracker_status_error(&t.trackers[1].status));
        assert_eq!(fmt_ts(0), "–");
        assert!(!fmt_ts(1781000000).contains('–'));
        assert_ne!(task_eta(t), tr!("Nem áll rendelkezésre", "Not available"));
        assert_eq!(t.eta, -1);
        assert_eq!(task_eta_secs(t), Some((123456 - 1000) / 100));
        let mut a = (*t).clone();
        let mut b = (*t).clone();
        a.eta = 9999;
        b.eta = 60;
        assert_eq!(task_eta_secs(&b), Some(60));
        a.title = "b.mkv".into();
        b.title = "a.mkv".into();
        a.size = 50;
        b.size = 100;
        let mut list = vec![a, b];
        sort_tasks(&mut list, TaskSort::Name, false);
        assert_eq!(list[0].title, "a.mkv");
        sort_tasks(&mut list, TaskSort::Size, true);
        assert_eq!(list[0].size, 100);
        sort_tasks(&mut list, TaskSort::Eta, false);
        assert_eq!(task_eta_secs(&list[0]), Some(60));
    }

    #[test]
    fn config_json_omits_did() {
        let cfg = Config {
            host: "192.0.2.10:5000".into(),
            user: "demo".into(),
            ..Default::default()
        };
        let s = serde_json::to_string(&cfg).unwrap();
        assert!(!s.contains("\"did\""));
        let parsed: Config = serde_json::from_str(
            r#"{"host":"192.0.2.10:5000","user":"demo","did":"legacy-token"}"#,
        )
        .unwrap();
        assert_eq!(parsed.host, "192.0.2.10:5000");
        assert_eq!(parsed.user, "demo");
    }

    #[test]
    fn metrics_history_roundtrip() {
        let path = std::env::temp_dir().join(format!("synodash_history_test_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut m = Metrics::default();
        m.begin();
        m.put("dl:qb:down", 1234.0);
        m.put("dl:qb:up", 56.0);
        m.put("t:dbid_1:down", 999.0);
        m.gc();
        m.save_history_to(&path);
        let mut loaded = Metrics::default();
        loaded.load_history_from(&path);
        assert!(loaded.get("dl:qb:down").is_some());
        assert!(loaded.get("dl:qb:up").is_some());
        assert!(loaded.get("t:dbid_1:down").is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn torrent_common_prefix_is_stripped() {
        let mk = |name: &str| TaskFile {
            filename: name.into(),
            size: 1,
            downloaded: 0,
        };
        let eps = vec![
            mk("Show.S01/ep01.mkv"),
            mk("Show.S01/ep02.mkv"),
            mk("Show.S01/Subs/ep01.srt"),
        ];
        assert_eq!(common_file_prefix(&eps), "Show.S01/");
        assert_eq!(common_file_prefix(&[mk("a.mkv"), mk("b.mkv")]), "");
        assert_eq!(common_file_prefix(&[]), "");
        assert_eq!(
            common_file_prefix(&[mk("release.nfo"), mk("Show.S01/ep01.mkv")]),
            "Show.S01/"
        );
    }

    #[test]
    fn task_detail_ui_does_not_panic() {
        let ctx = egui::Context::default();
        let p = Pal::new(false);
        let t = Task {
            id: "dbid_1".into(),
            title: "movie.mkv".into(),
            status: "finished".into(),
            size: 123456,
            downloaded: 123456,
            speed_down: 0,
            speed_up: 0,
            dest: "MYNAS/FILMEK".into(),
            kind: "bt".into(),
            uri: "https://example.test/movie.torrent".into(),
            username: "demo".into(),
            create_time: 1781000000,
            completed_time: 1781000600,
            eta: -1,
            uploaded: 500,
            ratio: 0.75,
            popularity: 1.5,
            files: vec![
                TaskFile { filename: "movie.mkv".into(), size: 123456, downloaded: 123456 },
                TaskFile { filename: "sample.txt".into(), size: 100, downloaded: 0 },
            ],
            trackers: vec![
                TaskTracker { url: "udp://tracker.example.test:1337/announce".into(), status: "Success".into(), seeds: 12, peers: 3 },
                TaskTracker { url: "https://bad.example.test/announce".into(), status: "Error".into(), seeds: 0, peers: 0 },
            ],
            error_detail: String::new(),
        };
        let mut f = |ctx: &egui::Context| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = task_row(ui, &p, &t, true, false, true);
                let _ = task_detail(ui, &p, &t);
            });
        };
        for _ in 0..2 {
            let _ = frame(&ctx, vec2(1000.0, 680.0), None, &mut f);
        }
    }

    fn mock_server_session(addr: std::net::SocketAddr) -> Session {
        Session {
            http: build_http(false).unwrap(),
            creds: Creds {
                base: format!("http://{}", addr),
                user: "demo".into(),
                pass: "secret".into(),
                otp: String::new(),
                did: String::new(),
                insecure: false,
            },
            sid: "sid123".into(),
            did: None,
        }
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).unwrap();
            assert!(n > 0, "connection closed before headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
        assert!(!headers.to_ascii_lowercase().contains("transfer-encoding: chunked"));
        let content_len: usize = headers
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse().ok())
            })
            .unwrap_or(0);
        while buf.len() < header_end + content_len {
            let n = stream.read(&mut tmp).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        (headers, buf[header_end..].to_vec())
    }

    fn write_http_json(stream: &mut std::net::TcpStream, payload: &str) {
        use std::io::Write;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        );
        let _ = stream.write_all(resp.as_bytes());
    }

    #[test]
    fn torrent_upload_uses_download_station2() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            write_http_json(&mut stream, r#"{"success":true,"data":{}}"#);
            req
        });
        let s = mock_server_session(addr);
        let r = s.create_torrent_once("movie.torrent", b"d4:infod4:name3:abc", "video/film");
        assert!(r.is_ok(), "{:?}", r.err());
        let (headers, body) = handle.join().unwrap();
        let request_line = headers.lines().next().unwrap();
        assert!(request_line.contains("/webapi/entry.cgi?"));
        assert!(request_line.contains("_sid=sid123"));
        let body_s = String::from_utf8_lossy(&body);
        assert!(body_s.contains("name=\"api\"\r\n\r\nSYNO.DownloadStation2.Task"), "body: {}", body_s);
        assert!(body_s.contains("name=\"version\"\r\n\r\n2"), "body: {}", body_s);
        assert!(body_s.contains("name=\"method\"\r\n\r\ncreate"), "body: {}", body_s);
        assert!(body_s.contains("name=\"type\"\r\n\r\n\"file\""), "body: {}", body_s);
        assert!(body_s.contains("name=\"file\"\r\n\r\n[\"torrent\"]"), "body: {}", body_s);
        assert!(body_s.contains("name=\"destination\"\r\n\r\n\"video/film\""), "body: {}", body_s);
        assert!(body_s.contains("name=\"create_list\"\r\n\r\nfalse"), "body: {}", body_s);
        assert!(body_s.contains("name=\"torrent\"; filename=\"movie.torrent\""), "body: {}", body_s);
        assert!(body_s.contains("Content-Type: application/octet-stream"), "body: {}", body_s);
    }

    #[test]
    fn torrent_upload_falls_back_to_legacy_api() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut out = Vec::new();
            for payload in [
                r#"{"success":false,"error":{"code":102}}"#,
                r#"{"success":true,"data":{}}"#,
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                write_http_json(&mut stream, payload);
                out.push(req);
            }
            out
        });
        let s = mock_server_session(addr);
        let r = s.create_torrent_once("movie.torrent", b"d4:infod4:name3:abc", "video/film");
        assert!(r.is_ok(), "{:?}", r.err());
        let reqs = handle.join().unwrap();
        assert!(reqs[0].0.lines().next().unwrap().contains("/webapi/entry.cgi?"));
        let second_line = reqs[1].0.lines().next().unwrap();
        assert!(second_line.contains("/webapi/DownloadStation/task.cgi"));
        let body_s = String::from_utf8_lossy(&reqs[1].1);
        assert!(body_s.contains("name=\"api\"\r\n\r\nSYNO.DownloadStation.Task"), "body: {}", body_s);
        assert!(body_s.contains("name=\"file\"; filename=\"movie.torrent\""), "body: {}", body_s);
    }

    #[test]
    fn qb_path_and_status_mapping() {
        assert_eq!(qb_savepath("video/movies").as_deref(), Some("/volume1/video/movies"));
        assert_eq!(qb_savepath("/video/series").as_deref(), Some("/volume1/video/series"));
        assert_eq!(qb_savepath("/volume1/homes/user/Downloads").as_deref(), Some("/volume1/homes/user/Downloads"));
        assert_eq!(qb_savepath(""), None);
        assert_eq!(qb_dest_from_save_path("/volume1/video/a"), "video/a");
        assert_eq!(qb_dest_from_save_path("/volume1/homes/user/Downloads"), "homes/user/Downloads");
        assert_eq!(qb_dest_from_save_path("/volume1"), "");
        assert_eq!(qb_status("stalledUP"), "seeding");
        assert_eq!(qb_status("pausedUP"), "finished");
        assert_eq!(qb_status("stoppedUP"), "finished");
        assert_eq!(qb_status("pausedDL"), "paused");
        assert_eq!(qb_status("downloading"), "downloading");
        assert_eq!(qb_status("queuedDL"), "waiting");
        assert_eq!(qb_status("missingFiles"), "error");
    }

    #[test]
    fn qb_client_login_and_list_use_sid_cookie() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut reqs = Vec::new();
            for i in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                let resp = if i == 0 {
                    let body = "Ok.";
                    format!(
                        "HTTP/1.1 200 OK\r\nSet-Cookie: QBT_SID_8080=sid123; path=/\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if i == 1 {
                    let body = r#"[{"hash":"abc","name":"Movie","state":"stalledUP","size":1000,"amount_left":0,"dlspeed":0,"upspeed":50,"uploaded":500,"save_path":"/volume1/video/movies","added_on":1700000000,"completion_on":1700000100,"magnet_uri":"magnet:?xt=abc"}]"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if i == 2 {
                    let body = r#"[{"name":"Movie (2020)/movie.mkv","size":1000,"progress":1.0}]"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    let body = r#"[{"url":"http://tracker.example/announce","status":2,"num_seeds":5,"num_peers":7},{"url":"** [DHT] **","status":0}]"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                let _ = stream.write_all(resp.as_bytes());
                reqs.push(req);
            }
            reqs
        });
        let creds = QbCreds {
            enabled: true,
            url: format!("http://{}", addr),
            user: "admin".into(),
            pass: "pw".into(),
            insecure: false,
        };
        let mut c = QbClient::login(&creds).unwrap();
        let tasks = c.list().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].title, "Movie");
        assert_eq!(tasks[0].status, "seeding");
        assert_eq!(tasks[0].kind, "bt");
        assert_eq!(tasks[0].downloaded, 1000);
        assert_eq!(tasks[0].dest, "video/movies");
        assert_eq!(tasks[0].uploaded, 500);
        assert!((tasks[0].ratio - 0.5).abs() < 1e-9);
        assert!((tasks[0].popularity - 0.0).abs() < 1e-9);
        assert_eq!(tasks[0].files.len(), 1);
        assert_eq!(tasks[0].files[0].filename, "Movie (2020)/movie.mkv");
        assert_eq!(tasks[0].trackers.len(), 1);
        assert_eq!(tasks[0].trackers[0].status, "success");
        assert_eq!(tasks[0].trackers[0].seeds, 5);
        assert_eq!(tasks[0].trackers[0].peers, 7);
        let reqs = handle.join().unwrap();
        assert!(reqs[0].0.lines().next().unwrap().contains("/api/v2/auth/login"));
        assert!(reqs[1].0.to_ascii_lowercase().contains("cookie: qbt_sid_8080=sid123"));
        assert!(reqs[1].0.lines().next().unwrap().contains("/api/v2/torrents/info"));
        assert!(reqs[2].0.lines().next().unwrap().contains("/api/v2/torrents/files?hash=abc"));
        assert!(reqs[3].0.lines().next().unwrap().contains("/api/v2/torrents/trackers?hash=abc"));
    }

    #[test]
    fn probe_parse() {
        let raw = "##PS\n{\"Names\":\"homepage\",\"Image\":\"ghcr.io/gethomepage/homepage:latest\",\"Status\":\"Up 21 hours (healthy)\",\"State\":\"running\"}\n{\"Names\":\"old\",\"Image\":\"x\",\"Status\":\"Exited (0) 2 days ago\",\"State\":\"exited\"}\n##STATS\n{\"Name\":\"homepage\",\"CPUPerc\":\"0.06%\",\"MemUsage\":\"101.9MiB / 7.6GiB\",\"NetIO\":\"1kB / 2kB\"}\n##SMART\n##DEV /dev/sda\nDevice Model:     WDC WD40EFPX-68C6CN0\nUser Capacity:    4,000,787,030,016 bytes [4.00 TB]\nSMART overall-health self-assessment test result: PASSED\nID# ATTRIBUTE_NAME          FLAG     VALUE WORST THRESH TYPE      UPDATED  WHEN_FAILED RAW_VALUE\n  9 Power_On_Hours          0x0032   038   038   000    Old_age   Always       -       24083\n 12 Power_Cycle_Count       0x0032   100   100   000    Old_age   Always       -       47\n194 Temperature_Celsius     0x0022   115   100   000    Old_age   Always       -       35 (Min/Max 20/45)\n";
        let p = parse_probe(raw);
        assert_eq!(p.containers.len(), 2);
        assert_eq!(p.containers[0].name, "homepage");
        assert_eq!(p.containers[0].health, "healthy");
        assert_eq!(p.containers[0].cpu, "0.06%");
        assert_eq!(p.containers[0].mem, "101.9MiB");
        assert!(!p.containers[1].running);
        let d = &p.smart[0];
        assert_eq!(d.model, "WDC WD40EFPX-68C6CN0");
        assert_eq!(d.capacity, "4.00 TB");
        assert_eq!(d.health, "PASSED");
        assert_eq!(d.power_on, Some(24083));
        assert_eq!(d.cycles, Some(47));
        assert_eq!(d.temp, Some(35));
    }

    #[test]
    fn compose_and_stats_parse() {
        let raw = "##PS\n{\"ID\":\"abcdef123456789\",\"Names\":\"web\",\"Image\":\"nginx:latest\",\"Ports\":\"0.0.0.0:8080->80/tcp\",\"Status\":\"Up 2 hours\",\"State\":\"running\",\"Labels\":\"com.docker.compose.project=site,com.docker.compose.service=web,com.docker.compose.project.working_dir=/volume1/docker/site,com.docker.compose.project.config_files=/volume1/docker/site/a.yml,/volume1/docker/site/b.yml,maintainer=me\"}\n{\"ID\":\"1\",\"Names\":\"solo\",\"Image\":\"x\",\"Status\":\"Up\",\"State\":\"running\",\"Labels\":\"\"}\n##STATS\n{\"Name\":\"web\",\"CPUPerc\":\"12.50%\",\"MemUsage\":\"512MiB / 2GiB\",\"MemPerc\":\"25.00%\",\"NetIO\":\"1.5kB / 3MB\",\"BlockIO\":\"4kB / 0B\",\"PIDs\":\"7\"}\n";
        let p = parse_probe(raw);
        assert!(p.has_docker && !p.has_smart);
        let w = &p.containers.iter().find(|c| c.name == "web").unwrap();
        let cp = w.compose.as_ref().unwrap();
        assert_eq!(cp.project, "site");
        assert_eq!(cp.service, "web");
        assert_eq!(cp.workdir, "/volume1/docker/site");
        assert_eq!(cp.files, vec!["/volume1/docker/site/a.yml", "/volume1/docker/site/b.yml"]);
        assert_eq!(w.id, "abcdef123456");
        assert!((w.cpu_pct - 12.5).abs() < 1e-4);
        assert_eq!(w.mem, "512MiB");
        assert_eq!(w.mem_limit, "2GiB");
        assert_eq!(w.mem_b as u64, 512 * 1024 * 1024);
        assert_eq!(w.rx_b as u64, 1500);
        assert_eq!(w.tx_b as u64, 3_000_000);
        assert_eq!(w.pids, "7");
        assert!(p.containers.iter().find(|c| c.name == "solo").unwrap().compose.is_none());
        // building the update command and rejecting dangerous input
        let sc = update_script("web", cp).unwrap();
        assert!(sc.contains("-f \"/volume1/docker/site/a.yml\" -f \"/volume1/docker/site/b.yml\""));
        assert!(sc.contains("{{.Image}}") && !sc.contains("{{{{"));
        assert!(!sc.contains('\''), "no apostrophe allowed because of sh -c '…'");
        let mut bad = cp.clone();
        bad.workdir = "/x; rm -rf /".into();
        assert!(update_script("web", &bad).is_err());
        assert!(safe_cname("my-app_1.2") && !safe_cname("a b") && !safe_cname("-x") && !safe_cname("a;b"));
    }

    fn frame(ctx: &egui::Context, size: egui::Vec2, ptr: Option<egui::Pos2>, add: &mut dyn FnMut(&egui::Context)) -> egui::FullOutput {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)),
            ..Default::default()
        };
        if let Some(p) = ptr {
            input.events.push(egui::Event::PointerMoved(p));
        }
        if ctx.data(|d| d.get_temp::<bool>(Id::new("test_init"))).is_none() {
            setup_fonts(ctx);
            apply_theme(ctx, &Pal::new(true), true);
            ctx.data_mut(|d| d.insert_temp(Id::new("test_init"), true));
        }
        ctx.run(input, |ctx| add(ctx))
    }

    fn rect_shapes(out: &egui::FullOutput) -> Vec<Rect> {
        out.shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                Shape::Rect(r) => Some(r.rect),
                _ => None,
            })
            .collect()
    }

    fn demo_metrics() -> Metrics {
        let mut m = Metrics::default();
        let wall = chrono::Local::now();
        for i in 0..60u64 {
            let t = Instant::now() - Duration::from_secs(i * 10);
            for (k, v) in [("a", (i % 7) as f32 * 10.0), ("b", (i % 5) as f32 * 4.0)] {
                m.map.entry(k.to_string()).or_default().push_front(Pt { t, wall, v });
            }
        }
        m
    }

    /// Returns the center of the chart's plot area and the tooltip (if any)
    fn hover_chart(size: egui::Vec2, at: impl Fn(Rect) -> egui::Pos2) -> (Rect, Option<Rect>) {
        let ctx = egui::Context::default();
        let p = Pal::new(true);
        let m = demo_metrics();
        let ch = Chart::new("Teszt", vec![cs("A", "a", pal_color(0)), cs("B", "b", pal_color(1))], f_pct).max(100.0);
        let plot_rect = std::cell::Cell::new(Rect::NOTHING);
        let mut ui_fn = |ctx: &egui::Context| {
            egui::CentralPanel::default().show(ctx, |ui| {
                chart(ui, &p, &m, 900.0, &ch);
                plot_rect.set(ui.min_rect());
            });
        };
        let _ = frame(&ctx, size, None, &mut ui_fn);
        let pr = plot_rect.get();
        // the chart's plot area is inside the card, below the header
        let target = at(pr);
        let _ = frame(&ctx, size, Some(target), &mut ui_fn);
        let out = frame(&ctx, size, Some(target), &mut ui_fn);
        // the tooltip is a filled rect starting at the (14,16) offset
        let tip = rect_shapes(&out).into_iter().find(|r| {
            let dx = r.min.x - target.x;
            let dy = r.min.y - target.y;
            (dx - 14.0).abs() < 1.0 && (dy - 16.0).abs() < 1.0 || (r.max.x - (target.x - 14.0)).abs() < 1.0
        });
        (pr, tip)
    }

    #[test]
    fn tooltip_is_next_to_the_mouse() {
        let size = vec2(1000.0, 680.0);
        let (pr, tip) = hover_chart(size, |r| pos2(r.center().x, r.top() + 80.0));
        let tip = tip.expect("no tooltip next to the mouse");
        assert!(tip.min.x > pr.center().x && tip.min.x < pr.center().x + 20.0, "tooltip: {:?}", tip);
    }

    #[test]
    fn tooltip_flips_at_the_right_edge() {
        let size = vec2(1000.0, 680.0);
        let (_pr, tip) = hover_chart(size, |r| pos2(r.right() - 26.0, r.top() + 80.0));
        let tip = tip.expect("no tooltip at the right edge");
        assert!(tip.max.x <= 1000.0 - 4.0 + 0.5, "overflows the screen: {:?}", tip);
    }

    #[test]
    fn delete_dialog_is_a_small_card() {
        let p = Pal::new(true);
        let measure = |fixed: bool| -> f32 {
            let ctx = egui::Context::default();
            let size = vec2(1000.0, 680.0);
            let mut f = |ctx: &egui::Context| {
                modal(ctx, &p, true, "t", |ui| {
                    ui.label("Törlöd a letöltést?");
                    ui.add_space(12.0);
                    let row = |ui: &mut Ui| {
                        button(ui, &p, "Törlés", Variant::Destructive, true, false);
                        button(ui, &p, "Mégse", Variant::Outline, true, false);
                    };
                    if fixed {
                        ui.allocate_ui_with_layout(vec2(ui.available_width(), 34.0), Layout::right_to_left(Align::Center), row);
                    } else {
                        ui.with_layout(Layout::right_to_left(Align::Center), row);
                    }
                });
            };
            let _ = frame(&ctx, size, None, &mut f);
            let _ = frame(&ctx, size, None, &mut f);
            ctx.memory(|m| m.area_rect(Id::new(("t", "dialog")))).map_or(0.0, |r| r.height())
        };
        let (old, new) = (measure(false), measure(true));
        println!("popup height: old {} px, new {} px", old, new);
        assert!(new < 150.0, "the new popup is too tall: {}", new);
        assert!(old > 300.0, "could not reproduce the bug: {}", old);
    }

    #[test]
    fn selection_presets_toggle_on_second_click() {
        let mut sel = HashSet::new();
        let finished = vec!["b".to_string()];
        let unfinished = vec!["a".to_string()];
        let all = vec!["a".to_string(), "b".to_string()];
        toggle_selection_preset(&mut sel, &finished);
        assert!(selection_matches(&sel, &finished));
        assert!(!selection_matches(&sel, &all));
        toggle_selection_preset(&mut sel, &finished);
        assert!(sel.is_empty(), "second click on the active preset must clear the selection");
        toggle_selection_preset(&mut sel, &finished);
        toggle_selection_preset(&mut sel, &unfinished);
        assert!(selection_matches(&sel, &unfinished));
        toggle_selection_preset(&mut sel, &all);
        assert!(selection_matches(&sel, &all));
        toggle_selection_preset(&mut sel, &all);
        assert!(sel.is_empty());
        toggle_selection_preset(&mut sel, &[]);
        assert!(sel.is_empty());
    }

    #[test]
    fn auto_seed_only_after_active_download_transition() {
        let task = |id: &str, status: &str, kind: &str| Task {
            id: id.into(),
            title: id.into(),
            status: status.into(),
            size: 100,
            downloaded: 100,
            speed_down: 0,
            speed_up: 0,
            dest: String::new(),
            kind: kind.into(),
            uri: String::new(),
            username: String::new(),
            create_time: 0,
            completed_time: 0,
            eta: -1,
            uploaded: 0,
            ratio: 0.0,
            popularity: 0.0,
            files: vec![],
            trackers: vec![],
            error_detail: String::new(),
        };
        let attempts = HashSet::new();
        let prev: HashMap<String, String> = [
            ("a", "downloading"),
            ("b", "seeding"),
            ("c", "error"),
            ("d", "downloading"),
            ("q", "waiting"),
        ]
        .into_iter()
        .map(|(id, st)| (id.to_string(), st.to_string()))
        .collect();
        let tasks = vec![
            task("a", "finished", "bt"),
            task("b", "finished", "bt"),
            task("c", "finished", "bt"),
            task("d", "finished", "http"),
            task("q", "finished", "bt"),
            task("new", "finished", "bt"),
        ];
        assert_eq!(
            auto_seed_targets(&tasks, &prev, &attempts),
            vec!["a".to_string(), "q".to_string()]
        );
        let mut attempted = attempts;
        attempted.insert("a".into());
        attempted.insert("q".into());
        assert!(auto_seed_targets(&tasks, &prev, &attempted).is_empty());
    }

    #[test]
    fn task_series_key_matches_metrics_contract() {
        assert_eq!(task_series_key(TaskSource::DownloadStation, "dbid_1", "down"), "t:ds:dbid_1:down");
        assert_eq!(task_series_key(TaskSource::QBittorrent, "abc", "up"), "t:qb:abc:up");
    }

    #[test]
    fn task_progress_summary_hides_remaining_when_done() {
        let t = Task {
            id: "x".into(),
            title: "x".into(),
            status: "downloading".into(),
            size: 4 * 1024 * 1024 * 1024,
            downloaded: 1288490188,
            speed_down: 0,
            speed_up: 0,
            dest: String::new(),
            kind: "bt".into(),
            uri: String::new(),
            username: String::new(),
            create_time: 0,
            completed_time: 0,
            eta: -1,
            uploaded: 512 * 1024 * 1024,
            ratio: 0.42,
            popularity: 0.8,
            files: vec![],
            trackers: vec![],
            error_detail: String::new(),
        };
        let active = task_progress_summary(&t, false);
        assert!(active.contains('/'), "progress summary: {}", active);
        assert!(active.contains("hátra") || active.contains("left"), "progress summary: {}", active);
        assert!(active.contains("1.2 GB") && active.contains("4.0 GB"), "progress summary: {}", active);
        let done = task_progress_summary(&t, true);
        assert_eq!(done, "4.0 GB");
        assert!(!done.contains("hátra") && !done.contains("left"));
        let stats: String = task_stat_parts(&t).into_iter().map(|(_, s)| s).collect::<Vec<_>>().join(" · ");
        assert!(stats.contains("0.42"));
        assert!(stats.contains("0.80"));
        assert!(stats.contains("512.0 MB"));
        // Uploaded is paired with the downloaded size on the collapsed row.
        assert!(stats.contains("1.2 GB"), "downloaded size missing: {}", stats);
        assert!(stats.contains("Feltöltve:") || stats.contains("Uploaded:"), "uploaded label missing: {}", stats);
        let mut fresh = t.clone();
        fresh.popularity = 0.0;
        assert!(task_stat_parts(&fresh).iter().all(|(k, _)| *k != TaskStatKind::Popularity));
        assert!(!stats.contains("(>1)"));
        let mut good = t.clone();
        good.ratio = 1.5;
        let good_stats: String = task_stat_parts(&good).into_iter().map(|(_, s)| s).collect::<Vec<_>>().join(" · ");
        assert!(good_stats.contains("1.50 (>1)"), "ratio indicator missing: {}", good_stats);
        assert!(ratio_filter_matches(&t, false));
        assert!(!ratio_filter_matches(&t, true));
        assert!(ratio_filter_matches(&good, true));
    }

    #[test]
    fn tracker_blacklist_and_search_match_trackers() {
        assert_eq!(
            normalize_tracker_blacklist(&[
                " Estone ".into(),
                "opentor".into(),
                "estone".into(),
                "".into(),
                "Ncore".into()
            ]),
            vec!["Estone".to_string(), "opentor".to_string(), "Ncore".to_string()]
        );
        let mut bl: Vec<String> = Vec::new();
        set_tracker_hidden(&mut bl, "Estone", true);
        set_tracker_hidden(&mut bl, "estone", true);
        assert_eq!(bl, vec!["Estone".to_string()]);
        assert!(tracker_is_blacklisted("Estone", &bl));
        assert!(tracker_is_blacklisted("ESTONE", &bl));
        assert!(!tracker_is_blacklisted("Opentor", &bl));
        set_tracker_hidden(&mut bl, "ESTONE", false);
        assert!(bl.is_empty());
        assert!(!tracker_is_blacklisted("Estone", &bl));
        let mut t = Task {
            id: "s".into(),
            title: "Film.2024.1080p".into(),
            status: "finished".into(),
            size: 0,
            downloaded: 0,
            speed_down: 0,
            speed_up: 0,
            dest: "video".into(),
            kind: "bt".into(),
            uri: String::new(),
            username: String::new(),
            create_time: 0,
            completed_time: 0,
            eta: -1,
            uploaded: 0,
            ratio: 0.0,
            popularity: 0.0,
            files: vec![],
            trackers: vec![TaskTracker {
                url: "http://tracker.estone.hu:2710/announce".into(),
                status: "ok".into(),
                seeds: 0,
                peers: 0,
            }],
            error_detail: String::new(),
        };
        assert!(task_matches_search(&t, "estone"));
        assert!(task_matches_search(&t, "ESTONE"));
        assert!(task_matches_search(&t, "film"));
        assert!(task_matches_search(&t, "video"));
        assert!(!task_matches_search(&t, "huntorrent"));
        t.trackers.clear();
        assert!(!task_matches_search(&t, "estone"));
    }

    #[test]
    fn mixed_selection_batch_targets_and_hidden_only_filter() {
        let mk = |id: &str, status: &str, tracker: &str| Task {
            id: id.into(),
            title: id.into(),
            status: status.into(),
            size: 0,
            downloaded: 0,
            speed_down: 0,
            speed_up: 0,
            dest: String::new(),
            kind: "bt".into(),
            uri: String::new(),
            username: String::new(),
            create_time: 0,
            completed_time: 0,
            eta: -1,
            uploaded: 0,
            ratio: 0.0,
            popularity: 0.0,
            files: vec![],
            trackers: if tracker.is_empty() {
                vec![]
            } else {
                vec![TaskTracker { url: tracker.into(), status: "ok".into(), seeds: 0, peers: 0 }]
            },
            error_detail: String::new(),
        };
        let tasks = vec![
            mk("seeding", "seeding", "http://tracker.estone.hu/announce"),
            mk("finished", "finished", "http://tracker.opentor.org/announce"),
            mk("paused", "paused", ""),
            mk("downloading", "downloading", ""),
            mk("error", "error", ""),
        ];
        let selected: Vec<&Task> = tasks.iter().collect();
        let pause = eligible_ids(&selected, |t| can_pause(&t.status));
        assert_eq!(pause, vec!["seeding".to_string(), "downloading".to_string()]);
        let resume = eligible_ids(&selected, |t| can_resume(&t.status) || can_seed(t));
        assert_eq!(resume, vec!["finished".to_string(), "paused".to_string()]);
        let blacklist = vec!["estone".to_string()];
        assert!(hidden_tracker_filter_matches(&tasks[0], &blacklist, true));
        assert!(hidden_tracker_filter_matches(&tasks[1], &blacklist, false));
        assert!(!hidden_tracker_filter_matches(&tasks[1], &blacklist, true));
        assert!(!hidden_tracker_filter_matches(&tasks[2], &blacklist, true));
        assert!(tracker_choice_matches(&tasks[0], &TrackerChoice::All, &blacklist));
        assert!(tracker_choice_matches(&tasks[0], &TrackerChoice::Hidden, &blacklist));
        assert!(!tracker_choice_matches(&tasks[0], &TrackerChoice::Allowed, &blacklist));
        assert!(!tracker_choice_matches(&tasks[1], &TrackerChoice::Hidden, &blacklist));
        assert!(tracker_choice_matches(&tasks[1], &TrackerChoice::Allowed, &blacklist));
        assert!(!tracker_choice_matches(&tasks[2], &TrackerChoice::Allowed, &blacklist));
        // A task with both a hidden and an allowed tracker matches both modes.
        let mut mixed = mk("mixed", "seeding", "http://tracker.estone.hu/announce");
        mixed.trackers.push(TaskTracker {
            url: "http://tracker.opentor.org/announce".into(),
            status: "ok".into(),
            seeds: 0,
            peers: 0,
        });
        assert!(tracker_choice_matches(&mixed, &TrackerChoice::Hidden, &blacklist));
        assert!(tracker_choice_matches(&mixed, &TrackerChoice::Allowed, &blacklist));
        assert!(tracker_choice_matches(&mixed, &TrackerChoice::Tag("Opentor".into()), &blacklist));
        assert!(tracker_choice_matches(&mixed, &TrackerChoice::Tag("Estone".into()), &blacklist));
    }

    #[test]
    fn tracker_display_name_and_filter() {
        assert_eq!(tracker_display_name("http://tracker.huntorrent.net:8880/announce"), "HunTorrent");
        assert_eq!(tracker_display_name("udp://tracker.opentrackr.org:1337"), "OpenTrackr");
        assert_eq!(tracker_display_name("http://tracker.example.org:8080/announce"), "Example");
        assert_eq!(tracker_display_name("udp://bt.example.co.uk:6969/announce"), "Example");
        assert_eq!(tracker_display_name("udp://tracker.torrent.eu.org:451/announce"), "Torrent");
        assert_eq!(tracker_display_name("http://tracker.example.pp.ua/announce"), "Example");
        assert_eq!(tracker_display_name("https://192.0.2.10:443/announce"), "192.0.2.10");
        assert_eq!(tracker_display_name(""), "");
        let mut task = Task {
            id: "t".into(),
            title: "x".into(),
            status: "finished".into(),
            size: 0,
            downloaded: 0,
            speed_down: 0,
            speed_up: 0,
            dest: String::new(),
            kind: "bt".into(),
            uri: String::new(),
            username: String::new(),
            create_time: 0,
            completed_time: 0,
            eta: -1,
            uploaded: 0,
            ratio: 0.0,
            popularity: 0.0,
            files: vec![],
            trackers: vec![
                TaskTracker { url: "http://tracker.huntorrent.net:8880/announce".into(), status: "ok".into(), seeds: 0, peers: 0 },
                TaskTracker { url: "http://tracker.huntorrent.net:8880/announce2".into(), status: "ok".into(), seeds: 0, peers: 0 },
                TaskTracker { url: "udp://tracker.opentrackr.org:1337".into(), status: "ok".into(), seeds: 0, peers: 0 },
            ],
            error_detail: String::new(),
        };
        assert_eq!(task_tracker_tags(&task), vec!["HunTorrent".to_string(), "OpenTrackr".to_string()]);
        assert!(tracker_filter_matches(&task, None));
        assert!(tracker_filter_matches(&task, Some("HunTorrent")));
        assert!(!tracker_filter_matches(&task, Some("Other")));
        task.trackers.clear();
        assert!(!tracker_filter_matches(&task, Some("HunTorrent")));
    }

    #[test]
    fn full_ui_frame_does_not_panic() {
        // Container row and details rendering with empty/filled data
        let ctx = egui::Context::default();
        let p = Pal::new(false);
        let m = demo_metrics();
        let c = ContainerInfo {
            name: "web".into(),
            running: true,
            has_stats: true,
            cpu: "1.00%".into(),
            mem: "1MiB".into(),
            mem_limit: "2GiB".into(),
            mem_pct: "0.1%".into(),
            health: "healthy".into(),
            compose: Some(Compose::default()),
            rx_rate: Some(10.0),
            tx_rate: Some(20.0),
            ..Default::default()
        };
        let mut f = |ctx: &egui::Context| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = container_row(ui, &p, &c, true, false);
                container_detail(ui, &p, &m, 900.0, &c);
                chart_grid(ui, &p, &m, 300.0, "test", vec![
                    Chart::new("S", vec![cs("a", "a", pal_color(0)), cs("b", "b", pal_color(1))], f_bytes).stacked(),
                    Chart::new("Üres", vec![cs("x", "nincs", pal_color(2))], f_rate),
                ]);
            });
        };
        for _ in 0..3 {
            let _ = frame(&ctx, vec2(1000.0, 800.0), Some(pos2(300.0, 300.0)), &mut f);
        }
    }
}
