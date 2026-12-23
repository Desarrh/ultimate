//! The main window exists only while it is useful: closed to the tray or during a game, the web view is
//! destroyed (its processes hold more than 90 % of Ultimate's memory) and only this Rust core stays.
//! The page finds its place again when the window comes back (see `boot_info`).

use crate::{vigie, AppState};
use std::{sync::{atomic::{AtomicBool, AtomicU64, Ordering::SeqCst}, Mutex}, time::{Duration, Instant}};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, WebviewWindowBuilder};

const LABEL: &str = "main";
/// Closed by the user: kept this long in case it is opened again at once.
const GRACE: Duration = Duration::from_secs(10);

/// Goes up each time the window is shown or hidden: a planned destruction checks nothing changed since.
static TURN: AtomicU64 = AtomicU64::new(0);
/// The window was open when the game started: it comes back after.
static BACK: AtomicBool = AtomicBool::new(false);
static CREATED: AtomicU64 = AtomicU64::new(0);
static BUILDING: Mutex<()> = Mutex::new(());

/// Where the window is when it is neither maximised nor minimised: left, top, right, bottom.
#[derive(Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
struct Place {
    rect: [i32; 4],
    max: bool,
}

fn place_file(app: &AppHandle) -> std::path::PathBuf {
    app.state::<AppState>().dir.join("window.json")
}

/// Keeps the place of the window for the next time, also after a restart of the PC.
pub fn remember(app: &AppHandle) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED};
    let Some(w) = get(app).filter(|w| !w.is_fullscreen().unwrap_or(false)) else { return }; // controller mode: not a place
    let Ok(h) = w.hwnd() else { return };
    let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: a window of this process, a structure of the right size
    if unsafe { GetWindowPlacement(h.0 as _, &mut p) } == 0 {
        return;
    }
    let r = p.rcNormalPosition;
    let now = Place { rect: [r.left, r.top, r.right, r.bottom], max: p.showCmd == SW_SHOWMAXIMIZED as u32 || p.flags & WPF_RESTORETOMAXIMIZED != 0 };
    if now != crate::load(&place_file(app)) {
        let _ = crate::save(&place_file(app), &now);
    }
}

/// Puts the window back, still invisible. Windows brings it back on a screen if its own is gone.
fn put_back(app: &AppHandle, w: &WebviewWindow) {
    use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::{SetWindowPlacement, SW_HIDE, WINDOWPLACEMENT}};
    let p: Place = crate::load(&place_file(app));
    let [left, top, right, bottom] = p.rect;
    if right - left < 200 || bottom - top < 200 {
        return; // never opened
    }
    let place = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, showCmd: SW_HIDE as u32, rcNormalPosition: RECT { left, top, right, bottom }, ..Default::default() };
    if let Ok(h) = w.hwnd() {
        // SAFETY: a window of this process
        unsafe { SetWindowPlacement(h.0 as _, &place) };
    }
    if p.max {
        let _ = w.maximize();
    }
}

fn get(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

/// Creates the window, invisible. Never from an event handler (it would block): see `show`.
fn build(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    crate::cli_wait(); // what arrives now waits for the new page
    let conf = app.config().app.windows.iter().find(|w| w.label == LABEL).cloned().expect("main window in tauri.conf.json");
    let w = WebviewWindowBuilder::from_config(app, &conf)?.build()?;
    CREATED.fetch_add(1, SeqCst);
    put_back(app, &w);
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
        wake(&app);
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

/// Minimised for this long: the page sleeps.
const NAP: Duration = Duration::from_secs(30);
static ASLEEP: AtomicBool = AtomicBool::new(false);

/// The window was minimised, or came back. Minimised, the page is paused and its memory given back to Windows;
/// it is told to catch up when it wakes (nothing reaches a paused page).
pub fn resized(app: &AppHandle) {
    let small = |app: &AppHandle| get(app).is_some_and(|w| w.is_minimized().unwrap_or(false));
    if !small(app) {
        wake(app);
        return;
    }
    let (app, turn) = (app.clone(), TURN.load(SeqCst));
    std::thread::spawn(move || {
        std::thread::sleep(NAP);
        if TURN.load(SeqCst) == turn && small(&app) && !ASLEEP.swap(true, SeqCst) {
            sleep(&app, true);
        }
    });
}

/// Before anything is sent to the page: asleep, it would never hear it.
pub fn wake(app: &AppHandle) {
    if ASLEEP.swap(false, SeqCst) {
        sleep(app, false);
        let _ = app.emit("wake", ());
    }
}

/// On screen: neither closed nor minimised (Windows calls a minimised window visible).
pub fn on_screen(app: &AppHandle) -> bool {
    get(app).is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
}

fn sleep(app: &AppHandle, on: bool) {
    use webview2_com::{Microsoft::Web::WebView2::Win32::*, TrySuspendCompletedHandler};
    use windows_core::Interface;
    let Some(w) = get(app) else { return };
    // SAFETY: COM calls on the thread of the web view, all of them optional (older WebView2: nothing happens)
    let _ = w.with_webview(move |v| unsafe {
        let c = v.controller();
        let Ok(core) = c.CoreWebView2() else { return };
        let level = |l| { if let Ok(x) = core.cast::<ICoreWebView2_19>() { let _ = x.SetMemoryUsageTargetLevel(l); } };
        if on {
            let _ = c.SetIsVisible(false); // needed before a suspension
            level(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
            if let Ok(x) = core.cast::<ICoreWebView2_3>() {
                let _ = x.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(()))));
            }
        } else {
            if let Ok(x) = core.cast::<ICoreWebView2_3>() {
                let _ = x.Resume();
            }
            level(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
            let _ = c.SetIsVisible(true);
        }
    });
}

fn destroy(app: &AppHandle, w: &WebviewWindow) {
    remember(app);
    ASLEEP.store(false, SeqCst);
    let _ = w.destroy();
}

/// The user closed the window (tray): hidden now, destroyed a little later.
pub fn hide(app: &AppHandle) {
    let turn = TURN.fetch_add(1, SeqCst) + 1;
    BACK.store(false, SeqCst);
    remember(app);
    if let Some(w) = get(app) {
        let _ = w.hide();
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(GRACE);
        if TURN.load(SeqCst) == turn {
            if let Some(w) = get(&app) {
                destroy(&app, &w);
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
        destroy(app, &w);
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
