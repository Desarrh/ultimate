//! Save-game backups using the community Ludusavi manifest (where each game keeps its saves).

use std::{collections::{BTreeSet, HashMap}, fs, path::{Path, PathBuf}, time::{Duration, SystemTime}};

const MANIFEST: &str = "https://raw.githubusercontent.com/mtkennerly/ludusavi-manifest/master/data/manifest.yaml";

pub async fn manifest(c: &reqwest::Client, dir: &Path) -> Result<PathBuf, String> {
    let p = dir.join("ludusavi-manifest.yaml");
    let fresh = fs::metadata(&p).ok().and_then(|m| m.modified().ok()).map(|t| SystemTime::now().duration_since(t).unwrap_or_default() < Duration::from_secs(7 * 86400)).unwrap_or(false);
    if !fresh {
        let r = c.get(MANIFEST).timeout(Duration::from_secs(120)).send().await.map_err(|e| e.to_string())?;
        let b = r.error_for_status().map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
        // whole file or nothing: a truncated manifest would look fresh for 7 days
        let tmp = p.with_extension("yaml.tmp");
        fs::write(&tmp, &b).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
    }
    Ok(p)
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')) {
        s[1..s.len() - 1].replace("\\\"", "\"").replace("''", "'")
    } else {
        s.to_string()
    }
}

/// Save path patterns for a game (Windows ones only).
pub fn patterns(manifest: &Path, name: &str, appid: Option<u32>) -> Vec<String> {
    let Ok(txt) = fs::read_to_string(manifest) else { return vec![] };
    let want = norm(name);
    let mut best: Option<&str> = None;
    let mut block_start = 0usize;
    let mut cur_name = String::new();
    let mut in_steam = false;
    let mut offset = 0usize;
    let mut found_by_id = false;
    let lines: Vec<&str> = txt.split('\n').collect();
    let mut starts: Vec<(usize, String)> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let l = l.trim_end_matches('\r');
        if !l.starts_with(' ') && l.ends_with(':') && !l.starts_with('#') && !l.is_empty() {
            starts.push((i, unquote(&l[..l.len() - 1])));
            cur_name = starts.last().unwrap().1.clone();
            block_start = i;
            in_steam = false;
            if best.is_none() && norm(&cur_name) == want {
                offset = i;
                best = Some("name");
            }
        } else if l == "  steam:" {
            in_steam = true;
        } else if in_steam && l.starts_with("    id: ") {
            if Some(l[8..].trim().parse::<u32>().unwrap_or(0)) == appid && appid.is_some() {
                offset = block_start;
                found_by_id = true;
                break;
            }
        } else if l.starts_with("  ") && !l.starts_with("   ") {
            in_steam = false;
        }
    }
    let _ = cur_name;
    if best.is_none() && !found_by_id {
        return vec![];
    }
    // collect "  files:" entries of that block
    let mut out = Vec::new();
    let mut in_files = false;
    let mut current: Option<String> = None;
    let mut win_ok = true;
    let flush = |cur: &mut Option<String>, ok: bool, out: &mut Vec<String>| {
        if let Some(p) = cur.take() {
            if ok {
                out.push(p);
            }
        }
    };
    for l in lines.iter().skip(offset + 1) {
        let l = l.trim_end_matches('\r');
        if !l.starts_with(' ') && !l.is_empty() {
            break;
        }
        if l.starts_with("  ") && !l.starts_with("   ") {
            flush(&mut current, win_ok, &mut out);
            in_files = l.trim() == "files:";
            continue;
        }
        if !in_files {
            continue;
        }
        if l.starts_with("    ") && !l.starts_with("     ") && l.trim_end().ends_with(':') {
            flush(&mut current, win_ok, &mut out);
            let t = l.trim();
            current = Some(unquote(&t[..t.len() - 1]));
            win_ok = true;
        } else if l.contains("os: ") {
            let os = l.split("os: ").nth(1).unwrap_or("").trim();
            if os != "windows" {
                // only skip if no windows condition in this entry: approximated by "first os wins"
                win_ok = win_ok && os == "windows";
            }
        }
    }
    flush(&mut current, win_ok, &mut out);
    out
}

