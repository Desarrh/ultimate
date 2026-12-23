//! Copies of what Ultimate alone knows (settings, collections, notes, statuses, measured time): one a day in
//! `copies\<day>.json`, plus export and import. Never a key nor a token: those stay in the Windows vault.

use crate::{activity, store, AppState, Custom, User};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, fs, path::{Path, PathBuf}};
use tauri::{AppHandle, Manager, State};

const FILES: [&str; 6] = ["user.json", "custom.json", "memos.json", "tracked.json", "activity.json", "history.json"];
const KEEP: usize = 10;

fn dir(data: &Path) -> PathBuf {
    data.join("copies")
}

/// Everything in one document. `None`: a file is held by another program (a copy without it would look whole),
/// or there is nothing yet.
fn bundle(data: &Path, prefs: Option<Value>) -> Option<Value> {
    let mut files = Map::new();
    for f in FILES {
        let v: Value = store::try_load(&data.join(f)).ok()?;
        if !v.is_null() {
            files.insert(f.into(), v);
        }
    }
    (!files.is_empty()).then(|| json!({ "app": "Ultimate", "version": env!("CARGO_PKG_VERSION"), "day": activity::today(), "files": files, "prefs": prefs }))
}

/// Our copies, the oldest first.
fn list(data: &Path) -> Vec<PathBuf> {
    let mut l: Vec<PathBuf> = fs::read_dir(dir(data)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    l.sort();
    l
}

/// Once a day: the first copy of the day stays as it is.
pub fn daily(data: &Path) {
    let p = dir(data).join(format!("{}.json", activity::today()));
    if p.exists() {
        return;
    }
    let Some(b) = bundle(data, None) else { return };
    let _ = fs::create_dir_all(dir(data));
    if store::save(&p, &b).is_ok() {
        let l = list(data);
        for p in l.iter().take(l.len().saturating_sub(KEEP)) {
            let _ = fs::remove_file(p);
        }
    }
}

/// The last good version of a damaged file.
pub fn last_good(file: &Path) -> Option<Value> {
    let name = file.file_name()?.to_str().filter(|n| FILES.contains(n))?;
    list(file.parent()?).iter().rev().find_map(|p| serde_json::from_slice::<Value>(&fs::read(p).ok()?).ok()?.get("files")?.get(name).cloned())
}

/// The files of an export, each checked: a foreign or damaged one changes nothing.
fn parse(b: &[u8]) -> Option<(Map<String, Value>, Value)> {
    let mut v: Value = serde_json::from_slice(b).ok()?;
    let files = v.get_mut("files")?.take().as_object().cloned().filter(|f| v["app"] == "Ultimate" && !f.is_empty())?;
    let ok = files.iter().all(|(k, v)| match k.as_str() {
        "user.json" => User::deserialize_ok(v),
        "custom.json" => is::<Vec<Custom>>(v),
        "memos.json" => is::<HashMap<String, String>>(v),
        "tracked.json" => is::<HashMap<String, u64>>(v),
        "activity.json" => is::<activity::Activity>(v),
        "history.json" => v.is_object(),
        _ => false,
    });
    ok.then(|| (files, v["prefs"].take()))
}
fn is<T: serde::de::DeserializeOwned>(v: &Value) -> bool {
    serde_json::from_value::<T>(v.clone()).is_ok()
}
impl User {
    fn deserialize_ok(v: &Value) -> bool {
        v.is_object() && is::<User>(v)
    }
}

fn say(fr: &str, en: &str) -> String {
    if crate::accounts::fr() { fr.into() } else { en.into() }
}

/// Asks where, then writes everything in one file. False: cancelled.
#[tauri::command]
pub async fn export_data(app: AppHandle, prefs: Option<Value>) -> Result<bool, String> {
    use tauri_plugin_dialog::DialogExt;
    let st = app.state::<AppState>();
    let b = bundle(&st.dir, prefs).ok_or_else(|| say("Rien à exporter pour l'instant.", "Nothing to export yet."))?;
    let to = app.dialog().file().set_file_name(format!("Ultimate {}.json", activity::today())).add_filter("JSON", &["json"]).blocking_save_file();
    let Some(p) = to.and_then(|p| p.into_path().ok()) else { return Ok(false) };
    store::save(&p, &b).map(|_| true)
}

/// Asks for an exported file and puts it in place of the present data, copied first. Returns the display
/// preferences it holds; None: cancelled.
#[tauri::command]
pub async fn import_data(app: AppHandle, st: State<'_, AppState>) -> Result<Option<Value>, String> {
    use tauri_plugin_dialog::DialogExt;
    let from = app.dialog().file().add_filter("JSON", &["json"]).blocking_pick_file();
    let Some(p) = from.and_then(|p| p.into_path().ok()) else { return Ok(None) };
    let prefs = import(&st.dir, &fs::read(p).map_err(|e| e.to_string())?)?;
    // what is kept in memory is read again
    st.user.reload()?;
    st.customs.reload()?;
    st.memos.reload()?;
    st.tracked.reload()?;
    Ok(Some(prefs))
}

fn import(data: &Path, b: &[u8]) -> Result<Value, String> {
    let (files, prefs) = parse(b).ok_or_else(|| say("Ce fichier ne vient pas d'Ultimate.", "This file does not come from Ultimate."))?;
    let _ = fs::create_dir_all(dir(data));
    if let Some(now) = bundle(data, None) {
        store::save(&dir(data).join(format!("{} import {}.json", activity::today(), crate::now())), &now)?;
    }
    for (k, v) in &files {
        store::save(&data.join(k), v)?;
    }
    Ok(prefs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ultimate-vault-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_damaged_file_comes_back_from_the_last_copy() {
        let d = data("back");
        daily(&d);
        assert!(list(&d).is_empty(), "nothing to keep yet");
        store::save(&d.join("memos.json"), &json!({ "steam:1": "chapter 3" })).unwrap();
        for i in 10..22 {
            fs::create_dir_all(dir(&d)).unwrap();
            fs::write(dir(&d).join(format!("2020-01-{i}.json")), r#"{"files":{"memos.json":{"steam:1":"old"}}}"#).unwrap();
        }
        daily(&d);
        assert_eq!(list(&d).len(), KEEP);
        fs::write(d.join("memos.json"), "{\"steam:1\": \"chap").unwrap(); // the power went out
        let m: HashMap<String, String> = store::load(&d.join("memos.json"));
        assert_eq!(m["steam:1"], "chapter 3");
        // and it is there again at the next start
        assert_eq!(store::load::<HashMap<String, String>>(&d.join("memos.json")).len(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn export_then_import() {
        let (a, b) = (data("a"), data("b"));
        store::save(&a.join("memos.json"), &json!({ "steam:1": "note" })).unwrap();
        store::save(&a.join("user.json"), &json!({ "favorites": ["steam:1"], "status": { "steam:1": { "s": "done", "at": 5 } } })).unwrap();
        let x = serde_json::to_vec(&bundle(&a, Some(json!({ "size": "L" }))).unwrap()).unwrap();
        store::save(&b.join("memos.json"), &json!({ "steam:2": "here before" })).unwrap();
        assert_eq!(import(&b, &x).unwrap()["size"], "L");
        assert_eq!(store::load::<HashMap<String, String>>(&b.join("memos.json"))["steam:1"], "note");
        assert_eq!(list(&b).len(), 1, "the data it replaced is kept");
        for bad in ["", "[]", r#"{"app":"Ultimate","files":{}}"#, r#"{"app":"Other","files":{"memos.json":{}}}"#, r#"{"app":"Ultimate","files":{"memos.json":[1]}}"#, r#"{"app":"Ultimate","files":{"..\\x.json":{}}}"#] {
            assert!(import(&b, bad.as_bytes()).is_err(), "{bad}");
        }
        assert_eq!(store::load::<HashMap<String, String>>(&b.join("memos.json")).len(), 1);
        for d in [a, b] { let _ = fs::remove_dir_all(&d); }
    }
}
