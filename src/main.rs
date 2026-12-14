//! Sublime Notes: a notes app that is never "unsaved". Every edit goes to SQLite as you type,
//! so closing and reopening shows everything exactly as it was. It lives in the tray and has
//! global hotkeys to show it and to clip the selection from any other app into a note.
//!
//! The UI is one web page (index.html, embedded) in a WebView2 window (WKWebView on macOS),
//! served from a custom protocol. The page asks for everything over IPC; this side owns the database, the window,
//! the tray icon and the hotkeys, all on the event-loop thread.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod capture;
mod db;
mod theme;

use db::Db;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Theme, Window, WindowBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wry::http::{header, Response};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};

/// Where the custom protocol "sn" lives: WebView2 maps it to http://sn.localhost/, WKWebView
/// serves it as is.
#[cfg(windows)]
const URL: &str = "http://sn.localhost/";
#[cfg(not(windows))]
const URL: &str = "sn://localhost/";
const INDEX: &str = include_str!("index.html");
/// How long Quit waits for the page to say its last edits are saved.
const QUIT_GRACE: Duration = Duration::from_millis(1500);
/// Window moves and resizes are written to settings.json this long after they stop.
const GEOMETRY_DEBOUNCE: Duration = Duration::from_secs(1);
/// The tray menu's (and the page's) name for the autostart toggle.
#[cfg(windows)]
const AUTOSTART_LABEL: &str = "Start with Windows";
#[cfg(not(windows))]
const AUTOSTART_LABEL: &str = "Open at login";
/// Keys the page may change with set_setting. Hotkeys are edited by hand in settings.json.
const PAGE_SETTINGS: [&str; 6] = ["font_size", "font_family", "word_wrap", "sidebar_width", "theme", "editor_font"];

/// Checks a set_setting from the page: only PAGE_SETTINGS, each with the right kind of value.
fn check_page_setting(key: &str, value: &Value) -> Result<(), String> {
    if !PAGE_SETTINGS.contains(&key) {
        return Err(format!("{key} can't be changed from the app; edit settings.json"));
    }
    let ok = match key {
        "font_size" | "sidebar_width" => value.is_number(),
        "font_family" => value.is_string(),
        "word_wrap" => value.is_boolean(),
        "theme" => value.as_str().is_some_and(|v| theme::THEMES.contains(&v)),
        "editor_font" => value.as_str().is_some_and(|v| theme::EDITOR_FONTS.contains(&v)),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("bad value for {key}: {value}"))
    }
}

// ---- data dir, log, fatal errors ----

#[cfg(windows)]
fn data_dir() -> PathBuf {
    std::env::var_os("APPDATA").map_or_else(|| PathBuf::from("."), |d| PathBuf::from(d).join("sublime-notes"))
}

#[cfg(target_os = "macos")]
fn data_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from("."),
        |h| PathBuf::from(h).join("Library/Application Support/sublime-notes"),
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map_or_else(|| PathBuf::from("."), |d| d.join("sublime-notes"))
}

static LOG: OnceLock<PathBuf> = OnceLock::new();

/// Appends a timestamped line to log.txt: release builds have no console to print to.
fn log(msg: &str) {
    let (y, mo, d, h, mi, s) = db::civil(db::now_ms());
    let line = format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}Z {msg}\n");
    if cfg!(debug_assertions) {
        eprint!("{line}");
    }
    if let Some(p) = LOG.get() {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Startup can't continue: say why in a message box (the only UI there is yet), then exit.
fn fail(msg: &str) -> ! {
    log(&format!("fatal: {msg}"));
    eprintln!("{msg}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (text, caption) = (wide(msg), wide("Sublime Notes"));
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_ICONERROR) };
    }
    #[cfg(target_os = "macos")]
    {
        let quoted = format!("\"{}\"", msg.replace('\\', "\\\\").replace('"', "\\\""));
        let _ = std::process::Command::new("osascript")
            .args(["-e", &format!("display alert \"Sublime Notes\" message {quoted} as critical")])
            .status();
    }
    std::process::exit(1);
}

// ---- single instance ----

/// One copy runs at a time: a second launch (Start menu, autostart racing a manual start)
/// signals a named event that the first copy waits on, which shows its window, and exits.
#[cfg(windows)]
mod single_instance {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, WAIT_OBJECT_0};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, OpenMutexW, SetEvent, WaitForSingleObject, INFINITE, SYNCHRONIZATION_SYNCHRONIZE,
    };

    const INSTANCE: &str = "Local\\SublimeNotes.Instance";
    const QUIT: &str = "Local\\SublimeNotes.Quit";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// The show event if this is the first instance; None if another one was told to show.
    /// The event is created (or opened) before the mutex is checked, so it always exists by
    /// the time a second instance signals it.
    pub fn claim() -> Option<usize> {
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, wide("Local\\SublimeNotes.Show").as_ptr());
            // the mutex handle is never closed: it marks this process as the instance
            CreateMutexW(std::ptr::null(), 0, wide(INSTANCE).as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS {
                if !event.is_null() {
                    SetEvent(event);
                }
                return None;
            }
            Some(event as usize)
        }
    }

    /// The quit event the running copy waits on (see `quit_running`).
    pub fn quit_event() -> usize {
        unsafe { CreateEventW(std::ptr::null(), 0, 0, wide(QUIT).as_ptr()) as usize }
    }

    fn running() -> bool {
        let h = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(INSTANCE).as_ptr()) };
        if h.is_null() {
            return false;
        }
        unsafe { CloseHandle(h) };
        true
    }

    /// `--quit`, for the installer and uninstaller: ask the running copy to quit the way the
    /// tray's Quit does (the page saves first), then wait up to `wait` for it to be gone.
    /// True if no copy is running any more.
    pub fn quit_running(wait: std::time::Duration) -> bool {
        if !running() {
            return true;
        }
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, wide(QUIT).as_ptr());
            if !event.is_null() {
                SetEvent(event);
                CloseHandle(event);
            }
        }
        let until = std::time::Instant::now() + wait;
        while std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !running() {
                return true;
            }
        }
        false
    }

    pub fn listen(event: usize, on_signal: impl Fn() + Send + 'static) {
        if event == 0 {
            return;
        }
        std::thread::spawn(move || {
            while unsafe { WaitForSingleObject(event as _, INFINITE) } == WAIT_OBJECT_0 {
                on_signal();
            }
        });
    }
}