/// The user's real Documents folder (follows a OneDrive or other redirection).
pub fn documents() -> Option<PathBuf> {
    known_folder("Personal").map(PathBuf::from)
}

/// Backups kept per game: older dated folders are removed after a new one is made.
const KEEP: usize = 10;

fn prune(game_dir: &Path, keep: usize, spare: Option<u64>) {
    let (whole, part): (Vec<_>, Vec<_>) = dated(game_dir).into_iter().partition(|d| d.1);
    for (l, keep) in [(whole, keep), (part, 2)] {
        for (at, _, p) in l.iter().take(l.len().saturating_sub(keep)) {
            if Some(*at) != spare {
                let _ = fs::remove_dir_all(p);
            }
        }
    }
}

fn known_folder(name: &str) -> Option<String> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders").ok()?;
    k.get_value::<String, _>(name).ok()
}

fn expand(p: &str, base: Option<&str>, appid: Option<u32>) -> Option<String> {
    let env = |k: &str| std::env::var(k).ok();
    // a folder as it is on this PC: its brackets ("Game [GOG]") are not a pattern
    let real = |p: &str| glob::Pattern::escape(p);
    let home = env("USERPROFILE")?;
    let mut m: HashMap<&str, String> = HashMap::new();
    m.insert("<home>", home.clone());
    m.insert("<winAppData>", env("APPDATA").unwrap_or_else(|| format!("{home}\\AppData\\Roaming")));
    m.insert("<winLocalAppData>", env("LOCALAPPDATA").unwrap_or_else(|| format!("{home}\\AppData\\Local")));
    m.insert("<winLocalAppDataLow>", format!("{home}\\AppData\\LocalLow"));
    m.insert("<winDocuments>", known_folder("Personal").unwrap_or_else(|| format!("{home}\\Documents")));
    m.insert("<winPublic>", env("PUBLIC").unwrap_or_else(|| "C:\\Users\\Public".into()));
    m.insert("<winProgramData>", env("PROGRAMDATA").unwrap_or_else(|| "C:\\ProgramData".into()));
    m.insert("<winDir>", env("WINDIR").unwrap_or_else(|| "C:\\Windows".into()));
    m.insert("<osUserName>", env("USERNAME").unwrap_or_default());
    m.insert("<storeUserId>", "*".into());
    m.insert("<storeGameId>", appid.map(|a| a.to_string()).unwrap_or_else(|| "*".into()));
    let mut s = p.to_string();
    if s.contains("<base>") || s.contains("<root>") || s.contains("<game>") {
        let b = base?;
        s = s.replace("<base>", &real(b));
        let gp = Path::new(b);
        s = s.replace("<game>", &real(gp.file_name()?.to_str()?));
        s = s.replace("<root>", &real(gp.parent()?.to_str()?));
    }
    for (k, v) in m {
        s = s.replace(k, &if v == "*" { v } else { real(&v) });
    }
    if s.contains('<') || s.starts_with('~') {
        return None; // unsupported placeholder (Linux / Mac only)
    }
    Some(s.replace('/', "\\"))
}

/// Where a file of this PC goes in a backup: `C:\a\b` -> `<backup>\C\a\b`.
fn inside(src: &Path) -> PathBuf {
    src.components().filter_map(|c| match c {
        std::path::Component::Prefix(p) => Some(PathBuf::from(p.as_os_str().to_string_lossy().replace(':', ""))),
        std::path::Component::Normal(x) => Some(x.into()),
        _ => None,
    }).collect()
}

/// Every file under `p`; `missed` counts the folders that cannot be read.
fn walk(p: &Path, out: &mut BTreeSet<PathBuf>, missed: &mut u64) {
    if !p.is_dir() {
        out.insert(p.into());
        return;
    }
    match fs::read_dir(p) {
        Ok(rd) => rd.flatten().for_each(|e| walk(&e.path(), out, missed)),
        Err(_) => *missed += 1,
    }
}

