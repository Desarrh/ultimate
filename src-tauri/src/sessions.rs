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
use tauri::{AppHandle, Emitter, Manager};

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
    /// hand-added game: lower-case path of its exe, the only process whose time counts
    pub exe: Option<String>,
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
    /// (is the game running, is it the process whose time counts)
    fn running(&self, live: &[(u32, String)]) -> (bool, bool) {
        let exe = self.exe.as_ref().is_some_and(|e| live.iter().any(|(_, p)| p == e));
        let dir = self.dir.as_ref().is_some_and(|d| live.iter().any(|(_, p)| p.starts_with(d.as_str())));
        (exe || dir, if self.exe.is_some() { exe } else { dir })
    }
    fn pids<'a>(&'a self, live: &'a [(u32, String)]) -> impl Iterator<Item = u32> + 'a {
        live.iter().filter(|(_, p)| match &self.exe { Some(e) => p == e, None => self.dir.as_ref().is_some_and(|d| p.starts_with(d.as_str())) }).map(|(pid, _)| *pid)
    }
    /// The game still runs: adds the time since the last look, `cap` seconds at most.
    fn advance(&mut self, c: Clock, counts: bool, cap: u64, day: &str) {
        let dt = c.awake.saturating_sub(self.awake).min(c.wall.saturating_sub(self.seen)).min(cap);
        if counts && dt > 0 {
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
                crate::save(&file(&app), &active);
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
        let (running, counts) = s.running(&live);
        let oldest = s.pids(&live).filter_map(win::started).filter_map(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).min();
        if s.game_mode {
            crate::GAME_SESSIONS.start(); // Lookout already knows: nothing is sent
            crate::GAME_SESSIONS.seen();
        }
        match left_over(&s, c, running, oldest) {
            Left::Same => {
                s.advance(c, counts, u64::MAX, &day);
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
    crate::save(&file(app), &active);
}

/// One look at the processes. True if a session started or ended.
fn tick(app: &AppHandle) -> bool {
    let customs: Vec<(String, String)> = crate::customs(&app.state::<AppState>()).into_iter()
        .filter(|c| c.exe.to_lowercase().ends_with(".exe")).map(|c| (c.id, c.exe.to_lowercase())).collect();
    if customs.is_empty() && !any() {
        return false;
    }
    let live = win::processes(); // also sees games started as admin
    let (c, day) = (Clock::now(), activity::today());
    let (mut begun, mut ended, mut slow, mut never) = (vec![], vec![], vec![], vec![]);
    {
        let mut st = STATE.lock().unwrap();
        for mut p in std::mem::take(&mut st.pending) {
            let on = p.s.running(&live).0;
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
            let (running, counts) = s.running(&live);
            if running {
                // a longer gap than a few ticks means the PC slept (whatever kind of sleep)
                s.advance(c, counts, 60, &day);
                st.active.push(s);
            } else {
                ended.push(s);
            }
        }
        for (id, exe) in customs {
            let known = st.active.iter().chain(&begun).any(|s| s.id == id);
            if !known && live.iter().any(|(_, p)| *p == exe) {
                begun.push(Session { id, exe: Some(exe), count: true, seen: c.wall, awake: c.awake, ..Default::default() });
            }
        }
        st.active.extend(begun.iter().cloned());
    }
    let changed = !begun.is_empty() || !ended.is_empty();
    for s in &begun {
        if s.game_mode {
            crate::GAME_SESSIONS.seen();
        }
        started(app, &s.id);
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

fn started(app: &AppHandle, id: &str) {
    let st = app.state::<AppState>();
    let l = {
        let mut lib = st.lib.lock().unwrap();
        if let Some(g) = lib.iter_mut().find(|g| g.id == id) {
            g.last_played = crate::now();
        }
        lib.clone()
    };
    crate::save(&st.dir.join("library.json"), &l);
    let _ = app.emit("library", &l);
    crate::window::game_started(app);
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
        (false, true) => format!("{name} n'a pas encore démarré : regarde la fenêtre de {store}"),
        (false, false) => format!("{name} has not started yet: check the {store} window"),
    };
    crate::tell(app, "notstarted", &msg);
}

fn finish(app: &AppHandle, s: Session) {
    let st = app.state::<AppState>();
    end_game_mode(app, &s);
    let mins = (s.secs + 30) / 60;
    if s.count && mins > 0 {
        let mut t = st.tracked.lock().unwrap();
        *t.entry(s.id.clone()).or_insert(0) += mins;
        crate::save(&st.dir.join("tracked.json"), &*t);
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
    crate::save(&st.dir.join("library.json"), &l);
    let _ = app.emit("library", &l);
    if !playing() {
        crate::window::game_ended(app);
    }
    if mins > 0 && crate::user(&st).auto_backup {
        if let Some(g) = l.into_iter().find(|g| g.id == s.id) {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Ok((n, _)) = crate::backup_game(&app, &g).await {
                    let fr = crate::user(&app.state::<AppState>()).lang == "fr";
                    crate::notify(&app, &g.name, &if fr { format!("Sauvegarde : {n} fichier(s)") } else { format!("Backup: {n} file(s)") });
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
        a.advance(Clock { wall: 1015, awake: 515 }, true, 60, "d1");
        // two hours asleep: the awake clock did not move
        a.advance(Clock { wall: 8230, awake: 530 }, true, 60, "d1");
        // a sleep the awake clock does not see (modern standby): one tick at most
        a.advance(Clock { wall: 15430, awake: 7730 }, true, 60, "d2");
        assert_eq!(a.secs, 15 + 15 + 60);
        assert_eq!(a.days["d1"], 30);
        assert_eq!(a.days["d2"], 60);
        // alive, but not the process that counts
        a.advance(Clock { wall: 15445, awake: 7745 }, false, 60, "d2");
        assert_eq!((a.secs, a.seen), (90, 15445));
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
        b.advance(later, true, u64::MAX, "d");
        assert_eq!(b.secs, 600); // the time without Ultimate counts
    }

    #[test]
    fn which_process_is_the_game() {
        let live = vec![(1, r"d:\jeux\a\launcher.exe".to_string()), (2, r"d:\jeux\ab\x.exe".to_string())];
        let mut a = Session { dir: Some(folder(r"D:\Jeux\A")), ..s() };
        assert_eq!(a.running(&live), (true, true));
        a.exe = Some(r"d:\jeux\a\game.exe".into());
        assert_eq!(a.running(&live), (true, false)); // alive through its folder, time not counted
        a.dir = Some(folder(r"D:\Jeux\c"));
        assert_eq!(a.running(&live), (false, false));
    }
}