// ---- window messages tao doesn't report ----

/// tao says nothing about logoff/shutdown, and its Focused events are useless here: WebView2
/// takes the keyboard focus from the top-level window right after every activation. So we
/// subclass the window to see WM_ACTIVATE and WM_QUERYENDSESSION ourselves.
#[cfg(windows)]
mod winmsg {
    use super::UserEvent;
    use std::cell::Cell;
    use std::time::{Duration, Instant};
    use tao::event_loop::EventLoopProxy;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{WA_INACTIVE, WM_ACTIVATE, WM_QUERYENDSESSION};

    thread_local! {
        static DEACTIVATED: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize) -> LRESULT {
        match msg {
            WM_ACTIVATE if (wp & 0xffff) as u32 == WA_INACTIVE => DEACTIVATED.with(|d| d.set(Some(Instant::now()))),
            // answered yes at once; the flush runs in the loop before WM_ENDSESSION ends us
            WM_QUERYENDSESSION => {
                let _ = (*(data as *const EventLoopProxy<UserEvent>)).send_event(UserEvent::EndSession);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }

    pub fn install(hwnd: isize, proxy: EventLoopProxy<UserEvent>) {
        // the proxy lives as long as the window, which is as long as the process
        let data = Box::into_raw(Box::new(proxy)) as usize;
        unsafe { SetWindowSubclass(hwnd as HWND, Some(proc), 0x5355, data) };
    }

    /// The window stopped being the active one less than `d` ago.
    pub fn deactivated_within(d: Duration) -> bool {
        DEACTIVATED.with(|x| x.get()).is_some_and(|t| t.elapsed() < d)
    }
}

/// macOS: the app menu, and showing/hiding the app as a whole. Without a main menu holding
/// the standard Edit items, Cmd+C/V/X/A do nothing in a WKWebView: AppKit routes them through
/// the menu. Quit is our own item, not AppKit's, so it saves first like the tray's Quit.
#[cfg(target_os = "macos")]
mod mac {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use tray_icon::menu::accelerator::{Accelerator, Code, Modifiers};
    use tray_icon::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu};

    pub fn app_menu() -> Option<Menu> {
        let about = AboutMetadata { version: Some(env!("CARGO_PKG_VERSION").into()), ..Default::default() };
        let quit = MenuItem::with_id(
            "quit",
            "Quit Sublime Notes",
            true,
            Some(Accelerator::new(Modifiers::META, Code::KeyQ)),
        );
        let app = Submenu::with_items(
            "Sublime Notes",
            true,
            &[
                &PredefinedMenuItem::about(None, Some(about)),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::services(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::show_all(None),
                &PredefinedMenuItem::separator(),
                &quit,
            ],
        )
        .ok()?;
        // the page handles Cmd+Z itself (per-note undo); the menu's Undo reaches it as a
        // historyUndo beforeinput, which the page also takes
        let edit = Submenu::with_items(
            "Edit",
            true,
            &[
                &PredefinedMenuItem::undo(None),
                &PredefinedMenuItem::redo(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::cut(None),
                &PredefinedMenuItem::copy(None),
                &PredefinedMenuItem::paste(None),
                &PredefinedMenuItem::select_all(None),
            ],
        )
        .ok()?;
        let window = Submenu::with_items(
            "Window",
            true,
            &[&PredefinedMenuItem::minimize(None), &PredefinedMenuItem::fullscreen(None)],
        )
        .ok()?;
        let menu = Menu::with_items(&[&app, &edit, &window]).ok()?;
        menu.init_for_nsapp();
        window.set_as_windows_menu_for_nsapp();
        Some(menu)
    }

    /// Hiding the window alone would leave the app active with nothing on screen: hide the
    /// app, so the app that was in front before comes back.
    pub fn hide_app() {
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).hide(None);
        }
    }

    /// Undo `hide_app` (or Cmd+H) and come to the front: a hidden app's windows don't count
    /// as visible, and tao only activates the app for a visible window.
    pub fn activate_app() {
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            app.unhide(None);
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
    }

    /// The menu bar icon, from the PNG the Windows icon is drawn from.
    pub fn tray_icon() -> Result<tray_icon::Icon, String> {
        let png = include_bytes!("../assets/icon.png");
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png[..])).read_info().map_err(|e| e.to_string())?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or("icon too big")?];
        let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return Err(format!("icon.png is {:?} {:?}, not 8-bit RGBA", info.color_type, info.bit_depth));
        }
        buf.truncate(info.buffer_size());
        tray_icon::Icon::from_rgba(buf, info.width, info.height).map_err(|e| e.to_string())
    }
}

#[cfg(not(windows))]
mod winmsg {
    pub fn deactivated_within(_: std::time::Duration) -> bool {
        false
    }
}

// ---- settings ----

struct Settings {
    path: PathBuf,
    value: Value,
    /// settings.json exists but isn't a JSON object: the first save keeps a copy of it
    unreadable: bool,
}