/// Free bytes on the drive of `p` (its closest folder that exists).
fn free(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let d = p.ancestors().find(|a| a.is_dir())?;
    let w: Vec<u16> = d.as_os_str().encode_wide().chain([0]).collect();
    let mut n = 0u64;
    // SAFETY: a NUL-terminated path, one value written, the others not asked for
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(w.as_ptr(), &mut n, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(n)
}

#[derive(Debug, PartialEq)]
pub struct Saved {
    pub files: u64,
    /// files (or folders) that could not be copied
    pub missed: u64,
    pub dir: PathBuf,
    /// nothing changed since the last complete copy: none was made
    pub same: bool,
}
impl Saved {
    /// One line for the user.
    pub fn short(&self) -> String {
        let (n, m) = (self.files, self.missed);
        if self.same {
            return if crate::accounts::fr() { format!("Sauvegarde déjà à jour : {n} fichier(s)") } else { format!("Backup already up to date: {n} file(s)") };
        }
        match (m, crate::accounts::fr()) {
            (0, true) => format!("Sauvegarde : {n} fichier(s)"),
            (0, false) => format!("Backup: {n} file(s)"),
            (_, true) => format!("Sauvegarde incomplète : {n} fichier(s) sur {}", n + m),
            (_, false) => format!("Incomplete backup: {n} of {} files", n + m),
        }
    }
    pub fn text(&self) -> String {
        format!("{} → {}", self.short(), self.dir.display())
    }
}

/// End of the folder name of a backup with files missing: kept apart, it never pushes out a complete one.
const PART: &str = "-incomplet";
/// Waits before trying again the files another program holds (the game that just closed, the store's cloud).
const AGAIN: [u64; 2] = [500, 1500];

/// Same size and same date (exFAT drives keep them to 2 s).
fn alike(a: &Path, b: &Path) -> bool {
    let m = |p: &Path| fs::metadata(p).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
    let Some(((n, t), (k, u))) = m(a).zip(m(b)) else { return false };
    n == k && t.max(u).duration_since(t.min(u)).unwrap_or_default() <= Duration::from_secs(2)
}

/// Does this copy hold these files as they are now, and no other?
fn up_to_date(copy: &Path, files: &BTreeSet<PathBuf>) -> bool {
    let (mut l, mut missed) = (BTreeSet::new(), 0);
    walk(copy, &mut l, &mut missed);
    missed == 0 && l.len() == files.len() && files.iter().all(|f| alike(f, &copy.join(inside(f))))
}

fn say(a: &str, b: &str) -> String {
    if crate::accounts::fr() { a.into() } else { b.into() }
}

/// Folder of the copies of a game.
fn game_dir(backup_dir: &Path, name: &str) -> PathBuf {
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { '_' }).collect();
    backup_dir.join(safe.trim())
}

/// Dated copies in the folder of a game, the oldest first: (Unix seconds, complete, folder). Only our own
/// folders, never anything else the user put there.
fn dated(game_dir: &Path) -> Vec<(u64, bool, PathBuf)> {
    let mut l: Vec<_> = fs::read_dir(game_dir).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).filter_map(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        let t = n.strip_suffix(PART);
        Some((t.unwrap_or(&n).parse().ok()?, t.is_none(), e.path()))
    }).collect();
    l.sort();
    l
}

/// Where this game keeps its saves on this PC (patterns).
fn places(manifest: &Path, name: &str, appid: Option<u32>, base: Option<&str>) -> Result<Vec<String>, String> {
    let pats = patterns(manifest, name, appid);
    if pats.is_empty() {
        return Err(say(&format!("Emplacement des sauvegardes de {name} inconnu."), &format!("Don't know where {name} keeps its saves.")));
    }
    Ok(pats.iter().filter_map(|p| expand(p, base, appid)).collect())
}

