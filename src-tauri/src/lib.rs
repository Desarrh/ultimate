mod accounts;
mod activity;
mod extra;
mod gameconf;
mod hw;
mod img;
mod saves;
mod meta;
mod scan;
mod sessions;
mod socle;
mod vdf;
mod vigie;
mod win;
mod window;

use futures::StreamExt;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{collections::HashMap, fs, os::windows::process::CommandExt, path::PathBuf, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Game {
    pub id: String,
    pub source: String,
    pub name: String,
    pub steam_appid: Option<u32>,
    pub launch: String,
    pub install_path: Option<String>,
    pub playtime_min: u64,
    pub last_played: u64,
    pub size: u64,
    pub cover: Option<String>,
    pub hero: Option<String>,
    pub logo: Option<String>,
    pub accent: Option<String>,
    pub deep: Option<String>,
    pub tags: Vec<String>,
    pub enriched: bool,
    pub meta_v: u32,
    pub installed: bool,
    pub epic_ns: Option<String>,
    pub epic_app: Option<String>,
    /// minutes measured by this app (games outside Steam)
    pub tracked_min: u64,
    /// Steam: an update is waiting
    pub update: bool,
    /// minutes played in the last two weeks (Steam)
    pub recent_min: u64,
}

pub struct AppState {
    lib: Mutex<Vec<Game>>,
    memos: Mutex<HashMap<String, String>>,
    dir: PathBuf,
    busy: Mutex<bool>,
    ach_busy: Mutex<bool>,
    http: reqwest::Client,
    /// minutes this app measured per game
    tracked: Mutex<HashMap<String, u64>>,
    /// achievement summary per game: [unlocked, total]
    achsum: Mutex<HashMap<String, [usize; 2]>>,
}

/// Reads a JSON data file. An unreadable one (corrupted, or a field whose type changed) is put
/// aside as `<name>.illisible-<time>` before falling back to the default: the next save would
/// otherwise erase the user's data (collections, measured time, notes) for good.
fn load<T: DeserializeOwned + Default>(p: &PathBuf) -> T {
    let Ok(b) = fs::read(p) else { return T::default() };
    match serde_json::from_slice(&b) {
        Ok(v) => v,
        Err(_) if b.iter().any(|c| !c.is_ascii_whitespace()) => {
            let aside = p.with_extension(format!("illisible-{}", now()));
            let _ = fs::rename(p, aside);
            T::default()
        }
        Err(_) => T::default(),
    }
}

/// Atomic write: temporary file flushed to disk, then renamed over the old one.
fn save<T: Serialize>(p: &PathBuf, v: &T) {
    use std::io::Write;
    let Ok(b) = serde_json::to_vec(v) else { return };
    let tmp = p.with_extension("tmp");
    let ok = fs::File::create(&tmp).and_then(|mut f| { f.write_all(&b)?; f.sync_all() }).is_ok();
    if ok {
        let _ = fs::rename(tmp, p);
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn open_target(t: &str) -> Result<(), String> {
    let ext = PathBuf::from(t).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if t.contains("://") || ["lnk", "url", "bat"].contains(&ext.as_str()) {
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", t])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else {
        let p = PathBuf::from(t);
        let mut cmd = std::process::Command::new(&p);
        if let Some(dir) = p.parent() {
            cmd.current_dir(dir);
        }
        cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn get_cached(st: State<AppState>) -> Vec<Game> {
    st.lib.lock().unwrap().clone()
}

fn keep_meta(g: &mut Game, o: &Game) {
    if o.enriched && o.meta_v == meta::META_V && (g.source != "pc" || g.steam_appid == o.steam_appid) {
        g.meta_v = o.meta_v;
        g.steam_appid = g.steam_appid.or(o.steam_appid);
        if !o.name.is_empty() && g.name.starts_with("Jeu Steam ") {
            g.name = o.name.clone();
        }
        g.cover = o.cover.clone().or(g.cover.take());
        g.hero = o.hero.clone().or(g.hero.take());
        g.logo = o.logo.clone().or(g.logo.take());
        g.accent = o.accent.clone();
        g.deep = o.deep.clone();
        g.tags = o.tags.clone();
        g.enriched = true;
    }
}

#[tauri::command]
async fn refresh(app: AppHandle, force: Option<bool>) -> Result<usize, String> {
    let st = app.state::<AppState>();
    {
        let mut b = st.busy.lock().unwrap();
        if *b {
            return Ok(0);
        }
        *b = true;
    }
    let res = do_refresh(&app, force.unwrap_or(false)).await;
    *st.busy.lock().unwrap() = false;
    res
}

async fn do_refresh(app: &AppHandle, force: bool) -> Result<usize, String> {
    let st = app.state::<AppState>();
    // test sandbox with an invented library (demo-library.json): never scan the real launchers
    if vigie::sandbox().is_some_and(|d| d.join("demo-library.json").is_file()) {
        return Ok(st.lib.lock().unwrap().len());
    }
    let http = st.http.clone();
    let mut scanned = tauri::async_runtime::spawn_blocking(scan::scan_all).await.map_err(|e| e.to_string())?;
    scanned.extend(custom_games(&st));

    // Steam Web API (if a key is set): every owned game + exact playtime
    if let (Some(key), Some(sid)) = (accounts::secret("steam_key"), scan::steam_id()) {
        if let Some(owned) = accounts::steam_owned(&http, &key, sid).await {
            for (id, (name, pt, lp, rc)) in owned {
                match scanned.iter_mut().find(|g| g.steam_appid == Some(id)) {
                    Some(g) => {
                        if g.name.starts_with("Jeu Steam ") && !name.is_empty() {
                            g.name = name.clone();
                        }
                        g.playtime_min = g.playtime_min.max(pt);
                        g.last_played = g.last_played.max(lp);
                        g.recent_min = rc;
                    }
                    None => scanned.push(Game {
                        id: format!("steam:{id}"),
                        source: "steam".into(),
                        name,
                        steam_appid: Some(id),
                        launch: format!("steam://rungameid/{id}"),
                        playtime_min: pt,
                        last_played: lp,
                        recent_min: rc,
                        ..Default::default()
                    }),
                }
            }
        }
    }
    {
        let old = st.lib.lock().unwrap();
        let by: HashMap<&str, &Game> = old.iter().map(|g| (g.id.as_str(), g)).collect();
        for g in scanned.iter_mut() {
            if let Some(o) = by.get(g.id.as_str()) {
                if !force {
                    keep_meta(g, o);
                }
                g.last_played = g.last_played.max(o.last_played);
            }
        }
    }
    // two Steam apps with the same name: the one without a store page is a companion app (tool, server, test build)
    {
        let key = |n: &str| n.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
        let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, g) in scanned.iter().enumerate().filter(|(_, g)| g.source == "steam" && !g.name.starts_with("Jeu Steam ")) {
            groups.entry(key(&g.name)).or_default().push(i);
        }
        for idx in groups.values().filter(|v| v.len() > 1) {
            let main = *idx.iter().max_by_key(|&&i| (scanned[i].cover.is_some(), scanned[i].tags.len(), scanned[i].playtime_min)).unwrap();
            let extras: Vec<usize> = idx.iter().copied().filter(|&i| i != main && scanned[i].cover.is_none()).collect();
            for i in extras {
                scanned[i].tags = vec!["Extra".into()];
            }
        }
    }
    // Valve's Steamworks test app (used by GodotSteam and dev builds): not a real game
    for g in scanned.iter_mut().filter(|g| g.steam_appid == Some(480)) {
        g.name = "Spacewar (test Steamworks)".into();
        g.tags = vec!["Logiciel".into()];
    }
    // playtime outside Steam: Epic's own counter (if connected), else what this app measured
    let epic_pt = accounts::epic_playtime(&http).await.unwrap_or_default();
    {
        let tracked = st.tracked.lock().unwrap();
        for g in scanned.iter_mut().filter(|g| g.source != "steam") {
            g.tracked_min = tracked.get(&g.id).copied().unwrap_or(0);
            let api = g.epic_app.as_ref().and_then(|a| epic_pt.get(a)).copied().unwrap_or(0);
            g.playtime_min = api.max(g.tracked_min);
        }
    }
    window::scanned();
    *st.lib.lock().unwrap() = scanned.clone();
    save(&st.dir.join("library.json"), &scanned);
    let _ = app.emit("library", &scanned);
    snapshot(&st);
    refresh_tray(app);

    let n = scanned.iter().filter(|g| !g.enriched).count();
    if n == 0 {
        return Ok(0);
    }
    let emit = |app: &AppHandle| {
        let l = app.state::<AppState>().lib.lock().unwrap().clone();
        let _ = app.emit("library", &l);
    };

    // 1. games from other stores → matching Steam appid
    let search: Vec<(String, String)> = scanned.iter().filter(|g| !g.enriched && g.steam_appid.is_none()).map(|g| (g.id.clone(), g.name.clone())).collect();
    let mut s = futures::stream::iter(search.into_iter().map(|(id, name)| {
        let c = http.clone();
        async move { (id, meta::search_steam(&c, &name).await) }
    }))
    .buffer_unordered(6);
    let mut found: HashMap<String, u32> = HashMap::new();
    while let Some((id, r)) = s.next().await {
        if let Some(a) = r {
            found.insert(id, a);
        }
    }
    drop(s);

    // 2. names, art, categories: one request per 100 apps
    let tags = meta::tag_names(&http).await;
    let ids: Vec<u32> = {
        let mut lib = st.lib.lock().unwrap();
        for g in lib.iter_mut() {
            if let Some(a) = found.get(&g.id) {
                g.steam_appid = Some(*a);
            }
        }
        let mut v: Vec<u32> = lib.iter().filter(|g| !g.enriched).filter_map(|g| g.steam_appid).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let mut infos = HashMap::new();
    let mut ok = true;
    for chunk in ids.chunks(100) {
        match meta::steam_batch(&http, chunk, &tags).await {
            Some(m) => infos.extend(m),
            None => ok = false,
        }
    }
    {
        let mut lib = st.lib.lock().unwrap();
        for g in lib.iter_mut().filter(|g| !g.enriched) {
            if let Some(i) = g.steam_appid.and_then(|a| infos.get(&a)) {
                meta::apply(g, i);
            }
        }
    }
    emit(app);

    // 2b. still unnamed (delisted apps, playtests): ask the community hub
    let unnamed: Vec<(String, u32)> = st.lib.lock().unwrap().iter().filter(|g| g.name.starts_with("Jeu Steam ")).filter_map(|g| Some((g.id.clone(), g.steam_appid?))).collect();
    let mut s = futures::stream::iter(unnamed.into_iter().map(|(id, a)| {
        let c = http.clone();
        async move { (id, meta::community_name(&c, a).await) }
    }))
    .buffer_unordered(4);
    while let Some((id, n)) = s.next().await {
        if let Some(n) = n {
            if let Some(g) = st.lib.lock().unwrap().iter_mut().find(|g| g.id == id) {
                if meta::is_test_name(&n) && !g.tags.iter().any(|t| t == "Démo") {
                    g.tags.insert(0, "Démo".into());
                }
                g.name = n;
            }
        }
    }
    drop(s);
    // no store page and no community name: delisted app or private playtest
    for g in st.lib.lock().unwrap().iter_mut().filter(|g| g.name.starts_with("Jeu Steam ") && !g.tags.iter().any(|t| t == "Démo")) {
        g.tags = vec!["Démo".into()];
    }
    // tools by name (editors, servers…)
    for g in st.lib.lock().unwrap().iter_mut().filter(|g| !g.enriched && meta::is_tool_name(&g.name)) {
        g.tags = vec!["Logiciel".into()];
    }
    // Epic / GOG: demos and betas by name
    for g in st.lib.lock().unwrap().iter_mut().filter(|g| !g.enriched && meta::is_test_name(&g.name) && !g.tags.iter().any(|t| t == "Démo")) {
        g.tags.insert(0, "Démo".into());
    }

    // 3. accent colour from each cover
    let covers: Vec<(String, String)> = st.lib.lock().unwrap().iter().filter(|g| !g.enriched).filter_map(|g| Some((g.id.clone(), g.cover.clone()?))).collect();
    let mut s = futures::stream::iter(covers.into_iter().map(|(id, url)| {
        let c = http.clone();
        async move {
            let acc = match meta::get_bytes(&c, &url).await {
                Some(b) => tauri::async_runtime::spawn_blocking(move || meta::accent(&b)).await.ok().flatten(),
                None => None,
            };
            (id, acc)
        }
    }))
    .buffer_unordered(8);
    let mut k = 0;
    while let Some((id, acc)) = s.next().await {
        if let Some((a, d)) = acc {
            if let Some(g) = st.lib.lock().unwrap().iter_mut().find(|g| g.id == id) {
                g.accent = Some(a);
                g.deep = Some(d);
            }
        }
        k += 1;
        if k % 40 == 0 {
            emit(app);
        }
    }
    drop(s);

    if ok {
        for g in st.lib.lock().unwrap().iter_mut() {
            g.enriched = true;
            g.meta_v = meta::META_V;
        }
    }
    emit(app);
    let l = st.lib.lock().unwrap().clone();
    save(&st.dir.join("library.json"), &l);
    Ok(n)
}

/// Hand-added .exe games run as admin unless turned off (some games need it); GOG games
/// (also started from their .exe) can opt in. Steam/Epic go through their launcher: never.
fn wants_admin(u: &User, g: &Game) -> bool {
    let exe = g.launch.to_lowercase();
    let can = (g.source == "pc" || g.source == "gog") && !g.launch.contains("://") && [".exe", ".lnk", ".bat"].iter().any(|e| exe.ends_with(e));
    can && u.admin_games.get(&g.id).copied().unwrap_or(g.source == "pc" && exe.ends_with(".exe"))
}

/// Vigie game mode across sessions: `--avant-jeu` when the first game is launched, `--apres-jeu`
/// when the last one closes, and only if a game was actually seen running (a game never seen, e.g.
/// started elsewhere than its folder, must not wake everything up mid-game after 240 s).
struct GameMode {
    active: std::sync::atomic::AtomicUsize,
    seen: std::sync::atomic::AtomicBool,
}
impl GameMode {
    const fn new() -> Self {
        GameMode { active: std::sync::atomic::AtomicUsize::new(0), seen: std::sync::atomic::AtomicBool::new(false) }
    }
    /// A session starts; true = send `--avant-jeu`.
    fn start(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        if self.active.fetch_add(1, SeqCst) == 0 {
            self.seen.store(false, SeqCst);
            return true;
        }
        false
    }
    /// The game of a session was seen running.
    fn seen(&self) {
        self.seen.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    /// A session ends (seen or not); true = send `--apres-jeu`.
    fn end(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let mut n = self.active.load(SeqCst);
        loop {
            if n == 0 {
                return false;
            }
            match self.active.compare_exchange(n, n - 1, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(now) => n = now,
            }
        }
        n == 1 && self.seen.swap(false, SeqCst)
    }
}
static GAME_SESSIONS: GameMode = GameMode::new();

/// Runs a Vigie command in the background (never awaited) and shows its one-line summary.
fn vigie_bg(app: &AppHandle, args: Vec<String>, timeout_s: u64) {
    let app = app.clone();
    std::thread::spawn(move || {
        let st = app.state::<AppState>();
        let u = user(&st);
        let Some(exe) = vigie::find(u.vigie_path.as_deref()) else { return };
        // never pass a flag this Vigie does not declare (an old one would open its window)
        if args[0] == "--couper-dev" && !vigie::caps(&exe).dev_kill {
            return;
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let Some(out) = vigie::run(&exe, &argv, std::time::Duration::from_secs(timeout_s)) else { return };
        let Some(msg) = out.lines().map(str::trim).filter(|l| !l.is_empty()).last().map(str::to_string) else { return };
        let _ = app.emit("vigie", serde_json::json!({ "arg": &args[0], "msg": msg }));
        if !focused(&app) && u.notify {
            notify(&app, "Lookout", &msg);
        }
    });
}

fn focused(app: &AppHandle) -> bool {
    app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false)
}

/// A message for the user: in the window (event `tell`), and as a notification when it is not in front.
fn tell(app: &AppHandle, kind: &str, msg: &str) {
    let _ = app.emit("tell", serde_json::json!({ "kind": kind, "msg": msg }));
    if !focused(app) {
        notify(app, "Ultimate", msg);
    }
}

fn game_mode_on(app: &AppHandle) -> bool {
    let u = user(&app.state::<AppState>());
    u.game_mode && vigie::find(u.vigie_path.as_deref()).map(|e| vigie::caps(&e).game_mode).unwrap_or(false)
}

/// Before running a hand-added exe as admin: has it changed since it was added (or last confirmed)?
/// Ok = go; Err("exe-changed") = ask the user first (Ultimate shows a confirmation, then calls
/// `launch` again with `confirm`). A confirmed or first-seen fingerprint is saved.
fn check_admin_exe(st: &AppState, g: &Game, confirm: bool) -> Result<(), String> {
    let now = exe_fingerprint(&g.launch);
    if g.source == "pc" {
        // hand-added (.exe, .bat, .lnk): fingerprint taken when the game was added
        let mut list = customs(st);
        let Some(c) = list.iter_mut().find(|c| c.id == g.id) else { return Ok(()) };
        if c.fp.is_some() && c.fp != now && !confirm {
            return Err("exe-changed".into());
        }
        if c.fp != now {
            c.fp = now;
            save(&st.dir.join("custom.json"), &list);
        }
    } else {
        // GOG (opt-in): fingerprint taken the first time it is run as admin
        let mut u = user(st);
        let known = u.admin_fp.get(&g.id).cloned();
        if known.is_some() && known != now && !confirm {
            return Err("exe-changed".into());
        }
        if known != now {
            match &now { Some(f) => u.admin_fp.insert(g.id.clone(), f.clone()), None => u.admin_fp.remove(&g.id) };
            save(&user_path(st), &u);
        }
    }
    Ok(())
}

#[tauri::command]
async fn launch(app: AppHandle, id: String, confirm: Option<bool>) -> Result<(), String> {
    play(app, id, confirm.unwrap_or(false)).await
}

async fn play(app: AppHandle, id: String, confirm: bool) -> Result<(), String> {
    let st = app.state::<AppState>();
    let g = st.lib.lock().unwrap().iter().find(|g| g.id == id).cloned().ok_or("Jeu introuvable")?;
    if !vigie::allowed(std::path::Path::new(&g.launch)) {
        return Err("Mode test : lancement bloqué hors du bac à sable".into());
    }
    let admin = wants_admin(&user(&st), &g);
    if admin {
        check_admin_exe(&st, &g, confirm)?;
    }
    let target = g.launch.clone();
    // off the main thread: the UAC prompt blocks ShellExecuteEx until it is answered
    tauri::async_runtime::spawn_blocking(move || if admin { win::run_as_admin(&target) } else { open_target(&target) })
        .await
        .map_err(|e| e.to_string())??;
    let Some(dir) = g.install_path.filter(|_| g.installed) else { return Ok(()) };
    let exe = g.launch.to_lowercase();
    // a hand-added shortcut (.lnk, .url, .bat) says nothing about where the game runs: not followed
    if g.source == "pc" && !exe.ends_with(".exe") {
        return Ok(());
    }
    let game_mode = tauri::async_runtime::spawn_blocking({ let app = app.clone(); move || game_mode_on(&app) }).await.unwrap_or(false);
    let session = sessions::Session {
        id,
        dir: Some(sessions::folder(&dir)),
        exe: (g.source == "pc").then_some(exe),
        count: g.source != "steam", // Steam counts its own time
        game_mode,
        ..Default::default()
    };
    if sessions::launched(session, !g.launch.contains("://")) && game_mode && GAME_SESSIONS.start() {
        vigie_bg(&app, vec!["--avant-jeu".into()], 45);
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VigieStatus {
    found: bool,
    path: Option<String>,
    caps: vigie::Caps,
}

#[tauri::command]
async fn vigie_status(app: AppHandle) -> VigieStatus {
    let u = user(&app.state::<AppState>());
    tauri::async_runtime::spawn_blocking(move || {
        let exe = vigie::find(u.vigie_path.as_deref());
        let caps = exe.as_deref().map(vigie::caps).unwrap_or_default();
        VigieStatus { found: exe.is_some(), path: exe.map(|p| p.to_string_lossy().to_string()), caps }
    }).await.unwrap_or(VigieStatus { found: false, path: None, caps: Default::default() })
}

/// Dev servers, Docker, WSL currently running, as reported by `Vigie --etat-dev`. None when
/// Vigie is absent, too old or slower than 1.5 s.
#[tauri::command]
async fn dev_state(app: AppHandle) -> Option<serde_json::Value> {
    let u = user(&app.state::<AppState>());
    tauri::async_runtime::spawn_blocking(move || {
        let exe = vigie::find(u.vigie_path.as_deref())?;
        if !vigie::caps(&exe).dev_state {
            return None;
        }
        let mut v = vigie::parse_dev_state(&vigie::run(&exe, &["--etat-dev"], std::time::Duration::from_millis(1500))?)?;
        let own = own_dev_servers(&mut v);
        OWN_DEV_SERVER.store(own, std::sync::atomic::Ordering::Relaxed);
        Some(v)
    }).await.ok().flatten()
}

/// A dev build of Ultimate runs from its own vite server (`npm run tauri dev`): never offer to cut
/// it. Its items are removed from the list (release builds: nothing to remove).
static OWN_DEV_SERVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn own_dev_servers(v: &mut serde_json::Value) -> bool {
    if !cfg!(debug_assertions) {
        return false;
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let Some(items) = v.get_mut("items").and_then(|i| i.as_array_mut()) else { return false };
    let before = items.len();
    items.retain(|it| it.get("projet").and_then(|p| p.as_str()).map(|p| p.to_lowercase().trim_end_matches('\\') != root).unwrap_or(true));
    let removed = items.len() != before;
    let total: u64 = items.iter().filter_map(|it| it.get("ram_mo").and_then(|r| r.as_u64())).sum();
    v["total_mo"] = total.into();
    removed
}

/// RAM this game needs and what is missing now, from Vigie (`--memoire-jeu <exe>`), when Vigie
/// knows the game's peak and some memory is missing. None otherwise (absent, old, unknown game…).
#[tauri::command]
async fn game_memory(app: AppHandle, id: String) -> Option<serde_json::Value> {
    let st = app.state::<AppState>();
    let g = st.lib.lock().unwrap().iter().find(|g| g.id == id).cloned()?;
    // hand-added games: their exe; Steam / Epic / GOG: their install folder (newer Vigie only)
    let exe_target = (g.source == "pc" && g.launch.to_lowercase().ends_with(".exe")).then(|| g.launch.clone());
    let dir_target = g.install_path.clone().filter(|_| g.installed && g.source != "pc");
    let u = user(&st);
    tauri::async_runtime::spawn_blocking(move || {
        let exe = vigie::find(u.vigie_path.as_deref())?;
        let caps = vigie::caps(&exe);
        let target = match (exe_target, dir_target) {
            (Some(e), _) if caps.game_memory => e,
            (None, Some(d)) if caps.game_memory_dir => d,
            _ => return None,
        };
        vigie::parse_game_memory(&vigie::run(&exe, &["--memoire-jeu", &target], std::time::Duration::from_millis(1500))?)
    }).await.ok().flatten()
}

/// "Tout couper": `Vigie --couper-dev`, detached; its summary arrives later as a "vigie" event.
/// With a recent Vigie, only the items shown (`keys`, the `cle` of `--etat-dev`) are stopped: a
/// server started after the card was shown is never touched, and the dev build's own Vite server
/// (removed from the list) neither. Older Vigie: everything, or Docker and WSL only in a dev build.
#[tauri::command]
fn dev_kill(app: AppHandle, keys: Option<Vec<String>>) {
    let st = app.state::<AppState>();
    let u = user(&st);
    let only = vigie::find(u.vigie_path.as_deref()).map(|e| vigie::caps(&e).dev_kill_only).unwrap_or(false);
    let keys: Vec<String> = keys.unwrap_or_default().into_iter().filter(|k| !k.is_empty() && !k.contains(',')).collect();
    let args: Vec<String> = if only && !keys.is_empty() {
        vec!["--couper-dev".into(), "--seulement".into(), keys.join(",")]
    } else if OWN_DEV_SERVER.load(std::sync::atomic::Ordering::Relaxed) {
        vec!["--couper-dev".into(), "--docker".into(), "--wsl".into()]
    } else {
        vec!["--couper-dev".into()]
    };
    vigie_bg(&app, args, 60);
}

// ---------- recommended settings (U6): hardware and the game's current settings ----------

/// The PC, from the `hw.json` cache when there is one (instant); a fresh detection runs in the
/// background and emits "hw" if something changed (new card, other display mode).
#[tauri::command]
async fn hw_info(app: AppHandle) -> hw::Hw {
    let path = app.state::<AppState>().dir.join("hw.json");
    let cached: hw::Hw = load(&path);
    if cached.width == 0 {
        let h = tauri::async_runtime::spawn_blocking(hw::detect).await.unwrap_or_default();
        save(&path, &h);
        return h;
    }
    let app2 = app.clone();
    let old = cached.clone();
    std::thread::spawn(move || {
        let h = hw::detect();
        if h != old && h.width > 0 {
            save(&path, &h);
            let _ = app2.emit("hw", &h);
        }
    });
    cached
}

/// Current settings of a game with a known config file, and Ultimate's newest backup of it.
/// `format` comes from the game's sheet; the path is resolved here, never taken from the front.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GameSettings {
    values: HashMap<String, serde_json::Value>,
    /// newest backup made by Ultimate (file name), for "Restore"
    backup: Option<String>,
}

#[tauri::command]
fn game_settings(format: String) -> Option<GameSettings> {
    let file = match format.as_str() { "cp2077" => gameconf::cp2077_path()?, _ => return None };
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&file).ok()?).ok()?;
    let backup = gameconf::backups(&file).first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
    Some(GameSettings { values: gameconf::cp2077_flat(&v), backup })
}

/// Writes the recommended values (known keys and accepted values only), after a timestamped
/// backup next to the file. Refused while the game runs: it would overwrite the file on exit.
#[tauri::command]
async fn apply_settings(format: String, values: HashMap<String, serde_json::Value>) -> Result<gameconf::Applied, String> {
    if format != "cp2077" {
        return Err("Jeu non pris en charge".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        if gameconf::cp2077_running() {
            return Err("game-running".to_string());
        }
        gameconf::apply_file(&gameconf::cp2077_path().ok_or("Dossier introuvable")?, &values)
    }).await.map_err(|e| e.to_string())?
}

/// Puts Ultimate's newest backup back.
#[tauri::command]
async fn restore_settings(format: String) -> Result<String, String> {
    if format != "cp2077" {
        return Err("Jeu non pris en charge".into());
    }
    tauri::async_runtime::spawn_blocking(|| {
        if gameconf::cp2077_running() {
            return Err("game-running".to_string());
        }
        gameconf::restore_file(&gameconf::cp2077_path().ok_or("Dossier introuvable")?)
    }).await.map_err(|e| e.to_string())?
}

/// Palette « Rendre le mode jeu » : `Vigie --apres-jeu` now, for a session whose game was never
/// seen (that case does not wake the apps up by itself).
#[tauri::command]
fn game_mode_end(app: AppHandle) {
    vigie_bg(&app, vec!["--apres-jeu".into()], 30);
}

/// Test sandbox folder (`ULTIMATE_TEST_SANDBOX`), None in normal use. Automated tests refuse to
/// run without it.
#[tauri::command]
fn test_mode() -> Option<String> {
    vigie::sandbox().map(|p| p.to_string_lossy().to_string())
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Accounts {
    steam_key: bool,
    steam_id: Option<String>,
    epic: Option<String>,
}

#[tauri::command]
fn accounts_status() -> Accounts {
    Accounts {
        steam_key: accounts::secret("steam_key").is_some(),
        steam_id: scan::steam_id().map(|i| i.to_string()),
        epic: accounts::secret("epic_refresh").map(|_| accounts::secret("epic_name").unwrap_or_else(|| "Compte Epic".into())),
    }
}

#[tauri::command]
async fn set_steam_key(app: AppHandle, key: String) -> Result<(), String> {
    let key = key.trim().to_string();
    if key.is_empty() {
        accounts::set_secret("steam_key", "");
        return Ok(());
    }
    if key.len() != 32 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Une clé Steam fait 32 caractères (chiffres et lettres A-F).".into());
    }
    let sid = scan::steam_id().ok_or("Compte Steam local introuvable")?;
    let http = app.state::<AppState>().http.clone();
    accounts::steam_owned(&http, &key, sid).await.ok_or("Steam refuse cette clé, ou ton profil est privé.")?;
    accounts::set_secret("steam_key", &key);
    Ok(())
}

#[tauri::command]
fn epic_login() -> Result<(), String> {
    open_target(accounts::EPIC_LOGIN)
}

#[tauri::command]
async fn epic_connect(app: AppHandle, code: String) -> Result<String, String> {
    let http = app.state::<AppState>().http.clone();
    accounts::epic_connect(&http, &code).await
}

#[tauri::command]
fn epic_disconnect() {
    accounts::epic_disconnect();
}

#[tauri::command]
fn get_achsum(st: State<AppState>) -> HashMap<String, [usize; 2]> {
    st.achsum.lock().unwrap().clone()
}

async fn game_achievements(http: &reqwest::Client, g: &Game) -> accounts::AchList {
    let none = |n: &str| accounts::AchList { unlocked: 0, total: 0, list: vec![], note: Some(n.into()) };
    if let Some(ns) = g.epic_ns.as_ref().filter(|_| g.source == "epic") {
        return accounts::epic_achievements(http, ns).await;
    }
    if g.source != "steam" {
        return none("Aucun");
    }
    match (g.steam_appid, accounts::secret("steam_key"), scan::steam_id()) {
        (Some(a), Some(k), Some(sid)) => accounts::steam_achievements(http, &k, sid, a).await,
        _ => none("Clé Steam requise"),
    }
}

/// Records a game's achievement summary. Returns true if it changed.
fn put_sum(app: &AppHandle, id: &str, l: &accounts::AchList) -> bool {
    if l.total == 0 {
        return false;
    }
    let st = app.state::<AppState>();
    let mut m = st.achsum.lock().unwrap();
    m.insert(id.to_string(), [l.unlocked, l.total]) != Some([l.unlocked, l.total])
}

/// Saves and tells the interface (once per batch, not once per game).
fn flush_sums(app: &AppHandle) {
    let st = app.state::<AppState>();
    let m = st.achsum.lock().unwrap().clone();
    save(&st.dir.join("achsum.json"), &m);
    let _ = app.emit("achsum", &m);
}

fn store_sum(app: &AppHandle, id: &str, l: &accounts::AchList) {
    if put_sum(app, id, l) {
        flush_sums(app);
    }
}

#[tauri::command]
async fn achievements(app: AppHandle, id: String) -> Result<accounts::AchList, String> {
    let st = app.state::<AppState>();
    let g = st.lib.lock().unwrap().iter().find(|g| g.id == id).cloned().ok_or("Jeu introuvable")?;
    let http = st.http.clone();
    let l = game_achievements(&http, &g).await;
    store_sum(&app, &id, &l);
    Ok(l)
}

/// Background pass filling the achievement summary of every played game.
#[tauri::command]
async fn sync_achievements(app: AppHandle) -> Result<(), String> {
    let st = app.state::<AppState>();
    {
        let mut b = st.ach_busy.lock().unwrap();
        if *b {
            return Ok(());
        }
        *b = true;
    }
    let steam_ok = accounts::secret("steam_key").is_some();
    let epic_ok = accounts::secret("epic_refresh").is_some();
    let todo: Vec<Game> = st.lib.lock().unwrap().iter().filter(|g| {
        (g.source == "steam" && steam_ok && g.playtime_min > 0) || (g.source == "epic" && epic_ok && g.epic_ns.is_some())
    }).cloned().collect();
    let http = st.http.clone();
    let mut s = futures::stream::iter(todo.into_iter().map(|g| {
        let c = http.clone();
        async move {
            let l = game_achievements(&c, &g).await;
            (g.id, l)
        }
    }))
    .buffer_unordered(4);
    // only changed summaries count, and the interface hears about them in batches
    let (mut pending, mut last) = (0usize, std::time::Instant::now());
    while let Some((id, l)) = s.next().await {
        if put_sum(&app, &id, &l) {
            pending += 1;
        }
        if pending > 0 && (pending >= 40 || last.elapsed() > std::time::Duration::from_secs(4)) {
            flush_sums(&app);
            pending = 0;
            last = std::time::Instant::now();
        }
    }
    if pending > 0 {
        flush_sums(&app);
    }
    *st.ach_busy.lock().unwrap() = false;
    Ok(())
}

#[tauri::command]
fn open_folder(st: State<AppState>, id: String) -> Result<(), String> {
    let p = st.lib.lock().unwrap().iter().find(|g| g.id == id).and_then(|g| g.install_path.clone()).ok_or("Dossier inconnu")?;
    std::process::Command::new("explorer").arg(p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    let ok = ["https://", "steam://", "com.epicgames.launcher://", "goggalaxy://"].iter().any(|p| url.starts_with(p));
    if !ok {
        return Err("Lien refusé".into());
    }
    open_target(&url)
}

#[tauri::command]
async fn news(app: AppHandle, appid: u32) -> Result<serde_json::Value, String> {
    let http = app.state::<AppState>().http.clone();
    Ok(serde_json::to_value(meta::news(&http, appid).await).unwrap_or_default())
}

#[tauri::command]
async fn free_games(app: AppHandle) -> Result<serde_json::Value, String> {
    let http = app.state::<AppState>().http.clone();
    Ok(serde_json::to_value(meta::epic_free(&http).await).unwrap_or_default())
}

#[tauri::command]
fn get_memos(st: State<AppState>) -> HashMap<String, String> {
    st.memos.lock().unwrap().clone()
}

#[tauri::command]
fn set_memo(st: State<AppState>, id: String, text: String) {
    let mut m = st.memos.lock().unwrap();
    if text.trim().is_empty() {
        m.remove(&id);
    } else {
        m.insert(id, text);
    }
    save(&st.dir.join("memos.json"), &*m);
}

#[tauri::command]
fn set_wallpaper(st: State<AppState>, data_url: String) -> Result<(), String> {
    use base64::Engine;
    let _ = fs::remove_file(st.dir.join("wallpaper.txt"));
    for e in fs::read_dir(&st.dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("wallpaper") {
            let _ = fs::remove_file(e.path());
        }
    }
    if data_url.is_empty() {
        return Ok(());
    }
    let p = st.dir.join(format!("wallpaper-{}.jpg", now()));
    let (head, data) = data_url.split_once(',').ok_or("Image invalide")?;
    if !head.starts_with("data:image/") {
        return Err("Ce fichier n'est pas une image.".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
    image::load_from_memory(&bytes).map_err(|_| "Format d'image non pris en charge (JPG, PNG, WebP…)".to_string())?;
    fs::write(&p, bytes).map_err(|e| e.to_string())?;
    Ok(())
}

/// Dominant colours of a local picture (custom wallpaper): [accent, deep].
#[tauri::command]
async fn image_accent(path: String) -> Option<[String; 2]> {
    let bytes = fs::read(&path).ok()?;
    tauri::async_runtime::spawn_blocking(move || meta::accent(&bytes)).await.ok().flatten().map(|(a, d)| [a, d])
}

#[tauri::command]
fn get_wallpaper(st: State<AppState>) -> Option<String> {
    fs::read_dir(&st.dir).ok()?.flatten()
        .filter(|e| { let n = e.file_name().to_string_lossy().to_string(); n.starts_with("wallpaper-") && n.ends_with(".jpg") })
        .map(|e| e.path().to_string_lossy().to_string())
        .max()
}

// ---------- user data (collections, favourites, hidden, settings) ----------

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Coll {
    name: String,
    color: String,
    ids: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    collections: Vec<Coll>,
    favorites: Vec<String>,
    hidden: Vec<String>,
    close_to_tray: bool,
    autostart: bool,
    notify: bool,
    auto_backup: bool,
    backup_dir: Option<String>,
    seen_free: Vec<String>,
    seen_deals: Vec<String>,
    /// Letterboxd-style ratings: id -> { stars (0.5..5), heart, review, date }
    ratings: HashMap<String, serde_json::Value>,
    update_url: Option<String>,
    lang: String,
    /// Vigie game mode (`--avant-jeu` / `--apres-jeu`) around each session
    game_mode: bool,
    /// warn about dev servers / Docker / WSL before playing (needs `Vigie --etat-dev`)
    dev_guard: bool,
    /// Lookout.exe / Vigie.exe (or its folder), tried before the usual folders (see vigie::find)
    vigie_path: Option<String>,
    /// per-game "run as admin" override (default: on for hand-added .exe)
    admin_games: HashMap<String, bool>,
    /// recommended settings, per game: { slider: 0..4, target: FPS }
    tuning: HashMap<String, serde_json::Value>,
    /// fingerprint of the exe of games run as admin outside the hand-added ones (GOG)
    admin_fp: HashMap<String, String>,
    /// "What to play?": games never to suggest again, and whether not installed games may be suggested
    pick_skip: Vec<String>,
    pick_uninstalled: bool,
    /// free the window's memory while a game runs
    close_in_game: bool,
    /// id -> { s: playing | done | paused | dropped | endless, at: unix seconds }
    status: HashMap<String, serde_json::Value>,
    /// saved views of the library (filters and sort), as the page wrote them
    views: Vec<serde_json::Value>,
    /// default copy of games owned on several stores
    pref_copies: Vec<String>,
    /// copies the user wants apart
    split_copies: Vec<String>,
    /// "play next", in order, and hours a week to plan with (None: measured)
    queue: Vec<String>,
    week_hours: Option<f64>,
}
/// Language when none was picked in Settings: the Windows regional format first (a PC can have an
/// English interface and French formats), then the interface language, then English.
fn system_lang() -> &'static str {
    use windows_sys::Win32::Globalization::{GetUserDefaultLocaleName, GetUserDefaultUILanguage};
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
    // SAFETY: the buffer and its length match; the returned length includes the final NUL
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    let locale = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
    // SAFETY: no arguments, returns a LANGID
    pick_lang(&locale, unsafe { GetUserDefaultUILanguage() })
}
/// `locale`: "fr-FR", "en-US"… `ui`: a LANGID, whose low 10 bits are the language.
fn pick_lang(locale: &str, ui: u16) -> &'static str {
    match locale.split(['-', '_']).next() {
        Some("fr") => "fr",
        Some("en") => "en",
        _ if ui & 0x3ff == 0x0c => "fr",
        _ => "en",
    }
}
impl Default for User {
    fn default() -> Self {
        User { collections: vec![], favorites: vec![], hidden: vec![], close_to_tray: true, autostart: false, notify: true, auto_backup: true, backup_dir: None, seen_free: vec![], seen_deals: vec![], ratings: HashMap::new(), update_url: None, lang: system_lang().into(), game_mode: true, dev_guard: true, vigie_path: None, admin_games: HashMap::new(), tuning: HashMap::new(), admin_fp: HashMap::new(), pick_skip: vec![], pick_uninstalled: false, close_in_game: true, status: HashMap::new(), views: vec![], pref_copies: vec![], split_copies: vec![], queue: vec![], week_hours: None }
    }
}

fn user_path(st: &AppState) -> PathBuf {
    st.dir.join("user.json")
}
fn user(st: &AppState) -> User {
    load(&user_path(st))
}

#[tauri::command]
fn get_user(st: State<AppState>) -> User {
    let mut u = user(&st);
    u.autostart = autostart_on();
    u
}

#[tauri::command]
fn set_user(app: AppHandle, st: State<AppState>, mut u: User) -> Result<(), String> {
    let old = user(&st);
    u.seen_free = old.seen_free;
    u.seen_deals = old.seen_deals;
    u.admin_fp = old.admin_fp; // kept on the Rust side only
    accounts::FR.store(u.lang == "fr", std::sync::atomic::Ordering::Relaxed);
    save(&user_path(&st), &u);
    if u.lang != old.lang {
        refresh_tray(&app);
    }
    // the registry is only touched when the choice changes; a failure there loses nothing else
    if u.autostart != autostart_on() {
        set_autostart(u.autostart)?;
    }
    Ok(())
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn autostart_on() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN_KEY).and_then(|k| k.get_value::<String, _>("Ultimate")).is_ok()
}

fn set_autostart(on: bool) -> Result<(), String> {
    use winreg::{enums::{HKEY_CURRENT_USER, KEY_SET_VALUE}, RegKey};
    let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE).map_err(|e| e.to_string())?;
    let _ = k.delete_value("Launcher"); // old name
    if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        k.set_value("Ultimate", &format!("\"{}\" --hidden", exe.display())).map_err(|e| e.to_string())
    } else {
        let _ = k.delete_value("Ultimate");
        Ok(())
    }
}

// ---------- history (daily playtime snapshots, for stats) ----------

fn snapshot(st: &AppState) {
    let p = st.dir.join("history.json");
    let mut h: std::collections::BTreeMap<String, HashMap<String, u64>> = load(&p);
    let today: HashMap<String, u64> = st.lib.lock().unwrap().iter().filter(|g| g.playtime_min > 0).map(|g| (g.id.clone(), g.playtime_min)).collect();
    let day = activity::today();
    if h.get(&day) == Some(&today) {
        return; // nothing new: no write
    }
    let last: HashMap<String, u64> = st.lib.lock().unwrap().iter().map(|g| (g.id.clone(), g.last_played)).collect();
    activity::snapshot(&st.dir, h.iter().next_back(), &today, |id| last.get(id).filter(|t| **t > 0).map(|t| activity::local_day(*t)));
    h.insert(day, today);
    while h.len() > 400 {
        let k = h.keys().next().cloned().unwrap();
        h.remove(&k);
    }
    save(&p, &h);
}

#[tauri::command]
fn get_activity(st: State<AppState>) -> activity::Days {
    activity::days(&st.dir)
}

// ---------- Steam social & store ----------

fn steam_creds() -> Result<(String, u64), String> {
    let k = accounts::secret("steam_key").ok_or("Ajoute ta clé Steam dans les Paramètres.")?;
    let s = scan::steam_id().ok_or("Compte Steam introuvable")?;
    Ok((k, s))
}

#[tauri::command]
async fn friends(app: AppHandle) -> Result<serde_json::Value, String> {
    let (k, s) = steam_creds()?;
    let http = app.state::<AppState>().http.clone();
    Ok(serde_json::to_value(extra::friends(&http, &k, s).await?).unwrap_or_default())
}

#[tauri::command]
async fn wishlist(app: AppHandle) -> Result<serde_json::Value, String> {
    let (k, s) = steam_creds()?;
    let http = app.state::<AppState>().http.clone();
    Ok(serde_json::to_value(extra::wishlist(&http, &k, s).await?).unwrap_or_default())
}

#[tauri::command]
async fn steam_free_games(app: AppHandle) -> Result<serde_json::Value, String> {
    let http = app.state::<AppState>().http.clone();
    Ok(serde_json::to_value(extra::steam_free(&http).await).unwrap_or_default())
}

#[tauri::command]
async fn gog_free_games(app: AppHandle) -> Result<serde_json::Value, String> {
    let http = app.state::<AppState>().http.clone();
    Ok(serde_json::to_value(extra::gog_free(&http).await).unwrap_or_default())
}

#[tauri::command]
fn screenshots(st: State<AppState>, id: String) -> Vec<String> {
    let appid = st.lib.lock().unwrap().iter().find(|g| g.id == id).and_then(|g| if g.source == "steam" { g.steam_appid } else { None });
    match appid {
        Some(a) => extra::screenshots(scan::steam_root(), scan::steam_account(), a),
        None => vec![],
    }
}

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    // only screenshots (images): never a way to run something through explorer
    let image = p.extension().and_then(|e| e.to_str()).map(|e| ["jpg", "jpeg", "png", "webp", "gif", "bmp"].contains(&e.to_lowercase().as_str())).unwrap_or(false);
    if !image || !p.is_file() {
        return Err("Fichier introuvable".into());
    }
    std::process::Command::new("explorer").arg(&p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

// ---------- save backups ----------

fn backup_dir(st: &AppState) -> PathBuf {
    user(st).backup_dir.map(PathBuf::from).unwrap_or_else(|| {
        let docs = saves::documents().or_else(|| std::env::var("USERPROFILE").ok().map(|h| PathBuf::from(h).join("Documents"))).unwrap_or_else(|| st.dir.clone());
        docs.join("Ultimate - Sauvegardes")
    })
}

async fn backup_game(app: &AppHandle, g: &Game) -> Result<(u64, PathBuf), String> {
    let st = app.state::<AppState>();
    let m = saves::manifest(&st.http.clone(), &st.dir).await?;
    let dest = backup_dir(&st);
    let (name, appid, base) = (g.name.clone(), g.steam_appid, g.install_path.clone());
    tauri::async_runtime::spawn_blocking(move || saves::backup(&m, &dest, &name, appid, base.as_deref())).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn backup_save(app: AppHandle, id: String) -> Result<String, String> {
    let g = app.state::<AppState>().lib.lock().unwrap().iter().find(|g| g.id == id).cloned().ok_or("Jeu introuvable")?;
    let (n, p) = backup_game(&app, &g).await?;
    Ok(format!("{n} → {}", p.display()))
}

#[tauri::command]
fn open_backups(st: State<AppState>) -> Result<(), String> {
    let d = backup_dir(&st);
    let _ = fs::create_dir_all(&d);
    std::process::Command::new("explorer").arg(d).spawn().map(|_| ()).map_err(|e| e.to_string())
}

// ---------- background: free games & deals notifications ----------

fn notify(app: &AppHandle, title: &str, body: &str) {
    use tauri_plugin_notification::NotificationExt;
    if vigie::sandbox().is_some() {
        return; // automated tests never show anything outside the app
    }
    let _ = app.notification().builder().title(title).body(body).show();
}

fn keep_last<T>(v: &mut Vec<T>, n: usize) {
    if v.len() > n {
        v.drain(..v.len() - n);
    }
}

async fn watch_deals(app: AppHandle) {
    loop {
        let st = app.state::<AppState>();
        let mut u = user(&st);
        if u.notify {
            let http = st.http.clone();
            let mut new_free = Vec::new();
            if let Ok(v) = serde_json::to_value(meta::epic_free(&http).await) {
                for f in v.as_array().into_iter().flatten() {
                    if f.get("upcoming").and_then(|x| x.as_bool()) == Some(false) {
                        let t = f.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        if !t.is_empty() && !u.seen_free.contains(&format!("epic:{t}")) {
                            u.seen_free.push(format!("epic:{t}"));
                            new_free.push(format!("{t} (Epic)"));
                        }
                    }
                }
            }
            for d in extra::steam_free(&http).await {
                let k = format!("steam:{}", d.appid);
                if !u.seen_free.contains(&k) {
                    u.seen_free.push(k);
                    new_free.push(format!("{} (Steam)", d.name));
                }
            }
            if let Ok(v) = serde_json::to_value(extra::gog_free(&http).await) {
                for f in v.as_array().into_iter().flatten() {
                    let t = f.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if !t.is_empty() && !u.seen_free.contains(&format!("gog:{t}")) {
                        u.seen_free.push(format!("gog:{t}"));
                        new_free.push(format!("{t} (GOG)"));
                    }
                }
            }
            if !new_free.is_empty() {
                notify(&app, if u.lang == "fr" { "Jeux gratuits" } else { "Free games" }, &new_free.join(", "));
            }
            if let Ok((k, s)) = steam_creds() {
                if let Ok(w) = extra::wishlist(&http, &k, s).await {
                    let hot: Vec<_> = w.iter().filter(|d| d.discount >= 20 && !u.seen_deals.contains(&format!("{}:{}", d.appid, d.discount))).collect();
                    if !hot.is_empty() {
                        let names: Vec<String> = hot.iter().take(4).map(|d| format!("{} -{} %", d.name, d.discount)).collect();
                        notify(&app, if u.lang == "fr" { "Promos" } else { "Deals" }, &names.join(", "));
                        for d in hot {
                            u.seen_deals.push(format!("{}:{}", d.appid, d.discount));
                        }
                    }
                }
            }
            // keep the most recent ones (the oldest are at the front)
            keep_last(&mut u.seen_free, 500);
            keep_last(&mut u.seen_deals, 1000);
            let mut cur = user(&st);
            cur.seen_free = u.seen_free;
            cur.seen_deals = u.seen_deals;
            save(&user_path(&st), &cur);
        }
        tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
    }
}

// ---------- games added by hand (.exe) ----------

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Custom {
    id: String,
    name: String,
    exe: String,
    steam_appid: Option<u32>,
    /// size and date of the exe when it was added (or last confirmed): run as admin asks again
    /// if the file changed since
    fp: Option<String>,
}

/// Size and modification time of a file: cheap, and enough to notice a replaced exe.
fn exe_fingerprint(path: &str) -> Option<String> {
    let m = fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{}:{t}", m.len()))
}

fn customs(st: &AppState) -> Vec<Custom> {
    load(&st.dir.join("custom.json"))
}

fn custom_games(st: &AppState) -> Vec<Game> {
    customs(st).into_iter().map(|c| {
        let dir = PathBuf::from(&c.exe).parent().map(|p| p.to_string_lossy().to_string());
        Game {
            id: c.id,
            source: "pc".into(),
            name: c.name,
            steam_appid: c.steam_appid,
            launch: c.exe.clone(),
            install_path: dir,
            installed: PathBuf::from(&c.exe).exists(),
            ..Default::default()
        }
    }).collect()
}

/// Nice default name from the file: "D:\Games\Hollow Knight\hollow_knight.exe" -> "Hollow Knight".
fn guess_name(exe: &str) -> String {
    let p = PathBuf::from(exe);
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let generic = ["game", "launcher", "start", "play", "main", "app", "client", "win64", "shipping"];
    let low = stem.to_lowercase();
    let pick = if generic.iter().any(|g| low == *g || low.ends_with("-win64-shipping") || low.starts_with("unitycrash")) {
        p.parent().and_then(|d| d.file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or(stem)
    } else {
        stem
    };
    let spaced: String = pick.replace(['_', '.'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    // "HollowKnight" -> "Hollow Knight"
    let mut out = String::new();
    let mut prev_lower = false;
    for ch in spaced.chars() {
        if ch.is_uppercase() && prev_lower {
            out.push(' ');
        }
        prev_lower = ch.is_lowercase();
        out.push(ch);
    }
    out
}

#[tauri::command]
async fn add_custom(app: AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (title, filter) = if accounts::fr() { ("Choisir le jeu à ajouter", "Jeux et raccourcis") } else { ("Pick a game to add", "Games and shortcuts") };
    let picked = app.dialog().file().set_title(title).add_filter(filter, &["exe", "lnk", "url", "bat"]).blocking_pick_file();
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else { return Ok(None) };
    let exe = path.to_string_lossy().to_string();
    let st = app.state::<AppState>();
    let mut list = customs(&st);
    if let Some(c) = list.iter().find(|c| c.exe.eq_ignore_ascii_case(&exe)) {
        return Ok(Some(c.id.clone()));
    }
    let name = guess_name(&exe);
    let appid = meta::search_steam(&st.http.clone(), &name).await;
    let id = format!("pc:{:x}", exe.to_lowercase().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3)));
    let fp = exe_fingerprint(&exe);
    list.push(Custom { id: id.clone(), name, exe, steam_appid: appid, fp });
    save(&st.dir.join("custom.json"), &list);
    Ok(Some(id))
}

#[tauri::command]
fn update_custom(st: State<AppState>, id: String, name: String, steam_appid: Option<u32>) -> Result<(), String> {
    let mut list = customs(&st);
    let c = list.iter_mut().find(|c| c.id == id).ok_or("Jeu introuvable")?;
    c.name = name.trim().to_string();
    c.steam_appid = steam_appid;
    save(&st.dir.join("custom.json"), &list);
    // force fresh metadata for this one
    if let Some(g) = st.lib.lock().unwrap().iter_mut().find(|g| g.id == id) {
        g.enriched = false;
        g.meta_v = 0;
    }
    Ok(())
}

#[tauri::command]
fn remove_custom(st: State<AppState>, id: String) {
    let list: Vec<Custom> = customs(&st).into_iter().filter(|c| c.id != id).collect();
    save(&st.dir.join("custom.json"), &list);
    st.lib.lock().unwrap().retain(|g| g.id != id);
}

#[tauri::command]
async fn steam_search(app: AppHandle, q: String) -> Result<serde_json::Value, String> {
    let http = app.state::<AppState>().http.clone();
    Ok(serde_json::to_value(meta::steam_search_list(&http, &q).await).unwrap_or_default())
}

// ---------- HowLongToBeat ----------

type HltbCache = HashMap<String, Option<meta::Hltb>>;

#[tauri::command]
fn get_hltb(st: State<AppState>) -> HltbCache {
    load(&st.dir.join("hltb.json"))
}

#[tauri::command]
async fn hltb(app: AppHandle, id: String) -> Result<Option<meta::Hltb>, String> {
    static WRITE: Mutex<()> = Mutex::new(());
    let st = app.state::<AppState>();
    let p = st.dir.join("hltb.json");
    if let Some(v) = load::<HltbCache>(&p).remove(&id) {
        return Ok(v);
    }
    if vigie::sandbox().is_some() {
        return Err("Mode test : pas de réseau".into());
    }
    let name = st.lib.lock().unwrap().iter().find(|g| g.id == id).map(|g| g.name.clone()).ok_or("Jeu introuvable")?;
    let r = meta::hltb(&st.http.clone(), &name).await?;
    let _g = WRITE.lock().unwrap();
    let mut cache: HltbCache = load(&p); // read again: another answer may have been written meanwhile
    cache.insert(id, r.clone());
    save(&p, &cache);
    Ok(r)
}

/// Average durations still missing, the most useful first: the queue, games being played, then installed
/// games not started yet. One at a time, far apart, never during a game.
fn hltb_next(u: &User, lib: &[Game], known: &HltbCache) -> Option<String> {
    let real = |g: &&Game| g.enriched && !g.tags.iter().any(|t| t == "Logiciel" || t == "Démo" || t == "Extra") && !u.hidden.contains(&g.id);
    let missing = |id: &&String| !known.contains_key(*id) && lib.iter().any(|g| &g.id == *id);
    let playing = u.status.iter().filter(|(_, v)| v.get("s").and_then(|s| s.as_str()) == Some("playing")).map(|(id, _)| id);
    if let Some(id) = u.queue.iter().chain(playing).find(missing) {
        return Some(id.clone());
    }
    lib.iter().filter(real).find(|g| g.installed && g.playtime_min < 60 && !u.status.contains_key(&g.id) && !known.contains_key(&g.id)).map(|g| g.id.clone())
}

async fn watch_hltb(app: AppHandle) {
    let wait = |s| tokio::time::sleep(std::time::Duration::from_secs(s));
    loop {
        wait(90).await;
        if sessions::any() || vigie::sandbox().is_some() {
            continue;
        }
        let next = {
            let st = app.state::<AppState>();
            let (u, known) = (user(&st), load::<HltbCache>(&st.dir.join("hltb.json")));
            let lib = st.lib.lock().unwrap();
            hltb_next(&u, &lib, &known)
        };
        match next {
            None => wait(1800).await,
            Some(id) => match hltb(app.clone(), id.clone()).await {
                Ok(v) => { let _ = app.emit("hltb", serde_json::json!({ "id": id, "v": v })); }
                Err(_) => wait(3600).await, // unreachable or too many requests: much later
            },
        }
    }
}

// ---------- self-update ----------

#[derive(Serialize)]
struct UpdateInfo {
    version: String,
    current: String,
    notes: Option<String>,
}

const DEFAULT_UPDATE_URL: &str = "https://github.com/Desarrh/ultimate/releases/latest/download/latest.json";

fn update_url(st: &AppState) -> Option<String> {
    Some(user(st).update_url.filter(|u| u.starts_with("https://")).unwrap_or_else(|| DEFAULT_UPDATE_URL.into()))
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let Some(url) = update_url(&app.state::<AppState>()) else { return Ok(None) };
    let up = app.updater_builder().endpoints(vec![url.parse::<tauri::Url>().map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
    match up.check().await.map_err(|e| e.to_string())? {
        Some(u) => Ok(Some(UpdateInfo { version: u.version.clone(), current: u.current_version.clone(), notes: u.body.clone() })),
        None => Ok(None),
    }
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;
    if sessions::any() {
        return Err("Une partie est en cours : la mise à jour attendra qu'elle soit finie".into());
    }
    let url = update_url(&app.state::<AppState>()).ok_or("Aucune source de mise à jour configurée")?;
    let up = app.updater_builder().endpoints(vec![url.parse::<tauri::Url>().map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
    let u = up.check().await.map_err(|e| e.to_string())?.ok_or("Déjà à jour")?;
    u.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
    app.restart();
}

#[tauri::command]
fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

// ---------- command line: `--play <id>`, `--pick` ----------

/// What other apps (Launcher…) can ask on the command line. The marker below tells them which ones
/// this exe knows: they read it from the file like `VigieCli` (UTF-16 key, NUL, UTF-16 value).
#[derive(Debug, PartialEq, Clone)]
enum Cli {
    /// run a library game exactly like its Play button
    Play(String),
    /// open "What to play?"
    Pick,
}

const fn utf16<const N: usize>(s: &str) -> [u16; N] {
    let b = s.as_bytes();
    let mut o = [0u16; N];
    let mut i = 0;
    while i < b.len() {
        o[i] = b[i] as u16;
        i += 1;
    }
    o
}
#[used]
static CLI_MARK: [u16; 40] = utf16("UltimateCli\0play pick");

/// `args` as given to the process (first one = the exe). Only library ids are ever played: the id is
/// looked up in the library, never run.
fn parse_cli(args: &[String]) -> Result<Option<Cli>, String> {
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--play" => {
                let id = it.next().ok_or("--play needs a game id")?;
                if id.is_empty() || id.len() > 200 || id.starts_with("--") || id.chars().any(|c| c.is_control()) {
                    return Err("bad game id".into());
                }
                return Ok(Some(Cli::Play(id.clone())));
            }
            "--pick" => return Ok(Some(Cli::Pick)),
            _ => {}
        }
    }
    Ok(None)
}

/// Commands waiting for the page (cold start), or sent live once it asked for them.
static CLI_Q: Mutex<(bool, Vec<Cli>)> = Mutex::new((false, Vec::new()));

fn deliver(app: &AppHandle, c: Cli) {
    let mut q = CLI_Q.lock().unwrap();
    if !q.0 {
        q.1.push(c);
        return;
    }
    let _ = app.emit("cli", cli_json(&c));
}
fn cli_json(c: &Cli) -> serde_json::Value {
    match c {
        Cli::Play(id) => serde_json::json!({ "play": id }),
        Cli::Pick => serde_json::json!({ "pick": true }),
    }
}

/// The page calls this once its "cli" listener is set: returns what arrived before, then live events flow.
#[tauri::command]
fn take_cli() -> Vec<serde_json::Value> {
    let mut q = CLI_Q.lock().unwrap();
    q.0 = true;
    std::mem::take(&mut q.1).iter().map(cli_json).collect()
}

/// A new page is about to load: commands wait for it.
fn cli_wait() {
    CLI_Q.lock().unwrap().0 = false;
}

/// A game asked from outside. With no window on screen the page is not needed (nor opened), except for a
/// question: its exe changed since it was added.
fn play_from_outside(app: &AppHandle, id: String) {
    if app.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false)) {
        return deliver(app, Cli::Play(id));
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match play(app.clone(), id.clone(), false).await {
            Err(e) if e == "exe-changed" => {
                window::show(&app, true);
                deliver(&app, Cli::Play(id));
            }
            Err(e) => {
                let fr = user(&app.state::<AppState>()).lang == "fr";
                let refused = if fr { "Lancement annulé : droits admin refusés" } else { "Launch cancelled: admin rights refused" };
                tell(&app, "error", if e == win::UAC_REFUSED { refused } else { &e });
            }
            Ok(()) => {}
        }
    });
}

#[tauri::command]
fn show_window(app: AppHandle) {
    window::show(&app, true);
}

/// A second `Ultimate.exe` start: its command line, handled here. A play request never opens the window.
fn on_second_start(app: &AppHandle, args: &[String]) {
    match parse_cli(args) {
        Ok(Some(Cli::Play(id))) => {
            if app.state::<AppState>().lib.lock().unwrap().iter().any(|g| g.id == id) {
                play_from_outside(app, id);
            }
        }
        Ok(Some(Cli::Pick)) => {
            window::show(app, true);
            deliver(app, Cli::Pick);
        }
        _ => window::show(app, true),
    }
}

/// Test sandbox only: a data folder of its own (`ULTIMATE_TEST_DATA`), e.g. one with an invented library.
fn test_data_dir() -> Option<PathBuf> {
    vigie::sandbox()?;
    std::env::var_os("ULTIMATE_TEST_DATA").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Exit code 2 (nothing started) for a bad command line or a game that is not in the library, before
/// anything else runs: the caller sees it at once, also when another Ultimate already runs.
fn check_cli(args: &[String], data_dir: &std::path::Path) -> Option<Cli> {
    match parse_cli(args) {
        Ok(Some(Cli::Play(id))) => {
            let lib: Vec<Game> = load(&data_dir.join("library.json"));
            if !lib.iter().any(|g| g.id == id) {
                eprintln!("Ultimate: unknown game id");
                std::process::exit(2);
            }
            Some(Cli::Play(id))
        }
        Ok(c) => c,
        Err(e) => {
            eprintln!("Ultimate: {e}");
            std::process::exit(2);
        }
    }
}

/// After an update, an older Ultimate may still be running in the tray: the new one would then just
/// focus it and exit. Any Ultimate started before this exe was installed is an old version: close it.
fn close_stale_instances() {
    if vigie::sandbox().is_some() {
        return; // automated test: never close the user's own Ultimate
    }
    let Ok(me) = std::env::current_exe() else { return };
    let Some(installed) = fs::metadata(&me).and_then(|m| m.modified()).ok() else { return };
    // only this very exe (same full path): never a dev build, a copy elsewhere or another app
    if win::kill_older(&me, installed) > 0 {
        std::thread::sleep(std::time::Duration::from_millis(600)); // let it release the single-instance lock
    }
}

fn tray_menu(app: &AppHandle, fr: bool) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    let menu = Menu::new(app)?;
    let st = app.state::<AppState>();
    let recent = recent_games(&st.lib.lock().unwrap(), &user(&st));
    for (id, name) in &recent {
        // '&' would underline the next letter
        menu.append(&MenuItem::with_id(app, format!("play|{id}"), name.replace('&', "&&"), true, None::<&str>)?)?;
    }
    if !recent.is_empty() {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }
    let open = MenuItem::with_id(app, "open", if fr { "Ouvrir" } else { "Open" }, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", if fr { "Quitter" } else { "Quit" }, true, None::<&str>)?;
    menu.append_items(&[&open, &quit])?;
    Ok(menu)
}

/// The five installed games played last, for the tray menu: one line per name (copies on several stores).
fn recent_games(lib: &[Game], u: &User) -> Vec<(String, String)> {
    let mut l: Vec<&Game> = lib.iter().filter(|g| g.installed && g.last_played > 0 && !u.hidden.contains(&g.id) && !g.tags.iter().any(|t| t == "Logiciel" || t == "Démo" || t == "Extra")).collect();
    l.sort_by_key(|g| std::cmp::Reverse(g.last_played));
    let mut out: Vec<(String, String)> = vec![];
    for g in l {
        if out.iter().any(|(_, n)| n.eq_ignore_ascii_case(&g.name)) {
            continue;
        }
        let copy = lib.iter().find(|c| c.installed && u.pref_copies.contains(&c.id) && !u.split_copies.contains(&c.id) && c.steam_appid.is_some() && c.steam_appid == g.steam_appid && c.name.eq_ignore_ascii_case(&g.name)).unwrap_or(g);
        out.push((copy.id.clone(), g.name.chars().take(48).collect()));
        if out.len() == 5 {
            break;
        }
    }
    out
}

/// The menu follows the library, the language and what was played last.
fn refresh_tray(app: &AppHandle) {
    let fr = user(&app.state::<AppState>()).lang == "fr";
    if let (Some(tray), Ok(menu)) = (app.tray_by_id("main"), tray_menu(app, fr)) {
        let _ = tray.set_menu(Some(menu));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    let ctx = tauri::generate_context!();
    std::hint::black_box(&CLI_MARK);
    let data_dir = test_data_dir().unwrap_or_else(|| std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join(&ctx.config().identifier));
    let cli = check_cli(&args, &data_dir);
    // a play request starts Ultimate in the tray, like a start with Windows
    let hidden = args.iter().any(|a| a == "--hidden") || matches!(cli, Some(Cli::Play(_)));
    close_stale_instances();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| on_second_start(app, &args)))
        // the page needs it before its first render
        .plugin(tauri::plugin::Builder::<tauri::Wry>::new("syslang").js_init_script(format!("window.__SYS_LANG__ = '{}';", system_lang())).build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .register_asynchronous_uri_scheme_protocol("img", |ctx, req, responder| {
            let app = ctx.app_handle().clone();
            let uri = req.uri().to_string();
            tauri::async_runtime::spawn(async move {
                let st = app.state::<AppState>();
                let (b, m, code) = img::serve(st.dir.join("img-cache"), st.http.clone(), uri).await;
                let resp = tauri::http::Response::builder()
                    .status(code)
                    .header("Content-Type", m)
                    .header("Cache-Control", "max-age=31536000")
                    .body(b)
                    .unwrap();
                responder.respond(resp);
            });
        })
        .on_window_event(|w, e| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                let app = w.app_handle();
                api.prevent_close();
                if user(&app.state::<AppState>()).close_to_tray {
                    window::hide(app);
                } else {
                    app.exit(0);
                }
            }
        })
        .setup(move |app| {
            let dir = match test_data_dir() { Some(d) => d, None => app.path().app_data_dir()? };
            fs::create_dir_all(&dir)?;
            let lib: Vec<Game> = load(&dir.join("library.json"));
            let memos: HashMap<String, String> = load(&dir.join("memos.json"));
            let tracked: HashMap<String, u64> = load(&dir.join("tracked.json"));
            let achsum: HashMap<String, [usize; 2]> = load(&dir.join("achsum.json"));
            app.manage(AppState {
                lib: Mutex::new(lib),
                memos: Mutex::new(memos),
                dir,
                busy: Mutex::new(false),
                ach_busy: Mutex::new(false),
                http: meta::client(),
                tracked: Mutex::new(tracked),
                achsum: Mutex::new(achsum),
            });
            socle::watch(app.handle().clone());
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
            let fr = load::<User>(&app.state::<AppState>().dir.join("user.json")).lang == "fr";
            accounts::FR.store(fr, std::sync::atomic::Ordering::Relaxed);
            let menu = tray_menu(app.handle(), fr)?;
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("icon"))
                .tooltip("Ultimate")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, ev| match ev.id.as_ref() {
                    "open" => window::show(app, true),
                    "quit" => app.exit(0),
                    id => {
                        if let Some(id) = id.strip_prefix("play|") {
                            play_from_outside(app, id.into());
                        }
                    }
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                        window::show(tray.app_handle(), true);
                    }
                })
                .build(app)?;
            // started for a game or in the tray: no window at all
            if !hidden {
                window::show(app.handle(), true);
            }
            match cli {
                Some(Cli::Play(id)) => play_from_outside(app.handle(), id),
                Some(c) => deliver(app.handle(), c),
                None => {}
            }
            if hidden {
                // no page to ask for it
                tauri::async_runtime::spawn(refresh(app.handle().clone(), None));
            }
            tauri::async_runtime::spawn(watch_deals(app.handle().clone()));
            tauri::async_runtime::spawn(watch_hltb(app.handle().clone()));
            sessions::watch(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![get_cached, refresh, launch, open_folder, open_url, news, free_games, get_memos, set_memo, accounts_status, set_steam_key, epic_login, epic_connect, epic_disconnect, get_achsum, achievements, sync_achievements, set_wallpaper, get_wallpaper, image_accent, get_user, set_user, get_activity, friends, wishlist, steam_free_games, gog_free_games, screenshots, open_path, backup_save, open_backups, add_custom, update_custom, remove_custom, steam_search, hltb, get_hltb, check_update, install_update, app_version, vigie_status, dev_state, dev_kill, game_memory, game_mode_end, take_cli, show_window, window::boot_info, test_mode, hw_info, game_settings, apply_settings, restore_settings, socle::socle_read, socle::socle_backup])
        .build(ctx)
        .expect("erreur au lancement")
        .run(|_, e| {
            // the last window closing does not end Ultimate (see window.rs); Quit and updates give a code
            if let tauri::RunEvent::ExitRequested { api, code: None, .. } = e {
                api.prevent_exit();
            }
        });
}

#[cfg(test)]
mod tests {
    #[test]
    fn language_follows_regional_format_then_interface() {
        assert_eq!(super::pick_lang("fr-FR", 0x0409), "fr");
        assert_eq!(super::pick_lang("en-US", 0x040c), "en");
        assert_eq!(super::pick_lang("de-DE", 0x040c), "fr");
        assert_eq!(super::pick_lang("de-DE", 0x0407), "en");
        assert_eq!(super::pick_lang("", 0x0409), "en");
    }

    #[test]
    fn command_line() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(super::parse_cli(&a(&["u.exe"])), Ok(None));
        assert_eq!(super::parse_cli(&a(&["u.exe", "--hidden"])), Ok(None));
        assert_eq!(super::parse_cli(&a(&["u.exe", "--pick"])), Ok(Some(super::Cli::Pick)));
        assert_eq!(super::parse_cli(&a(&["u.exe", "--play", "steam:620"])), Ok(Some(super::Cli::Play("steam:620".into()))));
        assert!(super::parse_cli(&a(&["u.exe", "--play"])).is_err());
        assert!(super::parse_cli(&a(&["u.exe", "--play", ""])).is_err());
        assert!(super::parse_cli(&a(&["u.exe", "--play", "--pick"])).is_err());
        assert!(super::parse_cli(&a(&["u.exe", "--play", "a\nb"])).is_err());
    }

    /// Same cases as tests/admin.mjs: Rust and the front decide alike.
    #[test]
    fn admin_decision_matches_the_front() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("../../tests/admin-cases.json")).unwrap();
        for c in cases {
            let g = super::Game { id: "x".into(), source: c["source"].as_str().unwrap().into(), launch: c["launch"].as_str().unwrap().into(), ..Default::default() };
            let mut u = super::User::default();
            if let Some(o) = c["override"].as_bool() {
                u.admin_games.insert("x".into(), o);
            }
            assert_eq!(super::wants_admin(&u, &g), c["admin"].as_bool().unwrap(), "{c}");
        }
    }

    #[test]
    fn fingerprint_changes_with_the_file() {
        let f = std::env::temp_dir().join(format!("ultimate-fp-{}.exe", std::process::id()));
        std::fs::write(&f, b"one").unwrap();
        let a = super::exe_fingerprint(&f.to_string_lossy()).unwrap();
        std::fs::write(&f, b"three").unwrap();
        let b = super::exe_fingerprint(&f.to_string_lossy()).unwrap();
        assert_ne!(a, b);
        let _ = std::fs::remove_file(&f);
        assert!(super::exe_fingerprint(&f.to_string_lossy()).is_none());
    }

    #[test]
    fn recent_games_for_the_tray() {
        let g = |id: &str, name: &str, installed: bool, last_played: u64| super::Game { id: id.into(), name: name.into(), installed, last_played, steam_appid: Some(1), ..Default::default() };
        let mut lib = vec![g("steam:1", "A", true, 50), g("epic:1", "a", true, 10), g("steam:2", "B", false, 90), g("steam:3", "C", true, 80), g("steam:4", "D", true, 0), g("steam:5", "E", true, 70)];
        lib[5].tags = vec!["Logiciel".into()];
        let mut u = super::User { hidden: vec!["steam:3".into()], ..Default::default() };
        assert_eq!(super::recent_games(&lib, &u), [("steam:1".to_string(), "A".to_string())]);
        u.pref_copies = vec!["epic:1".into()];
        u.hidden.clear();
        assert_eq!(super::recent_games(&lib, &u).iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["steam:3", "epic:1"]);
        lib.extend((10..20).map(|i| g(&format!("x{i}"), &format!("G{i}"), true, i)));
        assert_eq!(super::recent_games(&lib, &u).len(), 5);
    }

    #[test]
    fn durations_asked_in_order() {
        let g = |id: &str, installed: bool, playtime_min: u64| super::Game { id: id.into(), installed, playtime_min, enriched: true, ..Default::default() };
        let lib = [g("a", true, 0), g("b", false, 0), g("c", true, 900), g("d", true, 5)];
        let mut u = super::User { queue: vec!["gone".into(), "b".into()], ..Default::default() };
        u.status.insert("c".into(), serde_json::json!({ "s": "playing" }));
        let mut known = super::HltbCache::new();
        for want in [Some("b"), Some("c"), Some("a"), Some("d"), None] {
            let n = super::hltb_next(&u, &lib, &known);
            assert_eq!(n.as_deref(), want);
            if let Some(id) = n { known.insert(id, None); }
        }
    }

    #[test]
    fn keeps_the_newest_seen_items() {
        let mut v: Vec<u32> = (0..600).collect();
        super::keep_last(&mut v, 500);
        assert_eq!((v.len(), v[0], v[499]), (500, 100, 599));
        let mut w = vec![1, 2];
        super::keep_last(&mut w, 500);
        assert_eq!(w, vec![1, 2]);
    }

    #[test]
    fn unreadable_data_is_put_aside_not_erased() {
        let dir = std::env::temp_dir().join(format!("ultimate-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("user.json");
        std::fs::write(&p, b"{\"favorites\": 3").unwrap(); // truncated
        let u: super::User = super::load(&p);
        assert!(u.favorites.is_empty());
        assert!(!p.exists());
        let aside: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert!(aside.iter().any(|n| n.starts_with("user.illisible-")), "{aside:?}");
        super::save(&p, &u);
        assert!(super::load::<super::User>(&p).close_to_tray);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_mode_sessions() {
        let m = super::GameMode::new();
        // never seen (240 s timeout): no --apres-jeu
        assert!(m.start());
        assert!(!m.end());
        // two games, the second seen: --avant-jeu once, --apres-jeu after the last one
        assert!(m.start());
        assert!(!m.start());
        m.seen();
        assert!(!m.end());
        assert!(m.end());
        // more ends than starts never underflows nor sends anything
        assert!(!m.end());
        assert!(m.start());
    }

    #[test]
    fn own_vite_server_is_hidden_in_dev() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_string_lossy().to_string();
        let mut v = serde_json::json!({"v":1,"items":[
            {"kind":"node","label":"vite","ram_mo":47,"projet":root},
            {"kind":"node","label":"npm run dev","ram_mo":800,"projet":"D:/x"},
            {"kind":"wsl","label":"WSL","ram_mo":900,"projet":null}],"total_mo":1747});
        assert!(super::own_dev_servers(&mut v));
        assert_eq!(v["items"].as_array().unwrap().len(), 2);
        assert_eq!(v["total_mo"], 1700);
        assert!(!super::own_dev_servers(&mut v));
    }
}