impl Settings {
    /// settings.json with any missing keys filled in from the defaults. Keys this build
    /// doesn't know are kept, so a newer version's settings survive a downgrade.
    fn load(path: PathBuf) -> Settings {
        let defaults = json!({
            "hotkey_toggle": "Ctrl+Alt+N",
            "hotkey_capture_new": "Ctrl+Alt+C",
            "hotkey_capture_append": "Ctrl+Alt+A",
            "show_on_capture_new": true,
            "show_on_capture_append": false,
            "font_size": 15,
            "font_family": "Consolas, 'Cascadia Mono', 'SF Mono', Menlo, monospace",
            "word_wrap": true,
            "theme": theme::DEFAULT_THEME,
            "editor_font": "mono",
        });
        let mut value = match fs::read(&path) {
            Ok(b) => serde_json::from_slice::<Value>(&b).ok().filter(Value::is_object).unwrap_or_else(|| {
                log("settings.json isn't a JSON object: using defaults (the file is left alone)");
                json!({})
            }),
            Err(_) => json!({}),
        };
        let unreadable = path.exists() && value.as_object().is_some_and(|m| m.is_empty());
        let mut changed = false;
        if let (Some(map), Some(defs)) = (value.as_object_mut(), defaults.as_object()) {
            for (k, v) in defs {
                if !map.contains_key(k) {
                    map.insert(k.clone(), v.clone());
                    changed = true;
                }
            }
        }
        let mut s = Settings { path, value, unreadable };
        // never overwrite a file we couldn't parse: the user may be mid-edit with a typo
        if changed && !unreadable {
            s.save();
        }
        s
    }

    fn save(&mut self) {
        if self.unreadable {
            // the user's hand edits (hotkeys, unknown keys) are in the file we couldn't read:
            // set it aside before writing the defaults over it, or don't write at all
            let bak = self.path.with_extension("json.bak");
            if let Err(e) = fs::copy(&self.path, &bak) {
                return log(&format!("settings.json is unreadable and can't be backed up ({e}): not saving settings"));
            }
            log(&format!("settings.json was unreadable: kept it as {}", bak.display()));
            self.unreadable = false;
        }
        let text = serde_json::to_string_pretty(&self.value).unwrap_or_default();
        if let Err(e) = fs::write(&self.path, text + "\n") {
            log(&format!("can't write {}: {e}", self.path.display()));
        }
    }

    fn str(&self, key: &str) -> &str {
        self.value[key].as_str().unwrap_or("")
    }

    fn bool(&self, key: &str) -> bool {
        self.value[key].as_bool().unwrap_or(false)
    }

    /// The theme in use: "system" (and a hand-edited name this build doesn't know) resolved.
    fn theme(&self) -> &'static str {
        theme::resolve(self.str("theme"), theme::os_prefers_light())
    }

    /// The title bar's theme: None lets Windows pick, which keeps "system" following it.
    fn window_theme(&self) -> Option<Theme> {
        if self.str("theme") == "system" {
            return None;
        }
        Some(if theme::is_dark(self.theme()) { Theme::Dark } else { Theme::Light })
    }
}

/// The window's last normal (not maximized or minimized) rectangle, in physical pixels.
#[derive(Clone, Copy)]
struct Geom {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

impl Geom {
    fn from_settings(v: &Value) -> Option<(Geom, bool)> {
        let n = |k: &str| v[k].as_f64();
        let g = Geom { x: n("x")? as i32, y: n("y")? as i32, w: n("w")? as u32, h: n("h")? as u32 };
        (g.w >= 200 && g.h >= 150).then_some((g, v["maximized"].as_bool().unwrap_or(false)))
    }

    /// At least a corner's worth of the window is on some monitor: a saved position from a
    /// since-unplugged screen would otherwise open the window where nobody can see it.
    fn visible_on(&self, monitors: impl Iterator<Item = tao::monitor::MonitorHandle>) -> bool {
        monitors.into_iter().any(|m| {
            let (p, s) = (m.position(), m.size());
            let ox = (self.x + self.w as i32).min(p.x + s.width as i32) - self.x.max(p.x);
            let oy = (self.y + self.h as i32).min(p.y + s.height as i32) - self.y.max(p.y);
            ox >= 100 && oy >= 50
        })
    }
}

// ---- events ----

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Toggle,
    CaptureNew,
    CaptureAppend,
}

/// What other threads and the crates' callbacks hand to the event loop, which owns
/// everything else.
enum UserEvent {
    Ipc(String),
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Hotkey(GlobalHotKeyEvent),
    /// a second instance was launched (macOS doesn't need this: the Dock reopens the app)
    #[cfg_attr(not(windows), allow(dead_code))]
    Show,
    /// `sublime-notes --quit` (the installer) asked this copy to quit
    #[cfg_attr(not(windows), allow(dead_code))]
    Quit,
    /// a capture finished: the mode and the selected text, if any
    Captured(Action, Option<String>),
    /// Windows is logging off or shutting down
    #[cfg_attr(not(windows), allow(dead_code))]
    EndSession,
}

struct App {
    window: Window,
    webview: WebView,
    _context: WebContext,
    db: Db,
    settings: Settings,
    data: PathBuf,
    proxy: EventLoopProxy<UserEvent>,
    /// the page has had its init reply; pushes before then are queued, in order
    page_ready: bool,
    queued: Vec<String>,
    tray: Option<TrayIcon>,
    autostart_item: Option<CheckMenuItem>,
    /// macOS: the menu bar's app menu, kept alive for as long as it's installed
    #[cfg(target_os = "macos")]
    _app_menu: Option<Menu>,
    _hotkeys: Option<GlobalHotKeyManager>,
    actions: HashMap<u32, Action>,
    capturing: Arc<AtomicBool>,
    geom: Option<Geom>,
    geom_save_at: Option<Instant>,
    quit_at: Option<Instant>,
    /// a Quit already stopped once over unsaved notes: the next one exits regardless
    quit_warned: bool,
    exit: bool,
    /// startup problems (hotkeys) for a window that started hidden: shown when it first opens
    notices: Vec<String>,
}

/// `name(arg)` guarded so a page that hasn't defined `name` yet doesn't throw.
fn call(name: &str, arg: &Value) -> String {
    format!("window.{name}&&{name}({arg})")
}