/// Copies every save file of the game into `<backup_dir>/<game>/<date>`. `spare`: a copy never cleaned up now.
pub fn backup(manifest: &Path, backup_dir: &Path, name: &str, appid: Option<u32>, base: Option<&str>, spare: Option<u64>) -> Result<Saved, String> {
    let (mut files, mut missed) = (BTreeSet::new(), 0u64);
    for x in places(manifest, name, appid, base)? {
        for m in glob::glob(&x).into_iter().flatten() {
            match m {
                Ok(p) => walk(&p, &mut files, &mut missed),
                Err(_) => missed += 1,
            }
        }
    }
    if files.is_empty() && missed == 0 {
        return Err(say("Aucun fichier de sauvegarde trouvé sur ce PC.", "No save file found on this PC."));
    }
    let game_dir = game_dir(backup_dir, name);
    if let Some((_, _, dir)) = dated(&game_dir).into_iter().rfind(|d| d.1).filter(|d| missed == 0 && up_to_date(&d.2, &files)) {
        return Ok(Saved { files: files.len() as u64, missed: 0, dir, same: true });
    }
    let size: u64 = files.iter().filter_map(|p| fs::metadata(p).ok()).map(|m| m.len()).sum();
    if free(backup_dir).is_some_and(|f| f < size + (200 << 20)) {
        return Err(say("Pas assez de place pour la sauvegarde.", "Not enough room for the backup."));
    }
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    // under its final name only once complete
    let part = game_dir.join(format!("{stamp}{PART}"));
    let copy = |p: &PathBuf| {
        let to = part.join(inside(p));
        to.parent().is_some_and(|d| fs::create_dir_all(d).is_ok()) && fs::copy(p, &to).is_ok()
    };
    let total = files.len() as u64;
    let mut left: Vec<PathBuf> = files.into_iter().filter(|p| !copy(p)).collect();
    for ms in AGAIN {
        if left.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(ms));
        left.retain(|p| p.exists() && !copy(p)); // gone meanwhile: a temporary file of the game
    }
    missed += left.len() as u64;
    let n = total - left.len() as u64;
    if n == 0 {
        let _ = fs::remove_dir_all(&part);
        return Err(say("Sauvegarde impossible : fichiers utilisés par un autre programme.", "Backup failed: the files are used by another program."));
    }
    let whole = game_dir.join(stamp.to_string());
    let dir = if missed == 0 && fs::rename(&part, &whole).is_ok() { whole } else { part };
    prune(&game_dir, KEEP, spare);
    Ok(Saved { files: n, missed, dir, same: false })
}

/// A copy that can be put back.
#[derive(serde::Serialize, Debug, PartialEq)]
pub struct Copy {
    /// Unix seconds: also its name
    pub at: u64,
    pub files: u64,
    pub size: u64,
    pub whole: bool,
}

/// The copies of a game, the newest first.
pub fn copies(backup_dir: &Path, name: &str) -> Vec<Copy> {
    dated(&game_dir(backup_dir, name)).into_iter().rev().map(|(at, whole, p)| {
        let (mut l, mut missed) = (BTreeSet::new(), 0);
        walk(&p, &mut l, &mut missed);
        Copy { at, whole, files: l.len() as u64, size: l.iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum() }
    }).collect()
}

/// Where a file of a backup came from: `C\\a\\b` -> `C:\\a\\b`.
fn outside(rel: &Path) -> Option<PathBuf> {
    let mut c = rel.components();
    let drive = c.next()?.as_os_str().to_str().filter(|d| d.len() == 1 && d.bytes().all(|b| b.is_ascii_alphabetic()))?;
    Some(Path::new(&format!("{drive}:\\")).join(c.as_path()))
}

