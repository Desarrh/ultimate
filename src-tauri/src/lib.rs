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
mod store;
mod vault;
mod vdf;
mod vigie;
mod win;
mod window;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, os::windows::process::CommandExt, path::PathBuf, sync::Mutex};
use store::{load, save, Store};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Game {
    pub id: String,
    pub source: String,
    pub name: String,
    pub steam_appid: Option<u32>,
    pub launch: String,
    /// GOG: command line and working folder the store recorded for the exe
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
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
    dir: PathBuf,
    busy: Mutex<bool>,
    /// a scan was asked for while another one ran
    again: std::sync::atomic::AtomicBool,
    ach_busy: Mutex<bool>,
    http: reqwest::Client,
    user: Store<User>,
    customs: Store<Vec<Custom>>,
    memos: Store<HashMap<String, String>>,
    /// minutes this app measured per game
    tracked: Store<HashMap<String, u64>>,
    /// achievement summary per game: [unlocked, total]
    achsum: Store<HashMap<String, [usize; 2]>>,
    /// when the achievements of a game were last asked for: [minutes played then, Unix seconds]
    achseen: Store<HashMap<String, [u64; 2]>>,
    hltb: Store<HltbCache>,
}

fn save_lib(st: &AppState, l: &[Game]) {
    let _ = save(&st.dir.join("library.json"), &l);
}