impl App {
    fn js(&self, s: &str) {
        let _ = self.webview.evaluate_script(s);
    }

    fn push(&mut self, s: String) {
        if self.page_ready {
            self.js(&s);
        } else {
            self.queued.push(s);
        }
    }

    fn toast(&mut self, text: &str) {
        self.push(call("snToast", &json!(text)));
    }

    // ---- window ----

    /// Title bar and the colour behind the page, to match the theme (on a change, or when
    /// Windows switches light/dark under "system").
    fn apply_theme(&self) {
        self.window.set_theme(self.settings.window_theme());
        let bg = theme::background(self.settings.theme());
        self.window.set_background_color(Some(bg));
        let _ = self.webview.set_background_color(bg);
    }

    fn show(&mut self) {
        #[cfg(target_os = "macos")]
        mac::activate_app();
        self.window.set_visible(true);
        if self.window.is_minimized() {
            self.window.set_minimized(false);
        }
        self.window.set_focus();
        // the hotkey gave us the right to take the foreground; this makes sure we use it
        #[cfg(windows)]
        {
            use tao::platform::windows::WindowExtWindows;
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(self.window.hwnd() as _) };
        }
        let _ = self.webview.focus();
        self.push("window.snShown&&snShown()".into());
        if !self.notices.is_empty() {
            let text = std::mem::take(&mut self.notices).join(" · ");
            self.toast(&text);
        }
    }

    fn hide(&mut self) {
        if self.page_ready {
            self.js("window.snFlush&&snFlush()");
        }
        self.save_geometry();
        self.window.set_visible(false);
        #[cfg(target_os = "macos")]
        mac::hide_app();
    }

    /// Hide if the user is looking at the window, else bring it up. `focused` is passed in
    /// because a tray click takes the foreground away from the window before we hear about it.
    fn toggle(&mut self, focused: bool) {
        if self.window.is_visible() && focused && !self.window.is_minimized() {
            self.hide();
        } else {
            self.show();
        }
    }

    fn track_geometry(&mut self) {
        let w = &self.window;
        if !w.is_visible() || w.is_minimized() {
            return;
        }
        if !w.is_maximized() {
            if let Ok(p) = w.outer_position() {
                let s = w.inner_size();
                self.geom = Some(Geom { x: p.x, y: p.y, w: s.width, h: s.height });
            }
        }
        self.geom_save_at = Some(Instant::now() + GEOMETRY_DEBOUNCE);
    }

    fn save_geometry(&mut self) {
        self.geom_save_at = None;
        if let Some(g) = self.geom {
            // a hidden or minimized window can't be asked (minimizing clears tao's maximized
            // flag); it keeps what it had when it was last seen
            let maximized = if self.window.is_visible() && !self.window.is_minimized() {
                self.window.is_maximized()
            } else {
                self.settings.value["window"]["maximized"].as_bool().unwrap_or(false)
            };
            let new = json!({"x": g.x, "y": g.y, "w": g.w, "h": g.h, "maximized": maximized});
            if self.settings.value["window"] != new {
                self.settings.value["window"] = new;
                self.settings.save();
            }
        }
    }

    /// Whether the foreground window is one of ours: then a capture hotkey must not send
    /// Ctrl+C to ourselves.
    fn is_foreground(&self) -> bool {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Threading::GetCurrentProcessId;
            use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
            let mut pid = 0u32;
            GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
            pid == GetCurrentProcessId()
        }
        #[cfg(not(windows))]
        self.window.is_focused()
    }

    // ---- lifecycle ----

    /// Quit from the tray: let the page save what it still holds, then exit when it says
    /// "flushed" or after QUIT_GRACE, whichever comes first.
    fn quit(&mut self) {
        if self.quit_at.is_some() {
            return;
        }
        self.save_geometry();
        self.quit_at = Some(Instant::now() + QUIT_GRACE);
        if !self.page_ready || self.webview.evaluate_script("window.snFlush?snFlush():window.ipc.postMessage('{\"id\":0,\"cmd\":\"flushed\"}')").is_err() {
            self.exit = true;
        }
    }

    /// The flush on Quit failed or never answered: exiting now would throw away text that
    /// isn't in the database. Stay, say so, and let a second Quit discard it on purpose.
    fn quit_unsaved(&mut self, why: &str) {
        if self.quit_warned {
            log(&format!("quit: {why}; quitting anyway (second Quit)"));
            self.exit = true;
            return;
        }
        log(&format!("quit: {why}; staying open"));
        self.quit_warned = true;
        self.quit_at = None;
        self.show();
        self.toast("Some notes couldn't be saved — Quit again to discard them");
    }

    fn make_tray(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self._app_menu = mac::app_menu();
        }
        let autostart_item = CheckMenuItem::with_id("autostart", AUTOSTART_LABEL, true, autostart::is_enabled(), None);
        let menu = Menu::new();
        let items: [&dyn tray_icon::menu::IsMenuItem; 7] = [
            &MenuItem::with_id("show", "Show Sublime Notes", true, None),
            &MenuItem::with_id("new", "New note", true, None),
            &PredefinedMenuItem::separator(),
            &autostart_item,
            &MenuItem::with_id("data", "Open data folder", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Quit", true, None),
        ];
        if let Err(e) = menu.append_items(&items) {
            log(&format!("can't build the tray menu: {e}"));
        }
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Sublime Notes");
        #[cfg(windows)]
        let icon = tray_icon::Icon::from_resource(1, None).map_err(|e| e.to_string());
        #[cfg(target_os = "macos")]
        let icon = mac::tray_icon();
        #[cfg(any(windows, target_os = "macos"))]
        let builder = match icon {
            Ok(icon) => builder.with_icon(icon),
            Err(e) => {
                log(&format!("can't load the tray icon: {e}"));
                builder
            }
        };
        match builder.build() {
            Ok(t) => self.tray = Some(t),
            // without a tray there'd be no way back to a hidden window: keep it showing
            Err(e) => {
                log(&format!("can't create the tray icon: {e}"));
                self.show();
            }
        }
        self.autostart_item = Some(autostart_item);
    }

    fn set_autostart(&mut self, on: bool) -> Result<bool, String> {
        let r = autostart::set_enabled(on);
        let now = autostart::is_enabled();
        if let Some(item) = &self.autostart_item {
            item.set_checked(now);
        }
        r.map(|_| now)
    }

    fn open_data_dir(&self) -> Result<(), String> {
        #[cfg(windows)]
        let opener = "explorer.exe";
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(not(any(windows, target_os = "macos")))]
        let opener = "xdg-open";
        std::process::Command::new(opener)
            .arg(&self.data)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("can't open the data folder: {e}"))
    }

    // ---- capture ----

    fn capture(&mut self, mode: Action) {
        if self.is_foreground() {
            // inside the app the selection is the textarea's: the page handles "new";
            // appending a note's text to the note it's in makes no sense
            if mode == Action::CaptureNew {
                self.push("window.snCaptureLocal&&snCaptureLocal('new')".into());
            } else {
                self.toast("Already in Sublime Notes");
            }
            return;
        }
        if let Some(why) = capture::permission() {
            self.toast(why);
            self.show();
            return;
        }
        if self.capturing.swap(true, Ordering::SeqCst) {
            return;
        }
        let (busy, proxy) = (self.capturing.clone(), self.proxy.clone());
        thread::spawn(move || {
            let text = capture::grab_selection();
            busy.store(false, Ordering::SeqCst);
            let _ = proxy.send_event(UserEvent::Captured(mode, text));
        });
    }

    fn captured(&mut self, mode: Action, text: Option<String>) {
        if cfg!(debug_assertions) {
            eprintln!("capture: {:?}", text.as_ref().map(|t| t.len()));
        }
        let Some(text) = text else {
            self.toast("No text selected");
            return;
        };
        let (name, show) = match mode {
            Action::CaptureAppend => ("append", self.settings.bool("show_on_capture_append")),
            _ => ("new", self.settings.bool("show_on_capture_new")),
        };
        if self.page_ready {
            self.push(call("snCapture", &json!({"mode": name, "text": text})));
        } else {
            // the page is still loading (autostart at logon): a queued push would die with a
            // Quit before it runs, so store the text now; the page reads it from the DB
            match self.capture_to_db(mode, &text) {
                Ok(msg) => self.toast(&msg),
                Err(e) => {
                    log(&format!("capture: {e}"));
                    self.toast(&format!("Capture failed: {e}"));
                }
            }
        }
        if show {
            self.show();
        }
    }

    /// What the page does for snCapture, done to the database: append to the open note, or
    /// make a new note at the root and make it the open one.
    fn capture_to_db(&mut self, mode: Action, text: &str) -> Result<String, String> {
        let now = db::now_ms();
        let open = self
            .db
            .get_state("open_note")?
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&id| self.db.note_meta(id).is_ok_and(|m| m.trashed.is_none()));
        match (mode, open) {
            (Action::CaptureAppend, Some(id)) => {
                let body = self.db.get_note(id)?.body;
                let meta = self.db.save_note(id, &db::append_text(&body, text), now)?;
                let title = if meta.title.is_empty() { "Untitled" } else { &meta.title };
                Ok(format!("Added to “{title}”"))
            }
            _ => {
                let meta = self.db.create_note(None, text, now)?;
                self.db.set_state("open_note", Some(&meta.id.to_string()))?;
                Ok("New note created".into())
            }
        }
    }

    // ---- IPC ----

    fn ipc(&mut self, msg: &str) {
        let v: Value = match serde_json::from_str(msg) {
            Ok(v) => v,
            Err(e) => {
                log(&format!("bad message from the page: {e}"));
                // every request gets an answer, or the page waits out its timeout for nothing
                if let Some(id) = salvage_id(msg) {
                    let err = json!(format!("bad message: {e}"));
                    self.js(&format!("window.snReply&&snReply({id},false,{err})"));
                }
                return;
            }
        };
        let id = v["id"].as_u64().unwrap_or(0);
        let cmd = v["cmd"].as_str().unwrap_or("").to_string();
        // debug builds have a console: show the traffic, not the note bodies
        if cfg!(debug_assertions) && cmd != "save_view" {
            eprintln!("ipc: {cmd} id={}", v["id"]);
        }
        let result = self.dispatch(&cmd, &v);
        if let Err(e) = &result {
            log(&format!("{cmd}: {e}"));
        }
        if id > 0 {
            let (ok, data) = match result {
                Ok(d) => (true, d),
                Err(e) => (false, Value::String(e)),
            };
            self.js(&format!("window.snReply&&snReply({id},{ok},{data})"));
        }
        if cmd == "init" {
            // pushes that waited for the page go out after the init reply, in order
            self.page_ready = true;
            for s in std::mem::take(&mut self.queued) {
                self.js(&s);
            }
        }
    }

    fn dispatch(&mut self, cmd: &str, v: &Value) -> Result<Value, String> {
        let now = db::now_ms();
        let db = &mut self.db;
        match cmd {
            "init" => {
                self.page_ready = false;
                let open = db
                    .get_state("open_note")?
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|&id| db.note_exists(id).unwrap_or(false));
                let s = &self.settings.value;
                Ok(json!({
                    "folders": db.folders()?,
                    "notes": db.notes()?,
                    "open_note": open,
                    "settings": {
                        "font_size": s["font_size"], "font_family": s["font_family"], "word_wrap": s["word_wrap"],
                        "sidebar_width": s["sidebar_width"], "theme": s["theme"], "editor_font": s["editor_font"],
                        "hotkey_toggle": s["hotkey_toggle"], "hotkey_capture_new": s["hotkey_capture_new"],
                        "hotkey_capture_append": s["hotkey_capture_append"],
                        "show_on_capture_new": s["show_on_capture_new"], "show_on_capture_append": s["show_on_capture_append"],
                    },
                    "autostart": autostart::is_enabled(),
                    "autostart_label": AUTOSTART_LABEL,
                    "data_dir": self.data.to_string_lossy(),
                }))
            }
            "get_note" => to(db.get_note(int(v, "note_id")?)),
            "save_note" => to(db.save_note(int(v, "note_id")?, text(v, "body")?, now)),
            "save_view" => {
                let n = |k: &str| v[k].as_f64().unwrap_or(0.0);
                db.save_view(int(v, "note_id")?, n("sel_start") as i64, n("sel_end") as i64, n("scroll"))?;
                Ok(Value::Null)
            }
            "create_note" => to(db.create_note(opt_int(v, "folder_id")?, v["body"].as_str().unwrap_or(""), now)),
            "move_note" => to(db.move_note(int(v, "note_id")?, opt_int(v, "folder_id")?)),
            "pin_note" => to(db.pin_note(int(v, "note_id")?, v["pinned"].as_bool().unwrap_or(false))),
            "trash_note" => to(db.trash_note(int(v, "note_id")?, now)),
            "restore_note" => to(db.restore_note(int(v, "note_id")?)),
            "purge_note" => db.purge_note(int(v, "note_id")?).map(|_| Value::Null),
            // null when deleted; the note's meta when it was kept, so the page can put it back
            "discard_note" => {
                let id = int(v, "note_id")?;
                if db.discard_if_empty(id)? { Ok(Value::Null) } else { to(db.note_meta(id)) }
            }
            "empty_trash" => db.empty_trash().map(|_| Value::Null),
            "create_folder" => to(db.create_folder(opt_int(v, "parent_id")?, text(v, "name")?)),
            "rename_folder" => to(db.rename_folder(int(v, "folder_id")?, text(v, "name")?)),
            "move_folder" => to(db.move_folder(int(v, "folder_id")?, opt_int(v, "parent_id")?)),
            "set_folder_collapsed" => {
                db.set_folder_collapsed(int(v, "folder_id")?, v["collapsed"].as_bool().unwrap_or(false))?;
                Ok(Value::Null)
            }
            "delete_folder" => {
                db.delete_folder(int(v, "folder_id")?, now)?;
                Ok(json!({"folders": db.folders()?, "notes": db.notes()?}))
            }
            "search" => to(db.search(text(v, "query")?)),
            "set_open_note" => {
                let id = opt_int(v, "note_id")?.map(|i| i.to_string());
                db.set_state("open_note", id.as_deref())?;
                Ok(Value::Null)
            }
            "set_setting" => {
                let key = text(v, "key")?;
                let value = &v["value"];
                check_page_setting(key, value)?;
                self.settings.value[key] = value.clone();
                self.settings.save();
                if key == "theme" {
                    self.apply_theme();
                }
                Ok(Value::Null)
            }
            "set_autostart" => self.set_autostart(v["on"].as_bool().unwrap_or(false)).map(Value::Bool),
            "open_data_dir" => self.open_data_dir().map(|_| Value::Null),
            "hide" => {
                self.hide();
                Ok(Value::Null)
            }
            "flushed" => {
                if self.quit_at.is_some() {
                    // quit()'s stand-in for a page without snFlush has no "ok": nothing was pending
                    if v["ok"].as_bool().unwrap_or(true) {
                        self.exit = true;
                    } else {
                        self.quit_unsaved("the page couldn't save every note");
                    }
                }
                Ok(Value::Null)
            }
            _ => Err(format!("unknown command \"{cmd}\"")),
        }
    }

    // ---- event loop ----

    fn handle(&mut self, event: Event<UserEvent>) {
        match event {
            Event::NewEvents(StartCause::Init) => self.make_tray(),
            // macOS: the Dock icon was clicked
            Event::Reopen { .. } => self.show(),
            Event::WindowEvent { event, .. } => match event {
                // X hides to the tray; Quit is in the tray menu
                WindowEvent::CloseRequested => self.hide(),
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => self.track_geometry(),
                WindowEvent::ThemeChanged(_) if self.settings.str("theme") == "system" => self.apply_theme(),
                _ => {}
            },
            Event::UserEvent(e) => match e {
                UserEvent::Ipc(msg) => self.ipc(&msg),
                UserEvent::Show => self.show(),
                UserEvent::Quit => self.quit(),
                // not window.is_focused(): that is false whenever WebView2 has the keyboard
                UserEvent::Hotkey(h) if h.state == HotKeyState::Pressed => match self.actions.get(&h.id).copied() {
                    Some(Action::Toggle) => self.toggle(self.is_foreground()),
                    Some(mode) => self.capture(mode),
                    None => {}
                },
                UserEvent::Hotkey(_) => {}
                UserEvent::Tray(TrayIconEvent::Click {
                    button: MouseButton::Left, button_state: MouseButtonState::Up, ..
                }) => {
                    // pressing on the taskbar took the foreground a moment ago: count that as ours
                    let recently = winmsg::deactivated_within(Duration::from_millis(700));
                    self.toggle(self.is_foreground() || recently);
                }
                UserEvent::Tray(_) => {}
                UserEvent::Menu(m) => match m.id.as_ref() {
                    "show" => self.show(),
                    "new" => {
                        self.show();
                        self.push("window.snCommand&&snCommand('new_note')".into());
                    }
                    "autostart" => {
                        // the menu has already flipped the check mark: make the login item match it
                        let want = self.autostart_item.as_ref().is_some_and(|i| i.is_checked());
                        if let Err(e) = self.set_autostart(want) {
                            log(&e);
                            self.toast(&e);
                        }
                        // the page's ⋯ menu shows this too
                        self.push(call("snAutostart", &json!(autostart::is_enabled())));
                    }
                    "data" => {
                        if let Err(e) = self.open_data_dir() {
                            log(&e);
                        }
                    }
                    "quit" => self.quit(),
                    _ => {}
                },
                UserEvent::Captured(mode, text) => self.captured(mode, text),
                // edits still in the page's 300 ms debounce would die with the process
                UserEvent::EndSession => {
                    log("session ending: flushing");
                    if self.page_ready {
                        self.js("window.snFlush&&snFlush()");
                    }
                    self.save_geometry();
                }
            },
            Event::LoopDestroyed => {
                self.save_geometry();
                // remove the icon now: a dead process's icon lingers until hovered
                self.tray = None;
            }
            _ => {}
        }
        if self.geom_save_at.is_some_and(|t| Instant::now() >= t) {
            self.save_geometry();
        }
        if self.quit_at.is_some_and(|t| Instant::now() >= t) {
            self.quit_unsaved("the page didn't confirm its last save in time");
        }
    }

    fn control_flow(&self) -> ControlFlow {
        if self.exit {
            return ControlFlow::Exit;
        }
        match [self.quit_at, self.geom_save_at].into_iter().flatten().min() {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        }
    }
}