/// Puts a copy back where the game reads it, after a copy of the present state. Only over places where this game
/// keeps its saves; files the copy does not hold stay. Returns (put back, all).
pub fn restore(manifest: &Path, backup_dir: &Path, name: &str, appid: Option<u32>, base: Option<&str>, at: u64) -> Result<(u64, u64), String> {
    let (_, _, dir) = dated(&game_dir(backup_dir, name)).into_iter().find(|d| d.0 == at).ok_or_else(|| say("Copie introuvable.", "Copy not found."))?;
    let pats: Vec<glob::Pattern> = places(manifest, name, appid, base)?.iter().filter_map(|x| glob::Pattern::new(&x.replace('/', "\\")).ok()).collect();
    let any_case = glob::MatchOptions { case_sensitive: false, ..Default::default() };
    match backup(manifest, backup_dir, name, appid, base, Some(at)) {
        Ok(s) if s.missed > 0 => return Err(say("Des fichiers sont utilisés par un autre programme : rien n'a été changé.", "Some files are used by another program: nothing was changed.")),
        Err(e) if e != say("Aucun fichier de sauvegarde trouvé sur ce PC.", "No save file found on this PC.") => return Err(e),
        _ => {}
    }
    let (mut l, mut missed) = (BTreeSet::new(), 0);
    walk(&dir, &mut l, &mut missed);
    let all = l.len() as u64 + missed;
    let n = l.iter().filter(|f| {
        let Some(to) = f.strip_prefix(&dir).ok().and_then(outside).filter(|to| to.ancestors().any(|a| pats.iter().any(|p| p.matches_path_with(a, any_case)))) else { return false };
        alike(f, &to) || (to.parent().is_some_and(|d| fs::create_dir_all(d).is_ok()) && fs::copy(f, &to).is_ok())
    }).count() as u64;
    if n == 0 {
        return Err(say("Rien n'a pu être remis en place.", "Nothing could be put back."));
    }
    Ok((n, all))
}

#[cfg(test)]
mod tests {
    use super::*;
    const MANIFEST: &str = "Valheim:\n  files:\n    <home>/AppData/LocalLow/IronGate/Valheim/worlds_local:\n      tags:\n        - save\n      when:\n        - os: windows\n    <home>/.config/unity3d/IronGate/Valheim:\n      when:\n        - os: linux\n  steam:\n    id: 892970\n\"Some: Game\":\n  files:\n    <winDocuments>/My Games/Some:\n      tags:\n        - save\n";
    fn write() -> PathBuf {
        let p = std::env::temp_dir().join(format!("launcher-test-manifest-{}.yaml", std::process::id()));
        fs::write(&p, MANIFEST).unwrap();
        p
    }
    #[test]
    fn finds_windows_paths_by_steam_id_and_name() {
        let m = write();
        let by_id = patterns(&m, "nom différent", Some(892970));
        assert_eq!(by_id, vec!["<home>/AppData/LocalLow/IronGate/Valheim/worlds_local".to_string()]);
        let by_name = patterns(&m, "Some Game", None);
        assert_eq!(by_name, vec!["<winDocuments>/My Games/Some".to_string()]);
        assert!(patterns(&m, "Inconnu", Some(1)).is_empty());
        let _ = fs::remove_file(m);
    }
    #[test]
    fn keeps_the_newest_backups_only() {
        let d = std::env::temp_dir().join(format!("ultimate-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for t in ["100", "300", "200", "400", "500-incomplet", "600-incomplet", "700-incomplet"] {
            fs::create_dir_all(d.join(t)).unwrap();
        }
        fs::create_dir_all(d.join("mes notes")).unwrap();
        prune(&d, 2, None);
        let mut left: Vec<String> = fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, vec!["300", "400", "600-incomplet", "700-incomplet", "mes notes"], "incomplete ones never push out the others");
        let _ = fs::remove_dir_all(&d);
    }

