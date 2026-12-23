//! Play sessions, followed by one thread that looks at the running processes:
//! - a game launched from Ultimate: any process inside its folder (Steam, Epic, GOG, hand-added exe);
//! - a hand-added exe, however it was started.
//!
//! The session is written to `sessions.json` every minute. If Ultimate stops while a game runs, the next
//! start goes on with it (same process still there) or closes it with the time known so far. Time spent
//! with the PC asleep is never counted.

use crate::{activity, win, AppState};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::{Condvar, Mutex}, time::{Duration, Instant, UNIX_EPOCH}};
use tauri::{AppHandle, Manager};

/// Nothing seen this long after a launch: tell the user (they may still have to answer their store).
const WARN: Duration = Duration::from_secs(20);
/// A store can take long (update, cloud saves): the game is still waited for until then.
const GIVE_UP: Duration = Duration::from_secs(240);
const SAVE_EVERY: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Session {
    pub id: String,
    /// lower-case folder ending with '\': any process inside means the game runs
    pub dir: Option<String>,
    /// hand-added game: lower-case path of its exe
    pub exe: Option<String>,
    /// hand-added game: its processes, i.e. its exe and what it started from its own folder. The exe may be a
    /// launcher that closes once the game runs, in a folder shared with other programs
    pub pids: Vec<u32>,
    /// add the minutes to the game's playtime at the end (not for Steam, which counts its own)
    pub count: bool,
    pub game_mode: bool,
    /// seconds played, and the same per local day
    pub secs: u64,
    pub days: BTreeMap<String, u64>,
    /// last time the game was seen running: wall clock (unix s), and awake clock (s since boot, sleep excluded)
    pub seen: u64,
    pub awake: u64,
}

impl Session {
    /// Is the game running?
    fn look(&mut self, live: &[win::Proc]) -> bool {
        let here = |p: &win::Proc| self.dir.as_ref().is_some_and(|d| p.path.starts_with(d.as_str()));
        let Some(exe) = &self.exe else {
            self.pids = live.iter().filter(|p| here(p)).map(|p| p.pid).collect();
            return !self.pids.is_empty();
        };
        let mut now: Vec<u32> = live.iter().filter(|p| p.path == *exe || (here(p) && self.pids.contains(&p.pid))).map(|p| p.pid).collect();
        // `pids` also holds what ran at the last look and is gone since: its children are still known by it
        while let Some(p) = live.iter().find(|p| here(p) && !now.contains(&p.pid) && (now.contains(&p.parent) || self.pids.contains(&p.parent))) {
            now.push(p.pid);
        }
        self.pids = now;
        !self.pids.is_empty()
    }
    /// The game still runs: adds the time since the last look, `cap` seconds at most.
    fn advance(&mut self, c: Clock, cap: u64, day: &str) {
        let dt = c.awake.saturating_sub(self.awake).min(c.wall.saturating_sub(self.seen)).min(cap);
        if dt > 0 {
            self.secs += dt;
            *self.days.entry(day.into()).or_default() += dt;
        }
        self.seen = c.wall;
        self.awake = c.awake;
    }
}

#[derive(Clone, Copy)]
struct Clock {
    wall: u64,
    awake: u64,
}
impl Clock {
    fn now() -> Self {
        let mut t = 0u64;
        // SAFETY: writes one u64
        unsafe { windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime(&mut t) };
        Clock { wall: crate::now(), awake: t / 10_000_000 }
    }
}

struct Pending {
    s: Session,
    at: Instant,
    warned: bool,
    /// already seen running once: a game that dies at once is not a session
    glimpsed: bool,
    /// started from its own exe (not through a store)
    direct: bool,
}

struct State {
    pending: Vec<Pending>,
    active: Vec<Session>,
}
static STATE: Mutex<State> = Mutex::new(State { pending: vec![], active: vec![] });
static WAKE: Condvar = Condvar::new();

/// Is a game launched from Ultimate, or a hand-added one, running or about to?
pub fn any() -> bool {
    let s = STATE.lock().unwrap();
    !s.pending.is_empty() || !s.active.is_empty()
}
/// Is this very game running or about to?
pub fn runs(id: &str) -> bool {
    let s = STATE.lock().unwrap();
    s.pending.iter().any(|p| p.s.id == id) || s.active.iter().any(|a| a.id == id)
}
pub fn playing() -> bool {
    !STATE.lock().unwrap().active.is_empty()
}