fn to<T: serde::Serialize>(r: Result<T, String>) -> Result<Value, String> {
    r.and_then(|x| serde_json::to_value(x).map_err(|e| e.to_string()))
}

fn int(v: &Value, key: &str) -> Result<i64, String> {
    v[key].as_i64().ok_or_else(|| format!("missing {key}"))
}

fn opt_int(v: &Value, key: &str) -> Result<Option<i64>, String> {
    match &v[key] {
        Value::Null => Ok(None),
        x => x.as_i64().map(Some).ok_or_else(|| format!("bad {key}: {x}")),
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key].as_str().ok_or_else(|| format!("missing {key}"))
}

/// The request id of a message serde_json refused (a lone surrogate in a note, say). The page
/// always puts `"id":N` first, ahead of any user text.
fn salvage_id(msg: &str) -> Option<u64> {
    let rest = msg.strip_prefix("{\"id\":")?;
    let digits = &rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())];
    digits.parse().ok().filter(|&id| id > 0)
}

/// Daily backup and trash purge. Neither may stop the app from starting.
fn housekeeping(db: &Db, data: &Path) {
    let now = db::now_ms();
    match db.backup(&data.join("backups"), now) {
        Ok(Some(name)) => log(&format!("backup: {name}")),
        Ok(None) => {}
        Err(e) => log(&format!("backup failed: {e}")),
    }
    match db.purge_old_trash(now) {
        Ok(0) => {}
        Ok(n) => log(&format!("purged {n} note(s) trashed over 30 days ago")),
        Err(e) => log(&format!("trash purge failed: {e}")),
    }
}