    /// cargo test save_cost -- --ignored --nocapture: a copy, then the same with nothing changed.
    #[test]
    #[ignore]
    fn save_cost() {
        let d = std::env::temp_dir().join(format!("ultimate-cost-{}", std::process::id()));
        let game = d.join("Jeu");
        fs::create_dir_all(game.join("saves")).unwrap();
        for i in 0..200 {
            fs::write(game.join(format!("saves/{i}.sav")), vec![i as u8; 1 << 20]).unwrap();
        }
        let m = d.join("m.yaml");
        let other: String = (0..60_000).map(|i| format!("Autre {i}:\n  files:\n    <base>/s{i}:\n      tags:\n        - save\n  steam:\n    id: {i}\n")).collect();
        fs::write(&m, other + "Jeu:\n  files:\n    <base>/saves:\n      tags:\n        - save\n").unwrap();
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let s = backup(&m, &d.join("out"), "Jeu", None, game.to_str(), None).unwrap();
            println!("200 files, 200 MB: {} ms, copied: {}", t.elapsed().as_millis(), !s.same);
        }
        let t = std::time::Instant::now();
        patterns(&m, "Jeu", None);
        println!("list of places, {} MB: {} ms", fs::metadata(&m).unwrap().len() >> 20, t.elapsed().as_millis());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_backup_says_what_is_missing() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("ultimate-saves-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        // brackets in the folder of the game: they are not a pattern
        let game = d.join("Jeu [GOG]");
        fs::create_dir_all(game.join("saves/sub")).unwrap();
        for f in ["a.sav", "b.sav", "sub/c.sav"] {
            fs::write(game.join("saves").join(f), f).unwrap();
        }
        let m = d.join("m.yaml");
        fs::write(&m, "Jeu:\n  files:\n    <base>/saves:\n      tags:\n        - save\n").unwrap();
        let go = || backup(&m, &d.join("out"), "Jeu", None, game.to_str(), None).unwrap();
        let s = go();
        assert_eq!((s.files, s.missed), (3, 0));
        let copied = s.dir.join(inside(&game)).join("saves/sub/c.sav");
        assert_eq!(fs::read(copied).unwrap(), b"sub/c.sav");
        // nothing changed: no other copy
        let again = go();
        assert!(again.same && again.dir == s.dir && again.files == 3);
        fs::write(game.join("saves/b.sav"), "changed").unwrap();
        let hold = fs::OpenOptions::new().read(true).share_mode(0).open(game.join("saves/b.sav")).unwrap();
        let s = go();
        assert_eq!((s.files, s.missed), (2, 1));
        assert!(s.dir.to_string_lossy().ends_with(PART) && (s.short().contains("incomplète") || s.short().contains("Incomplete")));
        drop(hold);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_copy_goes_back_where_it_came_from() {
        let d = std::env::temp_dir().join(format!("ultimate-restore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let game = d.join("Jeu [GOG]");
        let sav = game.join("saves");
        fs::create_dir_all(&sav).unwrap();
        fs::write(sav.join("a.sav"), "chapter 1").unwrap();
        let m = d.join("m.yaml");
        fs::write(&m, "Jeu:\n  files:\n    <base>/saves:\n      tags:\n        - save\n").unwrap();
        let out = d.join("out");
        let old = backup(&m, &out, "Jeu", None, game.to_str(), None).unwrap().dir;
        // an older date, and a stranger in the copy: never written outside the saves of the game
        let first = old.with_file_name("1000");
        fs::rename(&old, &first).unwrap();
        fs::write(first.join(inside(&game)).join("game.exe"), "evil").unwrap();
        fs::write(sav.join("a.sav"), "chapter 9, lost").unwrap();
        fs::write(sav.join("new.sav"), "later").unwrap();
        assert_eq!(restore(&m, &out, "Jeu", None, game.to_str(), 1000).unwrap(), (1, 2));
        assert_eq!(fs::read_to_string(sav.join("a.sav")).unwrap(), "chapter 1");
        assert!(sav.join("new.sav").exists() && !game.join("game.exe").exists());
        // the state before is a copy like the others, the newest first
        let l = copies(&out, "Jeu");
        assert_eq!((l.len(), l[1].at, l[0].files, l[0].whole), (2, 1000, 2, true));
        assert_eq!(restore(&m, &out, "Jeu", None, game.to_str(), l[0].at).unwrap(), (2, 2));
        assert_eq!(fs::read_to_string(sav.join("a.sav")).unwrap(), "chapter 9, lost");
        assert!(restore(&m, &out, "Jeu", None, game.to_str(), 5).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn expands_placeholders() {
        let p = expand("<home>/AppData/<storeUserId>/x", None, None).unwrap();
        assert!(p.ends_with("\\AppData\\*\\x"), "{p}");
        assert!(expand("<base>/saves", None, None).is_none(), "needs install dir");
        assert_eq!(expand("<base>/saves", Some("D:\\Games\\Foo"), None).as_deref(), Some("D:\\Games\\Foo\\saves"));
        assert!(expand("<xdgConfig>/x", None, None).is_none());
    }
}