pub fn folder(dir: &str) -> String {
    let d = dir.to_lowercase();
    if d.ends_with('\\') { d } else { d + "\\" }
}

/// A game was just launched: wait for it. False if it is already followed.
pub fn launched(s: Session, direct: bool) -> bool {
    let mut st = STATE.lock().unwrap();
    if st.pending.iter().any(|p| p.s.id == s.id) || st.active.iter().any(|a| a.id == s.id) {
        return false;
    }
    st.pending.push(Pending { s, at: Instant::now(), warned: false, glimpsed: false, direct });
    WAKE.notify_all();
    true
}

/// What a session left by a previous Ultimate becomes: the same process still runs (go on, the time in
/// between counts), another one runs (close it and follow the new one), or none (close it).
#[derive(Debug, PartialEq)]
enum Left { Same, Other, Gone }
fn left_over(s: &Session, c: Clock, running: bool, oldest_start: Option<u64>) -> Left {
    if !running {
        return Left::Gone;
    }
    // awake clock going back: the PC restarted since
    if c.awake >= s.awake && oldest_start.is_some_and(|t| t <= s.seen) { Left::Same } else { Left::Other }
}

fn file(app: &AppHandle) -> std::path::PathBuf {
    app.state::<AppState>().dir.join("sessions.json")
}

pub fn watch(app: AppHandle) {
    std::thread::spawn(move || {
        resume(&app);
        let mut saved = Instant::now();
        loop {
            {
                let st = STATE.lock().unwrap();
                let wait = if !st.pending.is_empty() { 2 } else if !st.active.is_empty() { 15 } else { 20 };
                drop(WAKE.wait_timeout(st, Duration::from_secs(wait)).unwrap());
            }
            let changed = tick(&app);
            if changed || (saved.elapsed() >= SAVE_EVERY && playing()) {
                let active = STATE.lock().unwrap().active.clone();
                let _ = crate::save(&file(&app), &active);
                saved = Instant::now();
            }
        }
    });
}

fn resume(app: &AppHandle) {
    let old: Vec<Session> = crate::load(&file(app));
    if old.is_empty() {
        return;
    }
    let (live, c, day) = (win::processes(), Clock::now(), activity::today());
    for mut s in old {
        let running = s.look(&live);
        let oldest = s.pids.iter().copied().filter_map(win::started).filter_map(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).min();
        if s.game_mode {
            crate::GAME_SESSIONS.start(); // Lookout already knows: nothing is sent
            crate::GAME_SESSIONS.seen();
        }
        match left_over(&s, c, running, oldest) {
            Left::Same => {
                s.advance(c, u64::MAX, &day);
                STATE.lock().unwrap().active.push(s);
            }
            Left::Other => {
                let next = Session { secs: 0, days: BTreeMap::new(), seen: c.wall, awake: c.awake, ..s.clone() };
                STATE.lock().unwrap().active.push(next);
                finish(app, Session { game_mode: false, ..s });
            }
            Left::Gone => finish(app, s),
        }
    }
    let active = STATE.lock().unwrap().active.clone();
    let _ = crate::save(&file(app), &active);
}

/// Games started without Ultimate: hand-added ones, the one Steam says is running, and those of Epic and GOG
/// (their folder tells). Never a program or a demo: some stay open all day.
fn outside(app: &AppHandle) -> Vec<Session> {
    let st = app.state::<AppState>();
    let steam = crate::scan::steam_running();
    let mut l: Vec<Session> = crate::customs(&st).into_iter().filter(|c| c.exe.to_lowercase().ends_with(".exe")).map(|c| {
        let exe = c.exe.to_lowercase();
        Session { id: c.id, dir: std::path::Path::new(&exe).parent().map(|d| folder(&d.to_string_lossy())), exe: Some(exe), count: true, ..Default::default() }
    }).collect();
    l.extend(st.lib.lock().unwrap().iter().filter(|g| is_game(g) && match g.source.as_str() {
        "steam" => steam.is_some() && g.steam_appid == steam,
        "epic" | "gog" => g.installed,
        _ => false,
    }).filter_map(|g| Some(Session { id: g.id.clone(), dir: Some(folder(g.install_path.as_deref().filter(|d| !d.is_empty())?)), count: g.source != "steam", ..Default::default() })));
    l
}
fn is_game(g: &crate::Game) -> bool {
    g.enriched && !g.tags.iter().any(|t| ["Logiciel", "Démo", "Extra"].contains(&t.as_str()))
}