fn main() {
    let data = data_dir();
    let _ = fs::create_dir_all(&data);
    let _ = LOG.set(data.join("log.txt"));
    let hidden = std::env::args().skip(1).any(|a| a == "--hidden");
    #[cfg(windows)]
    if std::env::args().skip(1).any(|a| a == "--quit") {
        // exit code 0: no copy left running; 1: it's still up (unsaved notes, or stuck)
        std::process::exit(if single_instance::quit_running(Duration::from_secs(8)) { 0 } else { 1 });
    }

    #[cfg(windows)]
    let show_event = single_instance::claim().unwrap_or_else(|| std::process::exit(0));
    // macOS: launching the .app again just reopens the running copy, but the login item
    // starts the binary directly and can race a copy macOS reopens at login. The lock is
    // the OS's, so it goes away with the process however it ends.
    #[cfg(not(windows))]
    let _instance = {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(data.join("instance.lock"))
            .unwrap_or_else(|e| fail(&format!("Can't open {}: {e}", data.join("instance.lock").display())));
        match lock.try_lock() {
            Ok(()) => lock,
            Err(fs::TryLockError::WouldBlock) => std::process::exit(0),
            Err(fs::TryLockError::Error(e)) => fail(&format!("Can't lock the data folder: {e}")),
        }
    };

    let db = Db::open(&data.join("notes.db")).unwrap_or_else(|e| fail(&format!("Can't open the notes database:\n{e}")));
    housekeeping(&db, &data);
    let settings = Settings::load(data.join("settings.json"));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    // the crates call these on their own threads or the loop's: forward everything into the loop
    let p = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = p.send_event(UserEvent::Tray(e));
    }));
    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e| {
        let _ = p.send_event(UserEvent::Menu(e));
    })));
    let p = proxy.clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |e| {
        let _ = p.send_event(UserEvent::Hotkey(e));
    }));
    #[cfg(windows)]
    {
        let p = proxy.clone();
        single_instance::listen(show_event, move || {
            let _ = p.send_event(UserEvent::Show);
        });
        let p = proxy.clone();
        single_instance::listen(single_instance::quit_event(), move || {
            let _ = p.send_event(UserEvent::Quit);
        });
    }

    let saved = Geom::from_settings(&settings.value["window"])
        .filter(|(g, _)| g.visible_on(event_loop.available_monitors()));
    // the theme's own background from the first frame: no flash of the wrong colour
    let bg = theme::background(settings.theme());
    let builder = WindowBuilder::new()
        .with_title("Sublime Notes")
        .with_theme(settings.window_theme())
        .with_background_color(bg)
        .with_min_inner_size(LogicalSize::new(420.0, 300.0))
        .with_visible(!hidden);
    let builder = match saved {
        Some((g, maximized)) => builder
            .with_position(PhysicalPosition::new(g.x, g.y))
            .with_inner_size(PhysicalSize::new(g.w, g.h))
            .with_maximized(maximized),
        None => builder.with_inner_size(LogicalSize::new(1100.0, 720.0)),
    };
    // the icon build.rs embedded: small for the title bar, big for the taskbar and Alt+Tab
    #[cfg(windows)]
    let builder = {
        use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows};
        use tao::window::Icon;
        builder
            .with_window_icon(Icon::from_resource(1, None).ok())
            .with_taskbar_icon(Icon::from_resource(1, None).ok())
    };
    let window = builder.build(&event_loop).unwrap_or_else(|e| fail(&format!("Can't open a window: {e}")));

    let mut context = WebContext::new(Some(data.join("webview")));
    let p = proxy.clone();
    let dev = cfg!(debug_assertions);
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        // every path is the page: it's the whole app
        .with_custom_protocol("sn".into(), |_, _| {
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(Cow::Borrowed(INDEX.as_bytes()))
                .unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
        })
        .with_url(URL)
        .with_background_color(bg)
        .with_devtools(dev)
        .with_ipc_handler(move |req| {
            let _ = p.send_event(UserEvent::Ipc(req.body().clone()));
        })
        // nothing may navigate the window away from the app
        .with_navigation_handler(|u| u.starts_with(URL))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny);
    // context menu on: cut/copy/paste on right-click is expected in an editor. Browser keys
    // off in release so Ctrl+P, Ctrl+F and Ctrl+R reach the page instead of print/find/reload.
    #[cfg(windows)]
    let builder = {
        use wry::WebViewBuilderExtWindows;
        builder.with_browser_accelerator_keys(dev).with_default_context_menus(true)
    };
    let webview = builder
        .build(&window)
        .unwrap_or_else(|e| fail(&format!("Can't start WebView2 (is the WebView2 runtime installed?): {e}")));

    let mut app = App {
        window,
        webview,
        _context: context,
        db,
        settings,
        data,
        proxy,
        page_ready: false,
        queued: Vec::new(),
        tray: None,
        autostart_item: None,
        #[cfg(target_os = "macos")]
        _app_menu: None,
        _hotkeys: None,
        actions: HashMap::new(),
        capturing: Arc::new(AtomicBool::new(false)),
        geom: saved.map(|(g, _)| g),
        geom_save_at: None,
        quit_at: None,
        quit_warned: false,
        exit: false,
        notices: Vec::new(),
    };
    #[cfg(windows)]
    {
        use tao::platform::windows::WindowExtWindows;
        winmsg::install(app.window.hwnd() as isize, app.proxy.clone());
    }
    if !hidden {
        app.track_geometry();
        app.geom_save_at = None;
    }
    // first run: write "window" now, so settings.json shows every key from the start
    if app.settings.value.get("window").is_none() {
        if app.geom.is_none() {
            if let Ok(p) = app.window.outer_position() {
                let s = app.window.inner_size();
                app.geom = Some(Geom { x: p.x, y: p.y, w: s.width, h: s.height });
            }
        }
        app.save_geometry();
    }

    let mut problems = Vec::new();
    match GlobalHotKeyManager::new() {
        Ok(manager) => {
            for (key, action) in [
                ("hotkey_toggle", Action::Toggle),
                ("hotkey_capture_new", Action::CaptureNew),
                ("hotkey_capture_append", Action::CaptureAppend),
            ] {
                let spec = app.settings.str(key).trim().to_string();
                // an empty string in settings.json turns that hotkey off
                if spec.is_empty() {
                    continue;
                }
                match HotKey::from_str(&spec) {
                    Ok(hk) => match manager.register(hk) {
                        Ok(()) => {
                            app.actions.insert(hk.id(), action);
                        }
                        Err(e) => {
                            log(&format!("can't register hotkey {spec}: {e}"));
                            problems.push(format!("Couldn't register hotkey {spec} — in use by another app"));
                        }
                    },
                    Err(e) => {
                        log(&format!("bad hotkey \"{spec}\" for {key}: {e}"));
                        problems.push(format!("Hotkey \"{spec}\" in settings.json isn't valid ({key})"));
                    }
                }
            }
            app._hotkeys = Some(manager);
        }
        Err(e) => {
            log(&format!("can't set up global hotkeys: {e}"));
            problems.push("Global hotkeys are unavailable".into());
        }
    }
    // a toast in a window nobody can see (autostart) is lost: keep it for the first show
    if hidden {
        app.notices = problems;
    } else if !problems.is_empty() {
        app.toast(&problems.join(" · "));
    }

    event_loop.run(move |event, _, flow| {
        app.handle(event);
        *flow = app.control_flow();
    });
}

