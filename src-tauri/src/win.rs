//! Win32 helpers: elevated launch (UAC) and a process list that also sees elevated processes.

use std::{collections::HashMap, path::Path, sync::Mutex};
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED, FILETIME, HANDLE};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;
use windows_sys::Win32::System::Threading::{GetProcessId, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_BASIC_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Error returned when the user says "No" to the UAC prompt (the front shows a toast).
pub const UAC_REFUSED: &str = "uac-refused";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Starts `target` (.exe, .lnk, .bat…) with the "runas" verb: Windows shows the UAC prompt.
/// Blocks until the prompt is answered, so call it off the UI thread.
pub fn run_as_admin(target: &str, args: Option<&str>, work_dir: Option<&str>) -> Result<Option<u32>, String> {
    let (file, params) = admin_command(target);
    let params = params.or(args.map(String::from));
    let file = wide(&file);
    let params = params.map(|p| wide(&p));
    let verb = wide("runas");
    let dir = work_dir.map(Path::new).filter(|d| d.is_dir()).or(Path::new(target).parent()).map(|d| wide(&d.to_string_lossy()));
    unsafe {
        // ShellExecute wants COM on the calling thread; failure (already initialised) is harmless
        CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ref().map(|p| p.as_ptr()).unwrap_or(std::ptr::null());
        info.lpDirectory = dir.as_ref().map(|d| d.as_ptr()).unwrap_or(std::ptr::null());
        info.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut info) != 0 {
            // no process: an elevated shortcut or a program that was already open
            let pid = if info.hProcess.is_null() { 0 } else { GetProcessId(info.hProcess) };
            if !info.hProcess.is_null() {
                CloseHandle(info.hProcess);
            }
            return Ok(Some(pid).filter(|p| *p > 0));
        }
        let err = GetLastError();
        if err == ERROR_CANCELLED {
            Err(UAC_REFUSED.into())
        } else {
            Err(std::io::Error::from_raw_os_error(err as i32).to_string())
        }
    }
}

/// What to start for `target`. An elevated .bat would run from System32 (Windows ignores the working
/// folder for elevated cmd): go through cmd, which first moves to the file's folder.
fn admin_command(target: &str) -> (String, Option<String>) {
    let low = target.to_lowercase();
    if low.ends_with(".bat") || low.ends_with(".cmd") {
        let dir = Path::new(target).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
        // cmd /c drops the outer quotes, keeping the inner ones
        return ("cmd.exe".into(), Some(format!("/d /c \"cd /d \"{dir}\" && \"{target}\"\"")));
    }
    (target.into(), None)
}

/// A running program. `path` is lower-case.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    pub path: String,
}

/// Every running executable we can name. Unlike sysinfo (which
/// needs PROCESS_VM_READ), PROCESS_QUERY_LIMITED_INFORMATION also works on elevated processes, so a
/// game started as admin is still seen by a non-admin Ultimate.
/// Runs every few seconds: a plain list of ids (a Toolhelp snapshot costs a hundred times more), then the path
/// and the parent are asked once per process, told apart from a later one with the same id by its start time.
pub fn processes() -> Vec<Proc> {
    static KNOWN: Mutex<Option<HashMap<u32, (u64, Proc)>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap();
    let mut old = known.take().unwrap_or_default();
    let mut now = HashMap::with_capacity(old.len() + 16);
    for pid in ids().into_iter().filter(|p| *p > 4) {
        // SAFETY: opened for limited information, closed below
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            continue;
        }
        let born = born(h).map(|f| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64).unwrap_or(0);
        let p = old.remove(&pid).filter(|o| o.0 == born && born > 0).map(|o| o.1).or_else(|| Some(Proc { pid, parent: parent_of(h), path: path_of(h)? }));
        // SAFETY: opened above
        unsafe { CloseHandle(h) };
        if let Some(p) = p {
            now.insert(pid, (born, p));
        }
    }
    let out = now.values().map(|x| x.1.clone()).collect();
    *known = Some(now);
    out
}

fn ids() -> Vec<u32> {
    let mut v = vec![0u32; 2048];
    loop {
        let (room, mut n) = ((v.len() * 4) as u32, 0);
        // SAFETY: the buffer and its length match
        if unsafe { K32EnumProcesses(v.as_mut_ptr(), room, &mut n) } == 0 {
            return vec![];
        }
        if n < room {
            v.truncate(n as usize / 4);
            return v;
        }
        v.resize(v.len() * 2, 0); // full: maybe more
    }
}