/// One look at the processes. True if a session started or ended.
fn tick(app: &AppHandle) -> bool {
    let outside = outside(app);
    if outside.is_empty() && !any() {
        return false;
    }
    let live = win::processes(); // also sees games started as admin
    let (c, day) = (Clock::now(), activity::today());
    let (mut begun, mut ended, mut slow, mut never) = (vec![], vec![], vec![], vec![]);
    {
        let mut st = STATE.lock().unwrap();
        for mut p in std::mem::take(&mut st.pending) {
            let on = p.s.look(&live);
            if on && !p.glimpsed {
                p.s.seen = c.wall;
                p.s.awake = c.awake;
            }
            let twice = on && p.glimpsed;
            p.glimpsed = on;
            if twice {
                begun.push(p.s);
            } else if p.at.elapsed() >= GIVE_UP {
                never.push(p.s);
            } else {
                if !p.warned && p.at.elapsed() >= WARN {
                    p.warned = true;
                    slow.push((p.s.id.clone(), p.direct));
                }
                st.pending.push(p);
            }
        }
        for mut s in std::mem::take(&mut st.active) {
            if s.look(&live) {
                // a longer gap than a few ticks means the PC slept (whatever kind of sleep)
                s.advance(c, 60, &day);
                st.active.push(s);
            } else {
                ended.push(s);
            }
        }
        for mut s in outside {
            let known = st.active.iter().chain(&begun).any(|x| x.id == s.id) || st.pending.iter().any(|p| p.s.id == s.id);
            (s.seen, s.awake) = (c.wall, c.awake);
            if !known && s.look(&live) {
                begun.push(s);
            }
        }
        st.active.extend(begun.iter().cloned());
    }
    let changed = !begun.is_empty() || !ended.is_empty();
    for s in &begun {
        if s.game_mode {
            crate::GAME_SESSIONS.seen();
        }
        // already running for a while when Ultimate opened: the window the user just asked for stays
        let old = s.pids.iter().copied().filter_map(win::started).min().and_then(|t| t.elapsed().ok()).is_some_and(|t| t > Duration::from_secs(90));
        started(app, &s.id, !old);
    }
    for (id, direct) in slow {
        not_started(app, &id, direct);
    }
    for s in never {
        end_game_mode(app, &s);
    }
    for s in ended {
        finish(app, s);
    }
    changed
}

fn started(app: &AppHandle, id: &str, fresh: bool) {
    let st = app.state::<AppState>();
    let l = {
        let mut lib = st.lib.lock().unwrap();
        if let Some(g) = lib.iter_mut().find(|g| g.id == id) {
            g.last_played = crate::now();
        }
        lib.clone()
    };
    crate::save_lib(&st, &l);
    crate::emit_games(app, |g| g.id == id);
    crate::refresh_tray(app);
    if fresh {
        crate::window::game_started(app);
    }
}

fn end_game_mode(app: &AppHandle, s: &Session) {
    if s.game_mode && crate::GAME_SESSIONS.end() {
        crate::vigie_bg(app, vec!["--apres-jeu".into()], 30);
    }
}

fn not_started(app: &AppHandle, id: &str, direct: bool) {
    let st = app.state::<AppState>();
    let Some((name, source)) = st.lib.lock().unwrap().iter().find(|g| g.id == id).map(|g| (g.name.clone(), g.source.clone())) else { return };
    let fr = crate::user(&st).lang == "fr";
    let store = if source == "epic" { "Epic" } else { "Steam" };
    let msg = match (direct, fr) {
        (true, true) => format!("{name} ne s'est pas lancé"),
        (true, false) => format!("{name} did not start"),
        (false, true) => format!("{name} n'a pas démarré : vois {store}"),
        (false, false) => format!("{name} has not started: check {store}"),
    };
    crate::tell(app, "notstarted", &msg);
}