#[cfg(test)]
mod tests {
    use super::{check_page_setting, salvage_id};
    use serde_json::json;

    #[test]
    fn page_settings_are_checked() {
        assert!(check_page_setting("theme", &json!("paper")).is_ok());
        assert!(check_page_setting("theme", &json!("system")).is_ok());
        assert!(check_page_setting("theme", &json!("sublime")).is_ok());
        assert!(check_page_setting("theme", &json!("neon")).is_err());
        assert!(check_page_setting("theme", &json!(3)).is_err());
        assert!(check_page_setting("editor_font", &json!("serif")).is_ok());
        assert!(check_page_setting("editor_font", &json!("comic")).is_err());
        assert!(check_page_setting("font_size", &json!(16)).is_ok());
        assert!(check_page_setting("font_size", &json!("16")).is_err());
        assert!(check_page_setting("word_wrap", &json!(false)).is_ok());
        let e = check_page_setting("hotkey_toggle", &json!("Ctrl+Alt+X")).unwrap_err();
        assert!(e.contains("settings.json"), "{e}");
    }

    #[test]
    fn salvages_the_id_of_an_unparseable_request() {
        assert_eq!(salvage_id(r#"{"id":42,"cmd":"save_note","body":"\udc00"}"#), Some(42));
        assert_eq!(salvage_id(r#"{"id":0,"cmd":"save_view"}"#), None);
        assert_eq!(salvage_id(r#"{"cmd":"x","id":3}"#), None);
        assert_eq!(salvage_id("garbage"), None);
    }
}