fn path_of(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: a valid handle, the buffer and its length match
    let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0 };
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]).to_lowercase())
}

/// 0: unknown.
fn parent_of(h: HANDLE) -> u32 {
    let mut i = PROCESS_BASIC_INFORMATION::default();
    // SAFETY: a valid handle, a structure of the right size
    let r = unsafe { NtQueryInformationProcess(h, ProcessBasicInformation, (&mut i as *mut PROCESS_BASIC_INFORMATION).cast(), std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32, std::ptr::null_mut()) };
    if r == 0 { i.InheritedFromUniqueProcessId as u32 } else { 0 }
}

/// When the process started.
fn born(h: HANDLE) -> Option<FILETIME> {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (z, z, z, z);
    // SAFETY: a valid handle, four values written
    (unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } != 0).then_some(c)
}

/// Does Windows see a game, a film or a presentation in full screen? (what its own notifications wait for)
pub fn full_screen() -> bool {
    use windows_sys::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};
    let mut s = 0;
    // SAFETY: writes one value
    unsafe { SHQueryUserNotificationState(&mut s) == 0 && [QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN].contains(&s) }
}

fn filetime(f: FILETIME) -> std::time::SystemTime {
    // 100 ns ticks since 1601-01-01
    let t = ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    let unix = t.saturating_sub(116_444_736_000_000_000) / 10;
    std::time::UNIX_EPOCH + std::time::Duration::from_micros(unix)
}

/// When a process started.
pub fn started(pid: u32) -> Option<std::time::SystemTime> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let t = born(h).map(filetime);
        CloseHandle(h);
        t
    }
}

/// Ends the other processes running exactly `exe` that started before `before`. Returns how many.
pub fn kill_older(exe: &std::path::Path, before: std::time::SystemTime) -> usize {
    let me = std::process::id();
    let target = exe.to_string_lossy().to_lowercase();
    let mut n = 0;
    for Proc { pid, path, .. } in processes() {
        if pid == me || path != target || started(pid).map(|t| t >= before).unwrap_or(true) {
            continue;
        }
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                if TerminateProcess(h, 0) != 0 {
                    n += 1;
                }
                CloseHandle(h);
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    /// Cost of a look at the processes, first one (every path asked) then the next ones.
    /// `cargo test --release look_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn look_cost() {
        let t = |f: &dyn Fn() -> usize| { let t = std::time::Instant::now(); let n = f(); (n, t.elapsed().as_secs_f64() * 1000.0) };
        let (n, first) = t(&|| super::processes().len());
        let mut l: Vec<f64> = (0..30).map(|_| t(&|| super::processes().len()).1).collect();
        l.sort_by(f64::total_cmp);
        println!("{n} processes: {first:.1} ms, then {:.1} ms (at best {:.1})", l[15], l[0]);
    }

    #[test]
    fn sees_itself() {
        let me = std::env::current_exe().unwrap().to_string_lossy().to_lowercase();
        assert!(super::processes().iter().any(|p| p.pid == std::process::id() && p.parent > 0 && p.path == me));
    }

    #[test]
    fn elevated_bat_runs_from_its_folder() {
        let (f, p) = super::admin_command(r"D:\Jeux\X Y\start.bat");
        assert_eq!(f, "cmd.exe");
        assert_eq!(p.unwrap(), r#"/d /c "cd /d "D:\Jeux\X Y" && "D:\Jeux\X Y\start.bat"""#);
        assert_eq!(super::admin_command(r"D:\Jeux\x.exe"), (r"D:\Jeux\x.exe".to_string(), None));
    }

    #[test]
    fn start_time_is_now_ish() {
        let t = super::started(std::process::id()).unwrap();
        let age = std::time::SystemTime::now().duration_since(t).unwrap();
        assert!(age < std::time::Duration::from_secs(600), "{age:?}");
    }

    #[test]
    fn never_kills_itself_nor_others() {
        // this very exe, started before the epoch: none
        assert_eq!(super::kill_older(&std::env::current_exe().unwrap(), std::time::UNIX_EPOCH), 0);
        // a path nothing runs from
        assert_eq!(super::kill_older(std::path::Path::new(r"C:\nope\ultimate.exe"), std::time::SystemTime::now()), 0);
    }
}