fn finish(app: &AppHandle, s: Session) {
    let st = app.state::<AppState>();
    end_game_mode(app, &s);
    let mins = (s.secs + 30) / 60;
    if s.count && mins > 0 {
        let _ = st.tracked.edit(|t| *t.entry(s.id.clone()).or_insert(0) += mins);
    }
    activity::add_session(&st.dir, &s.id, &s.days);
    let l = {
        let mut lib = st.lib.lock().unwrap();
        if let Some(g) = lib.iter_mut().find(|g| g.id == s.id) {
            g.last_played = g.last_played.max(s.seen);
            if s.count {
                g.tracked_min += mins;
                g.playtime_min += mins;
            }
        }
        lib.clone()
    };
    crate::save_lib(&st, &l);
    crate::emit_games(app, |g| g.id == s.id);
    if !playing() {
        crate::window::game_ended(app);
    }
    if mins > 0 && crate::user(&st).auto_backup {
        if let Some(g) = l.into_iter().find(|g| g.id == s.id) {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Some(s) = crate::backup_game(&app, &g).await.ok().filter(|s| !s.same) {
                    crate::notify(&app, &g.name, &s.short());
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s() -> Session {
        Session { id: "pc:1".into(), seen: 1000, awake: 500, ..Default::default() }
    }

    #[test]
    fn sleep_is_not_counted() {
        let mut a = s();
        a.advance(Clock { wall: 1015, awake: 515 }, 60, "d1");
        // two hours asleep: the awake clock did not move
        a.advance(Clock { wall: 8230, awake: 530 }, 60, "d1");
        // a sleep the awake clock does not see (modern standby): one tick at most
        a.advance(Clock { wall: 15430, awake: 7730 }, 60, "d2");
        assert_eq!(a.secs, 15 + 15 + 60);
        assert_eq!(a.days["d1"], 30);
        assert_eq!(a.days["d2"], 60);
    }

    #[test]
    fn session_left_by_a_crash() {
        let a = s();
        let later = Clock { wall: 1600, awake: 1100 };
        assert_eq!(left_over(&a, later, true, Some(900)), Left::Same);
        assert_eq!(left_over(&a, later, true, Some(1200)), Left::Other); // started again since
        assert_eq!(left_over(&a, Clock { wall: 1600, awake: 40 }, true, Some(1590)), Left::Other); // PC restarted
        assert_eq!(left_over(&a, later, false, None), Left::Gone);
        let mut b = a.clone();
        b.advance(later, u64::MAX, "d");
        assert_eq!(b.secs, 600); // the time without Ultimate counts
    }

    #[test]
    fn which_process_is_the_game() {
        let p = |pid, parent, path: &str| win::Proc { pid, parent, path: path.into() };
        let live = vec![p(1, 0, r"d:\jeux\a\launcher.exe"), p(2, 0, r"d:\jeux\ab\x.exe")];
        // from a store: anything in its own folder
        let mut a = Session { dir: Some(folder(r"D:\Jeux\A")), ..s() };
        assert!(a.look(&live) && a.pids == [1]);
        // added by hand: another program of the same folder is not the game
        let hand = |exe: &str, dir: &str| Session { exe: Some(exe.into()), dir: Some(folder(dir)), ..s() };
        assert!(!hand(r"d:\jeux\a\game.exe", r"D:\Jeux\a").look(&live));
        // a launcher that closes once the game runs: the game is still followed, and its children
        let mut b = hand(r"d:\jeux\a\launcher.exe", r"D:\Jeux\a");
        assert!(b.look(&live));
        assert!(b.look(&[p(5, 1, r"d:\jeux\a\bin\game.exe"), p(6, 1, r"c:\web\browser.exe"), p(7, 3, r"d:\jeux\a\other.exe")]));
        assert_eq!(b.pids, [5], "not the web page it opened, nor a program started by hand");
        assert!(b.look(&[p(8, 5, r"d:\jeux\a\bin\render.exe")]));
        assert!(!b.look(&[p(7, 3, r"d:\jeux\a\other.exe")]));
        // the launcher closed before the first look: known from the launch itself
        let mut c = Session { pids: vec![1], ..hand(r"d:\jeux\a\launcher.exe", r"D:\Jeux\a") };
        assert!(c.look(&[p(5, 1, r"d:\jeux\a\bin\game.exe")]));
    }
}