/// Tells the page about these games only: the whole library weighs megabytes.
fn emit_games(app: &AppHandle, f: impl Fn(&Game) -> bool) {
    let l: Vec<Game> = app.state::<AppState>().lib.lock().unwrap().iter().filter(|g| f(g)).cloned().collect();
    if !l.is_empty() {
        let _ = app.emit("games", &l);
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn open_target(t: &str) -> Result<(), String> {
    start(t, None, None).map(|_| ())
}

/// Opens a link, a shortcut, or an exe with the command line and working folder its store recorded.
/// Returns the process of an exe.
fn start(t: &str, args: Option<&str>, work_dir: Option<&str>) -> Result<Option<u32>, String> {
    let p = PathBuf::from(t);
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let link = t.contains("://") || ["lnk", "url", "bat"].contains(&ext.as_str());
    let mut cmd = if link {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", t]).creation_flags(CREATE_NO_WINDOW);
        c
    } else {
        let mut c = std::process::Command::new(&p);
        if let Some(dir) = work_dir.map(PathBuf::from).filter(|d| d.is_dir()).or_else(|| p.parent().map(PathBuf::from)) {
            c.current_dir(dir);
        }
        if let Some(a) = args {
            c.raw_arg(a);
        }
        c
    };
    cmd.spawn().map(|c| (!link).then(|| c.id())).map_err(|e| e.to_string())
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
    use std::sync::atomic::Ordering::SeqCst;
    let st = app.state::<AppState>();
    {
        let mut b = st.busy.lock().unwrap();
        if *b {
            st.again.store(true, SeqCst); // what changed meanwhile is seen by another pass
            return Ok(0);
        }
        *b = true;
    }
    let mut force = force.unwrap_or(false);
    loop {
        let res = do_refresh(&app, force).await;
        let mut b = st.busy.lock().unwrap();
        if !st.again.swap(false, SeqCst) {
            *b = false;
            return res;
        }
        force = false;
    }
}

async fn do_refresh(app: &AppHandle, force: bool) -> Result<usize, String> {
    let st = app.state::<AppState>();
    // test sandbox with an invented library (demo-library.json): never scan the real launchers
    if vigie::sandbox().is_some_and(|d| d.join("demo-library.json").is_file()) {
        return Ok(st.lib.lock().unwrap().len());
    }
    let http = st.http.clone();
    // the file was held by another program at startup: what it knows (names, art, last played) comes back now
    let path = st.dir.join("library.json");
    if store::unread(&path) {
        if let Ok(l) = store::try_load(&path) {
            *st.lib.lock().unwrap() = l;
        }
    }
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
                keep_meta(g, o);
                if force {
                    // everything asked again; what is shown stays until the answers come
                    (g.enriched, g.meta_v) = (false, 0);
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
        let tracked = st.tracked.get();
        for g in scanned.iter_mut().filter(|g| g.source != "steam") {
            g.tracked_min = tracked.get(&g.id).copied().unwrap_or(0);
            let api = g.epic_app.as_ref().and_then(|a| epic_pt.get(a)).copied().unwrap_or(0);
            g.playtime_min = api.max(g.tracked_min);
        }
    }
    window::scanned();
    *st.lib.lock().unwrap() = scanned.clone();
    save_lib(&st, &scanned);
    let _ = app.emit("library", &scanned);
    snapshot(&st);
    refresh_tray(app);

    let n = scanned.iter().filter(|g| !g.enriched).count();
    if n == 0 {
        return Ok(0);
    }
    let mut asked: std::collections::HashSet<String> = scanned.iter().filter(|g| !g.enriched).map(|g| g.id.clone()).collect();

    // 1. games from other stores → matching Steam appid
    let search: Vec<(String, String)> = scanned.iter().filter(|g| !g.enriched && g.steam_appid.is_none()).map(|g| (g.id.clone(), g.name.clone())).collect();
    let mut s = futures::stream::iter(search.into_iter().map(|(id, name)| {
        let c = http.clone();
        async move { (id, meta::search_steam(&c, &name).await) }
    }))
    .buffer_unordered(6);
    let mut found: HashMap<String, u32> = HashMap::new();
    // games the network said nothing about: asked again next time, not taken for games without a page
    let mut silent: std::collections::HashSet<String> = Default::default();
    while let Some((id, r)) = s.next().await {
        match r {
            Ok(Some(a)) => { found.insert(id, a); }
            Ok(None) => {}
            Err(()) => { silent.insert(id); }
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
    let mut missed: std::collections::HashSet<u32> = Default::default();
    for chunk in ids.chunks(100) {
        match meta::steam_batch(&http, chunk, &tags).await {
            Some(m) => infos.extend(m),
            None => missed.extend(chunk),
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
    emit_games(app, |g| asked.contains(&g.id));

    // 2b. still unnamed (delisted apps, playtests): ask the community hub
    let unnamed: Vec<(String, u32)> = st.lib.lock().unwrap().iter().filter(|g| g.name.starts_with("Jeu Steam ")).filter_map(|g| Some((g.id.clone(), g.steam_appid?))).collect();
    asked.extend(unnamed.iter().map(|x| x.0.clone()));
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
    let mut fresh: std::collections::HashSet<String> = Default::default();
    while let Some((id, acc)) = s.next().await {
        if let Some((a, d)) = acc {
            if let Some(g) = st.lib.lock().unwrap().iter_mut().find(|g| g.id == id) {
                g.accent = Some(a);
                g.deep = Some(d);
            }
            fresh.insert(id);
        }
        if fresh.len() >= 40 {
            emit_games(app, |g| fresh.contains(&g.id));
            fresh.clear();
        }
    }
    drop(s);

    for g in st.lib.lock().unwrap().iter_mut().filter(|g| complete(g, &tags, &silent, &missed)) {
        g.enriched = true;
        g.meta_v = meta::META_V;
    }
    emit_games(app, |g| asked.contains(&g.id));
    let l = st.lib.lock().unwrap().clone();
    save_lib(&st, &l);
    Ok(n)
}

/// Did the store answer everything about this game? Offline, or with a list of genres that did not come,
/// it is asked again at the next scan.
fn complete(g: &Game, tags: &HashMap<u64, String>, silent: &std::collections::HashSet<String>, missed: &std::collections::HashSet<u32>) -> bool {
    !silent.contains(&g.id) && g.steam_appid.is_none_or(|a| !tags.is_empty() && !missed.contains(&a))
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
    // hand-added (.exe, .bat, .lnk): fingerprint taken when the game was added; GOG (opt-in): the first time
    // it is run as admin
    let known = if g.source == "pc" {
        let Some(c) = st.customs.get().into_iter().find(|c| c.id == g.id) else { return Ok(()) };
        c.fp
    } else {
        st.user.get().admin_fp.get(&g.id).cloned()
    };
    if known == now {
        return Ok(());
    }
    if known.is_some() && !confirm {
        return Err("exe-changed".into());
    }
    if g.source == "pc" {
        st.customs.edit(|l| l.iter_mut().filter(|c| c.id == g.id).for_each(|c| c.fp = now.clone()))
    } else {
        st.user.edit(|u| { match now { Some(f) => u.admin_fp.insert(g.id.clone(), f), None => u.admin_fp.remove(&g.id) }; })
    }
}

/// Games starting right now, or that started an instant ago: a double click must not run two of them.
struct Once(Mutex<Vec<(String, Option<std::time::Instant>)>>);
impl Once {
    fn begin(&self, id: &str) -> bool {
        let mut v = self.0.lock().unwrap();
        v.retain(|(_, t)| t.is_none_or(|t| t.elapsed().as_secs() < 4));
        let free = !v.iter().any(|x| x.0 == id);
        if free {
            v.push((id.into(), None)); // no end yet: the UAC prompt may stay on screen
        }
        free
    }
    fn end(&self, id: &str, ok: bool) {
        let mut v = self.0.lock().unwrap();
        v.retain(|x| x.0 != id);
        if ok {
            v.push((id.into(), Some(std::time::Instant::now())));
        }
    }
}
static LAUNCHES: Once = Once(Mutex::new(vec![]));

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
    if !LAUNCHES.begin(&id) {
        return Ok(());
    }
    let r = play_now(&app, g, confirm).await;
    LAUNCHES.end(&id, r.is_ok());
    r
}

async fn play_now(app: &AppHandle, g: Game, confirm: bool) -> Result<(), String> {
    let st = app.state::<AppState>();
    let id = g.id.clone();
    let admin = wants_admin(&user(&st), &g);
    if admin {
        check_admin_exe(&st, &g, confirm)?;
    }
    let (target, args, dir) = (g.launch.clone(), g.args.clone(), g.work_dir.clone());
    // off the main thread: the UAC prompt blocks ShellExecuteEx until it is answered
    let pid = tauri::async_runtime::spawn_blocking(move || if admin { win::run_as_admin(&target, args.as_deref(), dir.as_deref()) } else { start(&target, args.as_deref(), dir.as_deref()) })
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
        pids: pid.into_iter().collect(),
        exe: (g.source == "pc").then_some(exe),
        count: g.source != "steam", // Steam counts its own time
        game_mode,
        ..Default::default()
    };
    if sessions::launched(session, !g.launch.contains("://")) && game_mode && GAME_SESSIONS.start() {
        vigie_bg(app, vec!["--avant-jeu".into()], 45);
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
        let _ = save(&path, &h);
        return h;
    }
    let app2 = app.clone();
    let old = cached.clone();
    std::thread::spawn(move || {
        let h = hw::detect();
        if h != old && h.width > 0 {
            let _ = save(&path, &h);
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
        return accounts::set_secret("steam_key", "");
    }
    if key.len() != 32 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Une clé Steam fait 32 caractères (chiffres et lettres A-F).".into());
    }
    let sid = scan::steam_id().ok_or("Compte Steam local introuvable")?;
    let http = app.state::<AppState>().http.clone();
    accounts::steam_owned(&http, &key, sid).await.ok_or("Steam refuse cette clé, ou ton profil est privé.")?;
    accounts::set_secret("steam_key", &key)?;
    ask_all_again(&app)
}

/// Another account, or one more: every game is asked again.
fn ask_all_again(app: &AppHandle) -> Result<(), String> {
    app.state::<AppState>().achseen.edit(|m| m.clear())
}

#[tauri::command]
fn epic_login() -> Result<(), String> {
    open_target(accounts::EPIC_LOGIN)
}

#[tauri::command]
async fn epic_connect(app: AppHandle, code: String) -> Result<String, String> {
    let http = app.state::<AppState>().http.clone();
    let name = accounts::epic_connect(&http, &code).await?;
    ask_all_again(&app)?;
    Ok(name)
}

#[tauri::command]
fn epic_disconnect() -> Result<(), String> {
    accounts::epic_disconnect()
}

#[tauri::command]
fn get_achsum(st: State<AppState>) -> HashMap<String, [usize; 2]> {
    st.achsum.get()
}

async fn game_achievements(http: &reqwest::Client, g: &Game) -> accounts::AchList {
    let none = |n: &str| accounts::AchList::none(n);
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

/// Is this answer worth keeping over the summary already known? Not when the player's part did not come.
fn better_sum(old: Option<&[usize; 2]>, l: &accounts::AchList) -> bool {
    l.ok && l.total > 0 && old != Some(&[l.unlocked, l.total])
}

/// Saves the new summaries and tells the interface (once per batch, not once per game).
fn put_sums(app: &AppHandle, new: &mut HashMap<String, [usize; 2]>) {
    if new.is_empty() {
        return;
    }
    let st = app.state::<AppState>();
    let _ = st.achsum.edit(|m| m.extend(new.drain()));
    let _ = app.emit("achsum", &st.achsum.get());
}

fn store_sum(app: &AppHandle, id: &str, l: &accounts::AchList) {
    if app.state::<AppState>().achsum.read(|m| better_sum(m.get(id), l)) {
        put_sums(app, &mut HashMap::from([(id.to_string(), [l.unlocked, l.total])]));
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
/// Nobody unlocks anything without playing: asked again when the time changed, and once a month (a game may
/// get new achievements). The month depends on the game, not to ask for all of them the same day.
fn ach_due(g: &Game, seen: Option<&[u64; 2]>, now: u64) -> bool {
    let days = 20 + g.id.bytes().map(u64::from).sum::<u64>() % 20;
    seen.is_none_or(|[min, at]| *min != g.playtime_min || now.saturating_sub(*at) > days * 86400)
}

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
    let seen = st.achseen.get();
    let todo: Vec<Game> = st.lib.lock().unwrap().iter().filter(|g| ach_due(g, seen.get(&g.id), now())).filter(|g| {
        (g.source == "steam" && steam_ok && g.playtime_min > 0) || (g.source == "epic" && epic_ok && g.epic_ns.is_some())
    }).cloned().collect();
    let http = st.http.clone();
    let mut s = futures::stream::iter(todo.into_iter().map(|g| {
        let c = http.clone();
        async move {
            let l = game_achievements(&c, &g).await;
            (g.id, g.playtime_min, l)
        }
    }))
    .buffer_unordered(4);
    // only changed summaries count, and the interface hears about them in batches
    let (mut new, mut last) = (HashMap::new(), std::time::Instant::now());
    let mut asked: HashMap<String, [u64; 2]> = HashMap::new();
    while let Some((id, min, l)) = s.next().await {
        if l.note.as_deref() == Some(accounts::PRIVATE) {
            break; // the same answer for every other game
        }
        if l.ok {
            asked.insert(id.clone(), [min, now()]);
        }
        if st.achsum.read(|m| better_sum(m.get(&id), &l)) {
            new.insert(id, [l.unlocked, l.total]);
        }
        if new.len() >= 40 || last.elapsed() > std::time::Duration::from_secs(4) {
            put_sums(&app, &mut new);
            last = std::time::Instant::now();
        }
    }
    put_sums(&app, &mut new);
    if !asked.is_empty() {
        let _ = st.achseen.edit(|m| m.extend(asked));
    }
    *st.ach_busy.lock().unwrap() = false;
    Ok(())
}

#[tauri::command]
fn open_folder(st: State<AppState>, id: String) -> Result<(), String> {
    let p = st.lib.lock().unwrap().iter().find(|g| g.id == id).and_then(|g| g.install_path.clone()).ok_or("Dossier inconnu")?;
    std::process::Command::new("explorer").arg(p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// A link from the web (news, offers, sources): web pages only.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("Lien refusé".into());
    }
    open_target(&url)
}

/// What the interface itself asks the stores for: these links and no other.
#[tauri::command]
fn open_store(url: String) -> Result<(), String> {
    if !store_link(&url) {
        return Err("Lien refusé".into());
    }
    open_target(&url)
}
fn store_link(url: &str) -> bool {
    ["steam://nav/downloads", "com.epicgames.launcher://store/library"].contains(&url)
        || ["steam://install/", "steam://validate/", "steam://uninstall/", "steam://nav/games/details/"].iter()
            .filter_map(|p| url.strip_prefix(p)).any(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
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
fn get_memos(st: State<AppState>) -> Result<HashMap<String, String>, String> {
    st.memos.ready()
}

#[tauri::command]
fn set_memo(st: State<AppState>, id: String, text: String) -> Result<(), String> {
    st.memos.edit(|m| { if text.trim().is_empty() { m.remove(&id) } else { m.insert(id, text) }; })
}

/// Replaces the background picture; empty: none. The old one only goes once the new one is written.
#[tauri::command]
fn set_wallpaper(st: State<AppState>, data_url: String) -> Result<(), String> {
    wallpaper(&st.dir, &data_url)
}
fn wallpaper(dir: &std::path::Path, data_url: &str) -> Result<(), String> {
    use base64::Engine;
    let old: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("wallpaper")).map(|e| e.path()).collect();
    if !data_url.is_empty() {
        let (head, data) = data_url.split_once(',').ok_or("Image invalide")?;
        if !head.starts_with("data:image/") {
            return Err("Ce fichier n'est pas une image.".into());
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
        // the page turns the other formats into one of these two
        image::load_from_memory(&bytes).map_err(|_| "Image illisible")?;
        let mut t = now();
        while dir.join(format!("wallpaper-{t}.jpg")).exists() { t += 1; }
        fs::write(dir.join(format!("wallpaper-{t}.jpg")), bytes).map_err(|e| e.to_string())?;
    }
    for p in old {
        let _ = fs::remove_file(p);
    }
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
    /// pictures chosen by the user: id -> file (see `set_cover`)
    covers: HashMap<String, String>,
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
        User { collections: vec![], favorites: vec![], hidden: vec![], close_to_tray: true, autostart: false, notify: true, auto_backup: true, backup_dir: None, seen_free: vec![], seen_deals: vec![], ratings: HashMap::new(), update_url: None, lang: system_lang().into(), game_mode: true, dev_guard: true, vigie_path: None, admin_games: HashMap::new(), tuning: HashMap::new(), admin_fp: HashMap::new(), pick_skip: vec![], pick_uninstalled: false, close_in_game: true, status: HashMap::new(), views: vec![], pref_copies: vec![], split_copies: vec![], queue: vec![], week_hours: None, covers: HashMap::new() }
    }
}

fn user(st: &AppState) -> User {
    st.user.get()
}

#[tauri::command]
fn get_user(st: State<AppState>) -> Result<User, String> {
    let mut u = st.user.ready()?;
    u.autostart = autostart_on();
    Ok(u)
}

#[tauri::command]
fn set_user(app: AppHandle, st: State<AppState>, mut u: User) -> Result<(), String> {
    accounts::FR.store(u.lang == "fr", std::sync::atomic::Ordering::Relaxed);
    let (lang, autostart) = (u.lang.clone(), u.autostart);
    let old = st.user.edit(|cur| {
        // kept on the Rust side only
        u.seen_free = std::mem::take(&mut cur.seen_free);
        u.seen_deals = std::mem::take(&mut cur.seen_deals);
        u.admin_fp = std::mem::take(&mut cur.admin_fp);
        std::mem::replace(cur, u).lang
    })?;
    if lang != old {
        refresh_tray(&app);
    }
    // the registry is only touched when the choice changes; a failure there loses nothing else
    if autostart != autostart_on() {
        set_autostart(autostart)?;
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
    let _ = save(&p, &h);
}

#[tauri::command]
fn get_activity(st: State<AppState>) -> activity::Log {
    activity::log(&st.dir)
}

/// Steam's own counters, read again from its local file while Ultimate sits near the clock: an evening
/// played without it keeps its own day.
async fn watch_counters(app: AppHandle) {
    let mut stamp = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1800)).await;
        let st = app.state::<AppState>();
        if vigie::sandbox().is_some() || *st.busy.lock().unwrap() {
            continue;
        }
        let Ok(Some((t, times))) = tauri::async_runtime::spawn_blocking(move || scan::steam_counters(stamp)).await else { continue };
        stamp = Some(t);
        let mut changed: Vec<String> = vec![];
        let l = {
            let mut lib = st.lib.lock().unwrap();
            for g in lib.iter_mut().filter(|g| g.source == "steam") {
                if let Some(&(min, last)) = g.steam_appid.and_then(|a| times.get(&a)) {
                    if min > g.playtime_min || last > g.last_played {
                        g.playtime_min = g.playtime_min.max(min);
                        g.last_played = g.last_played.max(last);
                        changed.push(g.id.clone());
                    }
                }
            }
            if changed.is_empty() { continue }
            lib.clone()
        };
        save_lib(&st, &l);
        emit_games(&app, |g| changed.contains(&g.id));
        snapshot(&st);
        refresh_tray(&app);
    }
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

async fn backup_game(app: &AppHandle, g: &Game) -> Result<saves::Saved, String> {
    let st = app.state::<AppState>();
    let m = saves::manifest(&st.http.clone(), &st.dir).await?;
    let dest = backup_dir(&st);
    let (name, appid, base) = (g.name.clone(), g.steam_appid, g.install_path.clone());
    tauri::async_runtime::spawn_blocking(move || saves::backup(&m, &dest, &name, appid, base.as_deref(), None)).await.map_err(|e| e.to_string())?
}

/// The copies of the saves of a game, the newest first.
#[tauri::command]
async fn list_saves(app: AppHandle, id: String) -> Result<Vec<saves::Copy>, String> {
    let st = app.state::<AppState>();
    let name = st.lib.lock().unwrap().iter().find(|g| g.id == id).map(|g| g.name.clone()).ok_or("Jeu introuvable")?;
    let dir = backup_dir(&st);
    tauri::async_runtime::spawn_blocking(move || saves::copies(&dir, &name)).await.map_err(|e| e.to_string())
}

/// Puts one of them back; the present state is copied first. Never while the game runs.
#[tauri::command]
async fn restore_save(app: AppHandle, id: String, at: u64) -> Result<(u64, u64), String> {
    let st = app.state::<AppState>();
    if sessions::runs(&id) {
        return Err("Ferme d'abord le jeu".into());
    }
    let g = st.lib.lock().unwrap().iter().find(|g| g.id == id).cloned().ok_or("Jeu introuvable")?;
    let m = saves::manifest(&st.http.clone(), &st.dir).await?;
    let dir = backup_dir(&st);
    tauri::async_runtime::spawn_blocking(move || saves::restore(&m, &dir, &g.name, g.steam_appid, g.install_path.as_deref(), at)).await.map_err(|e| e.to_string())?
}

/// A picture chosen by the user for a game (already a small JPEG, made by the page); empty: the store's again.
#[tauri::command]
fn set_cover(st: State<AppState>, id: String, data_url: String) -> Result<Option<String>, String> {
    use base64::Engine;
    let dir = st.dir.join("covers");
    let new = if data_url.is_empty() { None } else {
        let b = base64::engine::general_purpose::STANDARD.decode(data_url.strip_prefix("data:image/jpeg;base64,").ok_or("Image invalide")?).map_err(|e| e.to_string())?;
        image::load_from_memory(&b).map_err(|_| "Image illisible")?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // a new name each time: the page keeps pictures by address
        let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let p = dir.join(format!("{safe}-{}.jpg", now()));
        fs::write(&p, b).map_err(|e| e.to_string())?;
        Some(p.to_string_lossy().to_string())
    };
    let old = st.user.edit(|u| match &new { Some(p) => u.covers.insert(id, p.clone()), None => u.covers.remove(&id) })?;
    if let Some(p) = old.map(PathBuf::from).filter(|p| p.parent() == Some(&dir) && Some(p.to_string_lossy().as_ref()) != new.as_deref()) {
        let _ = fs::remove_file(p);
    }
    Ok(new)
}

#[tauri::command]
async fn backup_save(app: AppHandle, id: String) -> Result<String, String> {
    let g = app.state::<AppState>().lib.lock().unwrap().iter().find(|g| g.id == id).cloned().ok_or("Jeu introuvable")?;
    Ok(backup_game(&app, &g).await?.text())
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

/// Waits for the end of the game: no network, no notification meanwhile. Also a game Ultimate does not follow,
/// or anything else Windows sees in full screen.
async fn quiet() {
    while sessions::any() || win::full_screen() {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

async fn watch_deals(app: AppHandle) {
    loop {
        quiet().await;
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
            quiet().await; // a game may have started meanwhile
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
            let _ = st.user.edit(|cur| { cur.seen_free = u.seen_free; cur.seen_deals = u.seen_deals; });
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
    st.customs.get()
}

fn custom_game(c: Custom) -> Game {
    let p = PathBuf::from(&c.exe);
    Game {
        id: c.id,
        source: "pc".into(),
        name: c.name,
        steam_appid: c.steam_appid,
        install_path: p.parent().map(|p| p.to_string_lossy().to_string()),
        installed: p.exists(),
        launch: c.exe,
        ..Default::default()
    }
}
fn custom_games(st: &AppState) -> Vec<Game> {
    customs(st).into_iter().map(custom_game).collect()
}

/// A game added or changed by hand shows at once, even during a scan; its art comes with the next one.
fn show_custom(app: &AppHandle, c: Custom) {
    let st = app.state::<AppState>();
    let mut g = custom_game(c);
    let l = {
        let mut lib = st.lib.lock().unwrap();
        g.tracked_min = st.tracked.read(|t| t.get(&g.id).copied().unwrap_or(0));
        g.playtime_min = g.tracked_min;
        match lib.iter_mut().find(|x| x.id == g.id) {
            // what it shows (art, genres) stays until the store answers about the new name
            Some(old) => *old = Game { name: g.name, launch: g.launch, install_path: g.install_path, installed: g.installed, enriched: old.enriched && old.steam_appid == g.steam_appid, steam_appid: g.steam_appid, ..old.clone() },
            None => lib.push(g),
        }
        lib.clone()
    };
    save_lib(&st, &l);
    let _ = app.emit("library", &l);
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
    if let Some(c) = st.customs.ready()?.into_iter().find(|c| c.exe.eq_ignore_ascii_case(&exe)) {
        return Ok(Some(c.id));
    }
    let name = guess_name(&exe);
    let appid = meta::search_steam(&st.http.clone(), &name).await.ok().flatten();
    let id = format!("pc:{:x}", exe.to_lowercase().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3)));
    let fp = exe_fingerprint(&exe);
    let c = Custom { id: id.clone(), name, exe, steam_appid: appid, fp };
    st.customs.edit(|l| l.push(c.clone()))?;
    show_custom(&app, c);
    Ok(Some(id))
}

/// The exe of a hand-added game moved: picks it again. Its time, notes and memo stay. None: cancelled.
#[tauri::command]
async fn move_custom(app: AppHandle, id: String) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let st = app.state::<AppState>();
    let old = st.customs.ready()?.into_iter().find(|c| c.id == id).ok_or("Jeu introuvable")?;
    let (title, filter) = if accounts::fr() { (format!("Où est {} ?", old.name), "Jeux et raccourcis") } else { (format!("Where is {}?", old.name), "Games and shortcuts") };
    let picked = app.dialog().file().set_title(title).add_filter(filter, &["exe", "lnk", "url", "bat"]).blocking_pick_file();
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else { return Ok(None) };
    let exe = path.to_string_lossy().to_string();
    let c = Custom { fp: exe_fingerprint(&exe), exe: exe.clone(), ..old };
    st.customs.edit(|l| l.iter_mut().filter(|x| x.id == id).for_each(|x| *x = c.clone()))?;
    show_custom(&app, c);
    Ok(Some(exe))
}

#[tauri::command]
fn update_custom(app: AppHandle, st: State<AppState>, id: String, name: String, steam_appid: Option<u32>) -> Result<(), String> {
    let c = st.customs.edit(|l| l.iter_mut().find(|c| c.id == id).map(|c| {
        c.name = name.trim().to_string();
        c.steam_appid = steam_appid;
        c.clone()
    }))?.ok_or("Jeu introuvable")?;
    show_custom(&app, c);
    // force fresh metadata for this one
    if let Some(g) = st.lib.lock().unwrap().iter_mut().find(|g| g.id == id) {
        g.enriched = false;
        g.meta_v = 0;
    }
    Ok(())
}

#[tauri::command]
fn remove_custom(st: State<AppState>, id: String) -> Result<(), String> {
    st.customs.edit(|l| l.retain(|c| c.id != id))?;
    st.lib.lock().unwrap().retain(|g| g.id != id);
    Ok(())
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
    st.hltb.get()
}

#[tauri::command]
async fn hltb(app: AppHandle, id: String) -> Result<Option<meta::Hltb>, String> {
    let st = app.state::<AppState>();
    if let Some(v) = st.hltb.read(|c| c.get(&id).cloned()) {
        return Ok(v);
    }
    if vigie::sandbox().is_some() {
        return Err("Mode test : pas de réseau".into());
    }
    let name = st.lib.lock().unwrap().iter().find(|g| g.id == id).map(|g| g.name.clone()).ok_or("Jeu introuvable")?;
    let r = meta::hltb(&st.http.clone(), &name).await?;
    let _ = st.hltb.edit(|c| { c.insert(id, r.clone()); });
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
            let (u, known) = (user(&st), st.hltb.get());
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

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    /// no installer behind this exe: the new version is downloaded by hand
    portable: bool,
    version: String,
    current: String,
    notes: Option<String>,
}

const DEFAULT_UPDATE_URL: &str = "https://github.com/Desarrh/ultimate/releases/latest/download/latest.json";

fn update_url(st: &AppState) -> Option<String> {
    Some(user(st).update_url.filter(|u| u.starts_with("https://")).unwrap_or_else(|| DEFAULT_UPDATE_URL.into()))
}

/// The last answer, kept while this Ultimate runs: the page asks each time the window opens.
static UPDATE: Mutex<Option<(std::time::Instant, Option<UpdateInfo>)>> = Mutex::new(None);

#[tauri::command]
async fn check_update(app: AppHandle, force: Option<bool>) -> Result<Option<UpdateInfo>, String> {
    if force != Some(true) {
        if let Some((_, u)) = UPDATE.lock().unwrap().as_ref().filter(|(t, _)| t.elapsed().as_secs() < 12 * 3600) {
            return Ok(u.clone());
        }
    }
    let u = ask_update(app).await?;
    *UPDATE.lock().unwrap() = Some((std::time::Instant::now(), u.clone()));
    Ok(u)
}

async fn ask_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let Some(url) = update_url(&app.state::<AppState>()) else { return Ok(None) };
    let up = app.updater_builder().endpoints(vec![url.parse::<tauri::Url>().map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?.build().map_err(|e| e.to_string())?;
    match up.check().await.map_err(|e| e.to_string())? {
        Some(u) => Ok(Some(UpdateInfo { portable: portable(), version: u.version.clone(), current: u.current_version.clone(), notes: u.body.clone() })),
        None => Ok(None),
    }
}

/// The installer would leave a portable exe as it is, and put a second Ultimate next to it.
fn portable() -> bool {
    tauri::utils::platform::bundle_type().is_none()
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;
    if portable() {
        return open_target("https://github.com/Desarrh/ultimate/releases/latest");
    }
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
    window::wake(app);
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
    if window::on_screen(app) {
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
            let app = w.app_handle();
            match e {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    if user(&app.state::<AppState>()).close_to_tray {
                        window::hide(app);
                    } else {
                        window::remember(app);
                        app.exit(0);
                    }
                }
                tauri::WindowEvent::Focused(false) => window::remember(app),
                tauri::WindowEvent::Resized(_) => window::resized(app),
                _ => {}
            }
        })
        .setup(move |app| {
            let dir = match test_data_dir() { Some(d) => d, None => app.path().app_data_dir()? };
            fs::create_dir_all(&dir)?;
            let lib: Vec<Game> = load(&dir.join("library.json"));
            app.manage(AppState {
                lib: Mutex::new(lib),
                user: Store::new(&dir, "user.json"),
                customs: Store::new(&dir, "custom.json"),
                memos: Store::new(&dir, "memos.json"),
                tracked: Store::new(&dir, "tracked.json"),
                achsum: Store::new(&dir, "achsum.json"),
                achseen: Store::new(&dir, "achseen.json"),
                hltb: Store::new(&dir, "hltb.json"),
                dir,
                busy: Mutex::new(false),
                again: Default::default(),
                ach_busy: Mutex::new(false),
                http: meta::client(),
            });
            socle::watch(app.handle().clone());
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
            let fr = user(&app.state::<AppState>()).lang == "fr";
            accounts::FR.store(fr, std::sync::atomic::Ordering::Relaxed);
            let menu = tray_menu(app.handle(), fr)?;
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("icon"))
                .tooltip("Ultimate")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, ev| match ev.id.as_ref() {
                    "open" => window::show(app, true),
                    "quit" => {
                        window::remember(app);
                        app.exit(0);
                    }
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
            tauri::async_runtime::spawn(watch_counters(app.handle().clone()));
            let data = app.state::<AppState>().dir.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
                vault::daily(&data);
                std::thread::sleep(std::time::Duration::from_secs(3600));
            });
            sessions::watch(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![get_cached, refresh, launch, open_folder, open_url, open_store, news, free_games, get_memos, set_memo, accounts_status, set_steam_key, epic_login, epic_connect, epic_disconnect, get_achsum, achievements, sync_achievements, set_wallpaper, get_wallpaper, image_accent, get_user, set_user, get_activity, friends, wishlist, steam_free_games, gog_free_games, screenshots, open_path, backup_save, open_backups, add_custom, update_custom, move_custom, remove_custom, list_saves, restore_save, set_cover, vault::export_data, vault::import_data, steam_search, hltb, get_hltb, check_update, install_update, app_version, vigie_status, dev_state, dev_kill, game_memory, game_mode_end, take_cli, show_window, window::boot_info, test_mode, hw_info, game_settings, apply_settings, restore_settings, socle::socle_read, socle::socle_backup])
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

    #[test]
    fn achievements_asked_only_when_needed() {
        let day = 86400;
        let l: Vec<_> = (0..200u64).map(|i| super::Game { id: format!("steam:{i}"), playtime_min: 60 + i, ..Default::default() }).collect();
        let due = |at: u64, now: u64| l.iter().filter(|g| super::ach_due(g, Some(&[g.playtime_min, at]), now)).count();
        assert_eq!(l.iter().filter(|g| super::ach_due(g, None, 0)).count(), 200); // never asked
        assert_eq!((due(0, day), due(0, 19 * day)), (0, 0));
        assert_eq!(due(0, 41 * day), 200);
        assert!((0..40).all(|d| due(0, (d + 1) * day + 1) - due(0, d * day + 1) < 40)); // spread over the month
        assert!(super::ach_due(&l[0], Some(&[l[0].playtime_min - 1, day]), day)); // played since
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
    fn a_double_click_starts_one_game() {
        let o = super::Once(super::Mutex::new(vec![]));
        assert!(o.begin("pc:1") && !o.begin("pc:1"), "the UAC prompt is still there");
        assert!(o.begin("pc:2"), "another game");
        o.end("pc:1", true);
        assert!(!o.begin("pc:1"), "started an instant ago");
        o.end("pc:2", false);
        assert!(o.begin("pc:2"), "refused: may be asked again");
    }

    #[test]
    fn a_missing_answer_never_erases_achievements() {
        let l = |ok, unlocked, total| super::accounts::AchList { ok, unlocked, total, list: vec![], note: None };
        assert!(!super::better_sum(Some(&[18, 30]), &l(false, 0, 30)), "the player's part did not come");
        assert!(super::better_sum(Some(&[18, 30]), &l(true, 19, 30)));
        assert!(!super::better_sum(Some(&[18, 30]), &l(true, 18, 30)));
        assert!(super::better_sum(None, &l(true, 0, 30)) && !super::better_sum(None, &l(true, 0, 0)));
    }

    #[test]
    fn a_game_the_network_ignored_is_asked_again() {
        let g = |id: &str, a| super::Game { id: id.into(), steam_appid: a, ..Default::default() };
        let tags = super::HashMap::from([(1u64, "rpg".to_string())]);
        let (silent, missed) = (["epic:off".to_string()].into(), [7u32].into());
        assert!(!super::complete(&g("epic:off", None), &tags, &silent, &missed), "offline");
        assert!(super::complete(&g("epic:none", None), &tags, &silent, &missed), "asked, not on Steam");
        assert!(super::complete(&g("steam:5", Some(5)), &tags, &silent, &missed));
        assert!(!super::complete(&g("steam:7", Some(7)), &tags, &silent, &missed), "its batch failed");
        assert!(!super::complete(&g("steam:5", Some(5)), &Default::default(), &silent, &missed), "no list of genres");
    }

    #[test]
    fn links_from_the_web_never_reach_a_store() {
        for u in ["steam://nav/downloads", "steam://uninstall/620", "com.epicgames.launcher://store/library"] { assert!(super::store_link(u), "{u}"); }
        for u in ["steam://run/620//-evil", "steam://uninstall/", "steam://uninstall/6 20", "goggalaxy://x", "https://x", "file:///c:/x.exe"] { assert!(!super::store_link(u), "{u}"); }
        assert!(super::open_url("steam://uninstall/620".into()).is_err());
    }

    #[test]
    fn a_refused_wallpaper_leaves_the_old_one() {
        let d = std::env::temp_dir().join(format!("ultimate-wp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("wallpaper-1.jpg"), b"old").unwrap();
        let n = || std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect::<Vec<_>>();
        assert!(super::wallpaper(&d, "data:image/webp;base64,UklGRg==").is_err());
        assert_eq!(n(), ["wallpaper-1.jpg"]);
        let mut png = vec![];
        image::DynamicImage::new_rgb8(2, 2).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        use base64::Engine;
        super::wallpaper(&d, &format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))).unwrap();
        assert!(n().len() == 1 && n()[0] != "wallpaper-1.jpg");
        super::wallpaper(&d, "").unwrap();
        assert!(n().is_empty());
        let _ = std::fs::remove_dir_all(&d);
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
