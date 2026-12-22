//! Minutes played per local day and per game (`activity.json`), for the calendar and the recaps.
//! Two sources: the sessions followed by Ultimate, and the growth of each store's own counter between
//! two snapshots (games played without Ultimate). Minutes known from a session are not added twice.

use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, HashMap}, path::{Path, PathBuf}, sync::Mutex};

pub type Days = BTreeMap<String, HashMap<String, u64>>;

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Activity {
    pub days: Days,
    /// days that hold what was played since an older one (Ultimate was closed meanwhile): day -> that older day
    pub since: BTreeMap<String, String>,
    /// session minutes the store's counter has not shown yet
    ahead: HashMap<String, u64>,
}

static LOCK: Mutex<()> = Mutex::new(());

fn file(dir: &Path) -> PathBuf {
    dir.join("activity.json")
}

/// Days since 1970 -> "2024-03-14".
pub fn ymd(days: i64) -> String {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}
/// The reverse: "2024-03-14" -> days since 1970.
fn num(day: &str) -> Option<i64> {
    let mut p = day.split('-').map(|x| x.parse::<i64>());
    let (y, m, d) = (p.next()?.ok()?, p.next()?.ok()?, p.next()?.ok()?);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    Some(era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468)
}

/// Local day of a unix time (with the offset of right now: an hour off around a clock change).
pub fn local_day(ts: u64) -> String {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION, TIME_ZONE_ID_INVALID};
    // SAFETY: the struct is plain data, filled by the call
    let minutes = unsafe {
        let mut z: TIME_ZONE_INFORMATION = std::mem::zeroed();
        match GetTimeZoneInformation(&mut z) {
            TIME_ZONE_ID_INVALID => 0,
            2 => z.Bias + z.DaylightBias,
            _ => z.Bias + z.StandardBias,
        }
    };
    ymd((ts as i64 - minutes as i64 * 60).div_euclid(86400))
}
pub fn today() -> String {
    local_day(crate::now())
}

fn read(dir: &Path) -> Activity {
    let p = file(dir);
    if p.exists() {
        return crate::load(&p);
    }
    // first run of this version: rebuilt from the snapshots already there
    let h: Days = crate::load(&dir.join("history.json"));
    let mut a = Activity::default();
    let mut prev: Option<(&String, &HashMap<String, u64>)> = None;
    for (day, now) in &h {
        if let Some(p) = prev {
            grow(&mut a, p, now, day, |_| None);
        }
        prev = Some((day, now));
    }
    a
}

/// Adds what the counters gained since the previous snapshot. `last`: local day a game was last played.
fn grow(a: &mut Activity, prev: (&String, &HashMap<String, u64>), now: &HashMap<String, u64>, day: &str, last: impl Fn(&str) -> Option<String>) {
    let gap = (num(day).unwrap_or(0) - num(prev.0).unwrap_or(0)).max(0) as u64;
    for (id, m) in now {
        let mut gain = m.saturating_sub(prev.1.get(id).copied().unwrap_or(0));
        // more than the time that passed: an account was just connected, not an evening of play
        if gain == 0 || gain > 1440 * (gap + 1) {
            continue;
        }
        if let Some(k) = a.ahead.get_mut(id) {
            let known = gain.min(*k);
            gain -= known;
            *k -= known;
        }
        if gain > 0 {
            let on = last(id).filter(|d| d.as_str() > prev.0.as_str() && d.as_str() <= day).unwrap_or_else(|| day.to_string());
            // two hours or more over several days: maybe several evenings, only their sum is known
            if gain >= 120 && num(&on).zip(num(prev.0)).is_some_and(|(d, p)| d - p > 1) {
                a.since.entry(on.clone()).and_modify(|s| if *s > *prev.0 { *s = prev.0.clone() }).or_insert_with(|| prev.0.clone());
            }
            *a.days.entry(on).or_default().entry(id.clone()).or_default() += gain;
        }
    }
    a.ahead.retain(|_, v| *v > 0);
}

