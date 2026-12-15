//! Thème partagé entre les applis (format : `%APPDATA%\Socle\theme-partage.json`, voir le socle,
//! MIGRATION §29). Ici : lecture du fichier, surveillance du dossier par Windows (aucune minuterie),
//! accès à l'image de fond par le protocole d'assets limité à ce seul fichier, et sauvegarde de
//! l'ancienne apparence dans `Socle\sauvegardes`.
//! Essai : en mode test (`ULTIMATE_TEST_SANDBOX`), `ULTIMATE_TEST_SOCLE` désigne un autre dossier.

use serde_json::{json, Value};
use std::{os::windows::ffi::OsStrExt, path::PathBuf, sync::Mutex, time::Duration};
use tauri::{AppHandle, Emitter, Manager};

pub fn dir() -> PathBuf {
    if crate::vigie::sandbox().is_some() {
        if let Some(d) = std::env::var_os("ULTIMATE_TEST_SOCLE").filter(|v| !v.is_empty()) {
            return d.into();
        }
    }
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Socle")
}

/// Image de fond actuellement ouverte au protocole d'assets (une seule à la fois).
static OPEN: Mutex<Option<PathBuf>> = Mutex::new(None);

fn allow_only(app: &AppHandle, p: Option<PathBuf>) {
    let mut cur = OPEN.lock().unwrap();
    if *cur == p {
        return;
    }
    let scope = app.asset_protocol_scope();
    if let Some(old) = cur.take() {
        let _ = scope.forbid_file(&old);
    }
    if let Some(new) = p {
        if scope.allow_file(&new).is_ok() {
            *cur = Some(new);
        }
    }
}

/// Le thème partagé s'il est plus récent que `seen` : `{ ts, theme, image }` (`image` : chemin de
/// l'image de fond si elle existe et que c'est bien une image, ouverte au protocole d'assets).
#[tauri::command]
pub fn socle_read(app: AppHandle, seen: f64) -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(dir().join("theme-partage.json")).ok()?).ok()?;
    let ts = v.get("horodatage")?.as_f64()?;
    if ts <= seen {
        return None;
    }
    let theme = v.get("theme")?.clone();
    let image = theme
        .pointer("/fond/source")
        .filter(|s| s.get("type").and_then(Value::as_str) == Some("image"))
        .and_then(|s| s.get("chemin")?.as_str())
        .map(PathBuf::from)
        .filter(|p| p.is_file() && is_image(p));
    allow_only(&app, image.clone());
    Some(json!({ "ts": ts, "theme": theme, "image": image }))
}

fn is_image(p: &std::path::Path) -> bool {
    let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ["jpg", "jpeg", "png", "webp", "gif", "bmp"].contains(&e.as_str())
}

/// Garde l'ancienne apparence dans `Socle\sauvegardes\Ultimate <date>.json` (10 au plus).
#[tauri::command]
pub fn socle_backup(json: String) -> Result<(), String> {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    let d = dir().join("sauvegardes");
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    let name = format!("Ultimate {:04}-{:02}-{:02} {:02}-{:02}-{:02}.json", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    std::fs::write(d.join(name), json).map_err(|e| e.to_string())?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(&d)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("Ultimate ") && n.ends_with(".json")))
        .collect();
    old.sort();
    while old.len() > 10 {
        let _ = std::fs::remove_file(old.remove(0));
    }
    Ok(())
}

/// Windows prévient quand le dossier change (`socle` est alors émis, la page relit le fichier) :
/// pas de minuterie. Si le dossier n'existe pas encore, on surveille son parent jusqu'à sa création.
pub fn watch(app: AppHandle) {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
    std::thread::spawn(move || loop {
        let d = dir();
        let exists = d.is_dir();
        let (target, flags) = if exists {
            (d.clone(), FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE)
        } else {
            match d.parent() {
                Some(p) if p.is_dir() => (p.to_path_buf(), FILE_NOTIFY_CHANGE_DIR_NAME),
                _ => return,
            }
        };
        let w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
        let h = unsafe { FindFirstChangeNotificationW(w.as_ptr(), 0, flags) };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return;
        }
        loop {
            unsafe { WaitForSingleObject(h, INFINITE) };
            unsafe { FindNextChangeNotification(h) };
            std::thread::sleep(Duration::from_millis(150)); // laisse finir le renommage
            let _ = app.emit("socle", ());
            if d.is_dir() != exists {
                break;
            }
        }
        unsafe { FindCloseChangeNotification(h) };
    });
}
