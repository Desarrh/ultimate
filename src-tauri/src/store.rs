//! Data files (JSON). A file another program holds for a moment is not an empty file: it is read again,
//! and never written over until it could be read. Writes are whole or not at all.

use serde::{de::DeserializeOwned, Serialize};
use std::{collections::BTreeSet, fs, io, path::{Path, PathBuf}, sync::{atomic::{AtomicU32, Ordering}, Mutex}, time::Duration};

/// Waits before each try, in ms: under a second in all.
const TRIES: [u64; 6] = [0, 20, 50, 100, 250, 400];

/// Files that exist but could not be read: writing them now would erase what they hold.
static UNREAD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn locked(p: &Path) -> String {
    let n = p.file_name().unwrap_or_default().to_string_lossy();
    if crate::accounts::fr() { format!("{n} est utilisé par un autre programme : rien n'est enregistré") } else { format!("{n} is used by another program: nothing is saved") }
}

fn patient<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut last = io::Error::other("");
    for ms in TRIES {
        std::thread::sleep(Duration::from_millis(ms));
        match f() {
            Err(e) if e.kind() != io::ErrorKind::NotFound => last = e,
            r => return r,
        }
    }
    Err(last)
}

/// Reads a data file; no file: the default. A damaged one (or a field whose type changed) is put aside as
/// `<name>.illisible-<time>`: the next write would otherwise erase it for good. `Err`: it is there but could
/// not be read.
pub fn try_load<T: DeserializeOwned + Default>(p: &Path) -> Result<T, String> {
    let unread = |yes: bool| {
        let mut u = UNREAD.lock().unwrap();
        if yes { u.insert(p.into()) } else { u.remove(p) };
    };
    let b = match patient(|| fs::read(p)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            unread(false);
            return Ok(T::default());
        }
        Err(_) => {
            unread(true);
            return Err(locked(p));
        }
    };
    let v = serde_json::from_slice(&b);
    if v.is_err() && b.iter().any(|c| !c.is_ascii_whitespace()) {
        let aside = p.with_extension(format!("illisible-{}", crate::now()));
        if patient(|| fs::rename(p, &aside)).is_err() {
            unread(true);
            return Err(locked(p));
        }
        unread(false);
        // the copy of the day (see vault.rs) knows what it held
        if let Some(v) = crate::vault::last_good(p).and_then(|v| serde_json::from_value::<T>(v.clone()).ok().map(|t| (t, v))) {
            let _ = save(p, &v.1);
            return Ok(v.0);
        }
    }
    unread(false);
    Ok(v.unwrap_or_default())
}

pub fn load<T: DeserializeOwned + Default>(p: &Path) -> T {
    try_load(p).unwrap_or_default()
}

/// The last `load` of this file failed: what the program holds is not what the file holds.
pub fn unread(p: &Path) -> bool {
    UNREAD.lock().unwrap().contains(p)
}

