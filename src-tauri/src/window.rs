//! The main window exists only while it is useful: closed to the tray or during a game, the web view is
//! destroyed (its processes hold more than 90 % of Ultimate's memory) and only this Rust core stays.
//! The page finds its place again when the window comes back (see `boot_info`).

use crate::{vigie, AppState};
use std::{sync::{atomic::{AtomicBool, AtomicU64, Ordering::SeqCst}, Mutex}, time::{Duration, Instant}};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WebviewWindowBuilder};

const LABEL: &str = "main";
/// Closed by the user: kept this long in case it is opened again at once.
const GRACE: Duration = Duration::from_secs(10);

/// Goes up each time the window is shown or hidden: a planned destruction checks nothing changed since.
static TURN: AtomicU64 = AtomicU64::new(0);
/// The window was open when the game started: it comes back after.
static BACK: AtomicBool = AtomicBool::new(false);
static CREATED: AtomicU64 = AtomicU64::new(0);
static BUILDING: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
struct Place {
    pos: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    max: bool,
}
static PLACE: Mutex<Option<Place>> = Mutex::new(None);

fn get(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

/// Creates the window, invisible. Never from an event handler (it would block): see `show`.
fn build(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    crate::cli_wait(); // what arrives now waits for the new page
    let conf = app.config().app.windows.iter().find(|w| w.label == LABEL).cloned().expect("main window in tauri.conf.json");
    let w = WebviewWindowBuilder::from_config(app, &conf)?.build()?;
    CREATED.fetch_add(1, SeqCst);
    if let Some(p) = *PLACE.lock().unwrap() {
        let _ = w.set_size(p.size);
        let _ = w.set_position(p.pos);
        if p.max {
            let _ = w.maximize();
        }
    }
    Ok(w)
}

/// Has the page already been opened since Ultimate started? (it then goes back where it was)
pub fn reopened() -> bool {
    CREATED.load(SeqCst) > 1
}

/// Shows the window, creating it if needed. `focus`: false when nobody asked for it just now.
pub fn show(app: &AppHandle, focus: bool) {
    TURN.fetch_add(1, SeqCst);
    let app = app.clone();
    std::thread::spawn(move || {
        let _one = BUILDING.lock().unwrap();
        let Some(w) = get(&app).or_else(|| build(&app).ok()) else { return };
        if vigie::sandbox().is_some() {
            return; // automated test: the window stays invisible
        }
        if focus {
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
        } else {
            show_behind(&w);
        }
    });
}

/// Visible again, without taking the focus nor coming to the front.
fn show_behind(w: &WebviewWindow) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW};
    if let Ok(h) = w.hwnd() {
        // SAFETY: a window of this process
        unsafe { SetWindowPos(h.0 as _, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW) };
    }
}

fn destroy(w: &WebviewWindow) {
    if !w.is_minimized().unwrap_or(false) {
        let max = w.is_maximized().unwrap_or(false);
        if let (Ok(pos), Ok(size)) = (w.outer_position(), w.inner_size()) {
            let old = *PLACE.lock().unwrap();
            // maximised: keep the size it had before
            let (pos, size) = if max { old.map(|p| (p.pos, p.size)).unwrap_or((pos, PhysicalSize::new(1440, 900))) } else { (pos, size) };
            *PLACE.lock().unwrap() = Some(Place { pos, size, max });
        }
    }
    let _ = w.destroy();
}

/// The user closed the window (tray): hidden now, destroyed a little later.
pub fn hide(app: &AppHandle) {
    let turn = TURN.fetch_add(1, SeqCst) + 1;
    BACK.store(false, SeqCst);
    if let Some(w) = get(app) {
        let _ = w.hide();
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(GRACE);
        if TURN.load(SeqCst) == turn {
            if let Some(w) = get(&app) {
                destroy(&w);
            }
        }
    });
}

/// A game runs: the window goes away (setting `closeInGame`). Opened again by hand meanwhile, it stays.
pub fn game_started(app: &AppHandle) {
    if !crate::user(&app.state::<AppState>()).close_in_game {
        return;
    }
    if let Some(w) = get(app) {
        // in a test the window is never visible: considered open
        BACK.store(w.is_visible().unwrap_or(false) || vigie::sandbox().is_some(), SeqCst);
        TURN.fetch_add(1, SeqCst);
        destroy(&w);
    }
}

pub fn game_ended(app: &AppHandle) {
    if BACK.swap(false, SeqCst) && get(app).is_none() {
        show(app, false);
    }
}

// ---------- what a page that just opened has to do ----------

static SCANNED: Mutex<Option<Instant>> = Mutex::new(None);
pub fn scanned() {
    *SCANNED.lock().unwrap() = Some(Instant::now());
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootInfo {
    /// the window was closed and is back: the page restores its view
    reopened: bool,
    /// the library was not scanned in the last minutes
    scan: bool,
}

#[tauri::command]
pub fn boot_info() -> BootInfo {
    let scan = SCANNED.lock().unwrap().is_none_or(|t| t.elapsed() > Duration::from_secs(600));
    BootInfo { reopened: reopened(), scan }
}