/// New snapshot of the counters.
pub fn snapshot(dir: &Path, prev: Option<(&String, &HashMap<String, u64>)>, now: &HashMap<String, u64>, last: impl Fn(&str) -> Option<String>) {
    let _g = LOCK.lock().unwrap();
    let mut a = read(dir);
    if let Some(p) = prev {
        grow(&mut a, p, now, &today(), last);
    }
    let _ = crate::save(&file(dir), &a);
}

/// End of a session: seconds per local day.
pub fn add_session(dir: &Path, id: &str, secs: &BTreeMap<String, u64>) {
    let _g = LOCK.lock().unwrap();
    let mut a = read(dir);
    for (day, s) in secs {
        let m = (s + 30) / 60;
        if m > 0 {
            *a.days.entry(day.clone()).or_default().entry(id.into()).or_default() += m;
            *a.ahead.entry(id.into()).or_default() += m;
        }
    }
    let _ = crate::save(&file(dir), &a);
}

/// What the page shows.
#[derive(Serialize)]
pub struct Log { pub days: Days, pub since: BTreeMap<String, String> }

pub fn log(dir: &Path) -> Log {
    let _g = LOCK.lock().unwrap();
    let a = read(dir);
    Log { days: a.days, since: a.since }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn m(v: &[(&str, u64)]) -> HashMap<String, u64> {
        v.iter().map(|(k, n)| (k.to_string(), *n)).collect()
    }

    #[test]
    fn dates_both_ways() {
        assert_eq!(ymd(0), "1970-01-01");
        assert_eq!(ymd(1710432249 / 86400), "2024-03-14");
        assert_eq!(ymd(951782400 / 86400), "2000-02-29");
        for d in [0, 11016, 19796, 20806, 47540] {
            assert_eq!(num(&ymd(d)), Some(d));
        }
        assert_eq!(num("x"), None);
    }

    #[test]
    fn counters_and_sessions_are_not_added_twice() {
        let mut a = Activity::default();
        let d1 = "2026-12-01".to_string();
        a.ahead = m(&[("steam:1", 40)]);
        a.days.entry("2026-12-02".into()).or_default().insert("steam:1".into(), 40);
        let last = |id: &str| (id == "steam:2").then(|| "2026-12-03".to_string());
        // steam:1 gained 100 of which 40 came from a followed session; steam:2 was played the day before;
        // steam:3 is an account connected today
        grow(&mut a, (&d1, &m(&[("steam:1", 10), ("steam:2", 5)])), &m(&[("steam:1", 110), ("steam:2", 35), ("steam:3", 90000)]), "2026-12-04", last);
        assert_eq!(a.days["2026-12-04"]["steam:1"], 60);
        assert_eq!(a.days["2026-12-03"]["steam:2"], 30);
        assert!(a.days.values().all(|d| !d.contains_key("steam:3")));
        assert!(a.ahead.is_empty());
    }

    #[test]
    fn several_evenings_at_once_are_said_so() {
        let mut a = Activity::default();
        let (d14, last) = ("2026-12-14".to_string(), |_: &str| Some("2026-12-17".to_string()));
        grow(&mut a, (&d14, &m(&[("steam:1", 0), ("steam:2", 0)])), &m(&[("steam:1", 360), ("steam:2", 40)]), "2026-12-18", last);
        assert_eq!(a.days["2026-12-17"]["steam:1"], 360);
        assert_eq!(a.since["2026-12-17"], d14);
        // the evening of the day before: nothing to add
        let mut b = Activity::default();
        grow(&mut b, (&"2026-12-16".to_string(), &m(&[("steam:1", 0)])), &m(&[("steam:1", 360)]), "2026-12-18", last);
        assert!(b.since.is_empty());
    }

    #[test]
    fn rebuilt_from_the_old_history() {
        let dir = std::env::temp_dir().join(format!("ultimate-act-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("history.json"), r#"{"2026-12-01":{"a":60},"2026-12-02":{"a":90,"b":20}}"#).unwrap();
        let d = log(&dir).days;
        assert_eq!(d["2026-12-02"], m(&[("a", 30), ("b", 20)]));
        assert_eq!(d.len(), 1);
        add_session(&dir, "a", &BTreeMap::from([("2026-12-03".to_string(), 3600)]));
        assert_eq!(log(&dir).days["2026-12-03"]["a"], 60);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