/// Atomic write: a temporary file flushed to disk, then renamed over the old one.
pub fn save<T: Serialize>(p: &Path, v: &T) -> Result<(), String> {
    use std::io::Write;
    static N: AtomicU32 = AtomicU32::new(0);
    if unread(p) {
        return Err(locked(p));
    }
    let b = serde_json::to_vec(v).map_err(|e| e.to_string())?;
    // its own name: two threads may write the same file
    let tmp = p.with_extension(format!("tmp{}", N.fetch_add(1, Ordering::Relaxed)));
    let r = fs::File::create(&tmp).and_then(|mut f| { f.write_all(&b)?; f.sync_all() }).map_err(|e| e.to_string())
        .and_then(|_| patient(|| fs::rename(&tmp, p)).map_err(|_| locked(p)));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// A data file kept in memory: read once, written at each change.
pub struct Store<T> {
    path: PathBuf,
    v: Mutex<Option<T>>,
}

impl<T: Serialize + DeserializeOwned + Default + Clone> Store<T> {
    pub fn new(dir: &Path, name: &str) -> Self {
        let path = dir.join(name);
        let v = Mutex::new(try_load(&path).ok());
        Store { path, v }
    }
    /// What it holds, or why it could not be read yet.
    pub fn ready(&self) -> Result<T, String> {
        let mut v = self.v.lock().unwrap();
        if v.is_none() {
            *v = Some(try_load(&self.path)?);
        }
        Ok(v.clone().unwrap())
    }
    /// The file changed under it (import).
    pub fn reload(&self) -> Result<(), String> {
        *self.v.lock().unwrap() = Some(try_load(&self.path)?);
        Ok(())
    }
    /// The default while the file cannot be read.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        let mut v = self.v.lock().unwrap();
        if v.is_none() {
            *v = try_load(&self.path).ok();
        }
        match v.as_ref() { Some(x) => f(x), None => f(&T::default()) }
    }
    pub fn get(&self) -> T {
        self.read(T::clone)
    }
    /// Changes it and writes it. The change stays in memory if the disk refuses it: the next one writes both.
    pub fn edit<R>(&self, f: impl FnOnce(&mut T) -> R) -> Result<R, String> {
        let mut v = self.v.lock().unwrap();
        if v.is_none() {
            *v = Some(try_load(&self.path)?);
        }
        let x = v.as_mut().unwrap();
        let r = f(x);
        save(&self.path, x).map(|_| r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ultimate-store-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn hold(p: &Path) -> fs::File {
        fs::OpenOptions::new().read(true).share_mode(0).open(p).unwrap() // antivirus, backup…
    }

    #[test]
    fn a_locked_file_is_not_an_empty_one() {
        let d = dir("lock");
        let p = d.join("user.json");
        save(&p, &vec!["a", "b"]).unwrap();
        let h = hold(&p);
        assert!(try_load::<Vec<String>>(&p).is_err());
        let mut l: Vec<String> = load(&p);
        drop(h);
        l.push("c".into());
        assert!(save(&p, &l).is_err(), "it was never read");
        assert_eq!(load::<Vec<String>>(&p), ["a", "b"]);
        save(&p, &["d"]).unwrap(); // read since: allowed again
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "no leftover");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_short_lock_goes_unnoticed() {
        let d = dir("short");
        let p = d.join("x.json");
        save(&p, &1).unwrap();
        let h = hold(&p);
        let t = std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(120)); drop(h) });
        assert_eq!(try_load::<i32>(&p), Ok(1));
        t.join().unwrap();
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn store_waits_for_its_file() {
        let d = dir("store");
        save(&d.join("s.json"), &vec![1, 2]).unwrap();
        let h = hold(&d.join("s.json"));
        let s: Store<Vec<i32>> = Store::new(&d, "s.json");
        assert!(s.ready().is_err() && s.get().is_empty());
        assert!(s.edit(|v| v.push(9)).is_err());
        drop(h);
        s.edit(|v| v.push(3)).unwrap();
        assert_eq!(load::<Vec<i32>>(&d.join("s.json")), [1, 2, 3]);
        assert_eq!(s.ready().unwrap(), [1, 2, 3]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_file_is_put_aside() {
        let d = dir("bad");
        let p = d.join("user.json");
        fs::write(&p, b"{\"favorites\": 3").unwrap(); // truncated
        assert!(load::<Vec<i32>>(&p).is_empty());
        assert!(!p.exists());
        assert!(fs::read_dir(&d).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("user.illisible-")));
        save(&p, &[1]).unwrap();
        assert_eq!(load::<Vec<i32>>(&p), [1]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn two_threads_write_the_same_file() {
        let d = dir("two");
        let p = d.join("l.json");
        for _ in 0..10 {
            std::thread::scope(|s| { for n in [300, 900] { let p = &p; s.spawn(move || save(p, &vec![n; n]).unwrap()); } });
            let v: Vec<usize> = load(&p);
            assert!(!v.is_empty() && v.iter().all(|x| *x == v.len()));
        }
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&d);
    }
}
