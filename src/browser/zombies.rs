//! Keeps count of the Obscura processes of this machine and ends the ones x-mcp left behind.
//!
//! Every Obscura started by x-mcp is written down in a small registry file naming the process and
//! the server that owns it, both by pid and start time (a pid alone can be reused). Only a process
//! matching such a record, whose owner is gone, is ever killed. Any other Obscura, be it another
//! program's or a running x-mcp's, is merely counted.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

/// How long a killed process is given to disappear.
const KILL_WAIT: Duration = Duration::from_secs(2);

/// A running Obscura process.
#[derive(Debug, Clone)]
pub(crate) struct Proc {
    pub pid: u32,
    pub parent: u32,
    /// Opaque, OS specific; 0 when it cannot be read.
    pub started: u64,
    /// Empty when it cannot be read.
    pub exe: PathBuf,
    /// Resident memory (working set), in bytes.
    pub memory: u64,
}

/// What is known of an arbitrary process.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum State {
    Gone,
    Alive(u64),
    /// Exists, but may not be inspected: treated as alive.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Started by this server.
    Server,
    /// Started by another x-mcp that is still running.
    OtherServer,
    /// Started by an x-mcp that is gone.
    Orphan,
    /// Not known to x-mcp.
    External,
}

/// One browser process, as reported in the server status.
#[derive(Debug, Serialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    /// Started by another Obscura of the list.
    pub worker: bool,
    pub memory_mb: u64,
    pub origin: Origin,
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    pid: u32,
    started: u64,
    exe: PathBuf,
    owner: u32,
    owner_started: u64,
}

impl Record {
    fn matches(&self, p: &Proc) -> bool {
        self.pid == p.pid && self.started == p.started && self.exe == p.exe
    }
}

/// The registry entry of a browser of this server, removed when dropped. A crash skips the drop,
/// which is what lets a later server recognise the orphan.
pub(crate) struct Claim(PathBuf);

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Shared by all servers of the user, wherever they are installed.
pub(crate) fn registry_dir() -> PathBuf {
    std::env::temp_dir().join("x-mcp-browsers")
}

/// Records that the process `pid` belongs to this server.
pub(crate) fn claim(dir: &Path, pid: u32) -> Option<Claim> {
    claim_for(dir, pid, std::process::id())
}

fn claim_for(dir: &Path, pid: u32, owner: u32) -> Option<Claim> {
    let (State::Alive(started), State::Alive(owner_started), Some(exe)) =
        (os::state(pid), os::state(owner), os::exe(pid))
    else {
        tracing::warn!(
            pid,
            "cannot identify the browser, it would not be cleaned up"
        );
        return None;
    };
    let record = Record {
        pid,
        started,
        exe,
        owner,
        owner_started,
    };
    let file = dir.join(format!("{pid}-{started}.json"));
    // Renamed into place: a sweep of another server never reads half a record.
    let partial = file.with_extension("tmp");
    let written = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&partial, serde_json::to_vec(&record)?))
        .and_then(|()| std::fs::rename(&partial, &file));
    match written {
        Ok(()) => Some(Claim(file)),
        Err(e) => {
            tracing::warn!("cannot record the browser, it would not be cleaned up: {e}");
            None
        }
    }
}

fn records(dir: &Path) -> Vec<(PathBuf, Record)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        // A shared /tmp: never act on what another user wrote.
        .filter(|path| os::written_by_us(path))
        .filter_map(|path| {
            let record = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            Some((path, record))
        })
        .collect()
}

/// The executable names that count as a browser.
fn names(configured: &Path, records: &[(PathBuf, Record)]) -> HashSet<OsString> {
    let suffix = std::env::consts::EXE_SUFFIX;
    ["obscura", "obscura-worker"]
        .map(|name| OsString::from(format!("{name}{suffix}")))
        .into_iter()
        .chain(
            std::iter::once(configured)
                .chain(records.iter().map(|(_, r)| r.exe.as_path()))
                .filter_map(|path| path.file_name().map(OsString::from)),
        )
        .collect()
}

fn owner_is_gone(record: &Record, state: &impl Fn(u32) -> State) -> bool {
    match state(record.owner) {
        State::Gone => true,
        State::Alive(started) => started != record.owner_started,
        State::Unknown => false,
    }
}

/// `process` and the processes of `all` above it. Windows keeps the pid of a dead parent, which may
/// have been reused: a parent younger than its child is not one. Elsewhere orphans are re-parented.
fn lineage<'a>(process: &'a Proc, all: &'a [Proc]) -> impl Iterator<Item = &'a Proc> {
    std::iter::successors(Some(process), |child| {
        all.iter().find(|parent| {
            parent.pid == child.parent
                && parent.pid != child.pid
                && (!cfg!(windows) || parent.started <= child.started)
        })
    })
    // Bounds a cycle of equal start times.
    .take(16)
}

/// Whose `process` is: decided by the nearest recorded process of its lineage.
fn origin(
    process: &Proc,
    all: &[Proc],
    records: &[(PathBuf, Record)],
    server: u32,
    state: &impl Fn(u32) -> State,
) -> Origin {
    let record = lineage(process, all).find_map(|p| records.iter().find(|(_, r)| r.matches(p)));
    match record {
        Some((_, r)) if r.owner == server && !owner_is_gone(r, state) => Origin::Server,
        Some((_, r)) if owner_is_gone(r, state) => Origin::Orphan,
        Some(_) => Origin::OtherServer,
        // Our own child, should its record be missing.
        None if lineage(process, all).any(|p| p.parent == server) => Origin::Server,
        None => Origin::External,
    }
}

/// Every browser process of the machine. Blocking.
pub(crate) fn scan(dir: &Path, configured: &Path) -> Vec<ProcessInfo> {
    let records = records(dir);
    let all = os::list(&names(configured, &records));
    all.iter()
        .map(|p| ProcessInfo {
            pid: p.pid,
            parent_pid: p.parent,
            worker: lineage(p, &all).nth(1).is_some(),
            memory_mb: p.memory >> 20,
            origin: origin(p, &all, &records, std::process::id(), &os::state),
        })
        .collect()
}

/// Kills the proven orphans and forgets the records that no longer describe anything.
/// Returns how many processes were killed. Blocking.
pub(crate) fn sweep(dir: &Path, configured: &Path) -> usize {
    let records = records(dir);
    if records.is_empty() {
        return 0;
    }
    let all = os::list(&names(configured, &records));
    // Decided before the first kill, so that workers are still linked to their parent.
    let orphans: Vec<&Proc> = all
        .iter()
        .filter(|p| origin(p, &all, &records, std::process::id(), &os::state) == Origin::Orphan)
        .collect();
    let mut killed = 0;
    for orphan in orphans {
        if os::kill(orphan) {
            tracing::warn!(pid = orphan.pid, "orphaned Obscura killed");
            killed += 1;
        } else {
            tracing::warn!(pid = orphan.pid, "orphaned Obscura could not be killed");
        }
    }
    for (file, record) in &records {
        let ended = match os::state(record.pid) {
            State::Gone => true,
            State::Alive(started) => started != record.started,
            State::Unknown => false,
        };
        if ended && owner_is_gone(record, &os::state) {
            let _ = std::fs::remove_file(file);
        }
    }
    killed
}

/// Resident memory of the process `root` and of its workers, in bytes. Blocking.
pub(crate) fn tree_memory(root: u32, configured: &Path) -> u64 {
    let all = os::list(&names(configured, &[]));
    all.iter()
        .filter(|p| lineage(p, &all).any(|ancestor| ancestor.pid == root))
        .map(|p| p.memory)
        .sum()
}

#[cfg(windows)]
mod os {
    use super::{KILL_WAIT, Proc, State};
    use std::{
        collections::HashSet,
        ffi::OsString,
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::{Path, PathBuf},
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_INVALID_PARAMETER, FILETIME, GetLastError, INVALID_HANDLE_VALUE, STILL_ACTIVE,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{
                GetExitCodeProcess, GetProcessTimes, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
                QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
            },
        },
    };

    fn open(pid: u32, access: u32) -> Option<OwnedHandle> {
        // SAFETY: the returned handle is checked and owned by nothing else.
        unsafe {
            let handle = OpenProcess(access, 0, pid);
            (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
        }
    }

    /// Creation time, or `None` for a process that has exited.
    fn started(process: &OwnedHandle) -> Option<u64> {
        let handle = process.as_raw_handle();
        let (mut created, mut exited) = (FILETIME::default(), FILETIME::default());
        let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
        let mut code = 0;
        // SAFETY: a live handle and valid out pointers.
        let ok = unsafe {
            GetExitCodeProcess(handle, &mut code) != 0
                && GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0
        };
        (ok && code == STILL_ACTIVE as u32)
            .then(|| u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
    }

    fn image(process: &OwnedHandle) -> Option<PathBuf> {
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        // SAFETY: `length` is the size of `path`.
        let ok = unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
        };
        (ok != 0).then(|| OsString::from_wide(&path[..length as usize]).into())
    }

    fn memory(process: &OwnedHandle) -> u64 {
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of_val(&counters) as u32;
        // SAFETY: `size` is the size of `counters`.
        let ok = unsafe { K32GetProcessMemoryInfo(process.as_raw_handle(), &mut counters, size) };
        if ok == 0 {
            0
        } else {
            counters.WorkingSetSize as u64
        }
    }

    pub fn state(pid: u32) -> State {
        match open(pid, PROCESS_QUERY_LIMITED_INFORMATION) {
            Some(process) => started(&process).map_or(State::Gone, State::Alive),
            // SAFETY: reads the error of the call just made.
            None if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER => State::Gone,
            None => State::Unknown,
        }
    }

    pub fn exe(pid: u32) -> Option<PathBuf> {
        image(&open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?)
    }

    pub fn list(names: &HashSet<OsString>) -> Vec<Proc> {
        let names: Vec<String> = names
            .iter()
            .map(|name| name.to_string_lossy().to_lowercase())
            .collect();
        let mut found = Vec::new();
        // SAFETY: the snapshot handle is checked and owned here; `entry` has its size set.
        unsafe {
            let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if handle == INVALID_HANDLE_VALUE {
                return found;
            }
            let snapshot = OwnedHandle::from_raw_handle(handle);
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry) != 0;
            while more {
                let end = entry.szExeFile.iter().position(|&c| c == 0);
                let name = String::from_utf16_lossy(&entry.szExeFile[..end.unwrap_or(0)]);
                if names.contains(&name.to_lowercase()) {
                    let process = open(entry.th32ProcessID, PROCESS_QUERY_LIMITED_INFORMATION);
                    let started = process.as_ref().map(started);
                    // `Some(None)`: already exited.
                    if started != Some(None) {
                        found.push(Proc {
                            pid: entry.th32ProcessID,
                            parent: entry.th32ParentProcessID,
                            started: started.flatten().unwrap_or(0),
                            exe: process.as_ref().and_then(image).unwrap_or_default(),
                            memory: process.as_ref().map_or(0, memory),
                        });
                    }
                }
                more = Process32NextW(snapshot.as_raw_handle(), &mut entry) != 0;
            }
        }
        found
    }

    /// Kills `target`, unless its pid now names another process, and waits for its end:
    /// `TerminateProcess` returns before it.
    pub fn kill(target: &Proc) -> bool {
        let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        let Some(process) = open(target.pid, access) else {
            return false;
        };
        // SAFETY: a live handle, checked to be the same process.
        let killed = started(&process) == Some(target.started)
            && unsafe { TerminateProcess(process.as_raw_handle(), 1) } != 0;
        if killed {
            // SAFETY: a live handle opened with PROCESS_SYNCHRONIZE.
            unsafe { WaitForSingleObject(process.as_raw_handle(), KILL_WAIT.as_millis() as u32) };
        }
        killed
    }

    /// The temporary directory is private to the user.
    pub fn written_by_us(_: &Path) -> bool {
        true
    }
}

#[cfg(unix)]
mod os {
    use super::{KILL_WAIT, Proc, State};
    use std::{
        os::unix::fs::MetadataExt,
        path::Path,
        time::{Duration, Instant},
    };

    unsafe extern "C" {
        #[link_name = "kill"]
        fn signal(pid: i32, signal: i32) -> i32;
        fn geteuid() -> u32;
    }
    const SIGKILL: i32 = 9;

    #[cfg(target_os = "linux")]
    mod table {
        use super::{Proc, State};
        use std::{
            collections::HashSet,
            ffi::{OsStr, OsString},
            io::ErrorKind,
            path::PathBuf,
        };

        /// Parent and start time from /proc/<pid>/stat; `None` for a defunct process.
        fn stat(text: &str) -> Option<(u32, u64)> {
            // The command name, in parentheses, may itself hold spaces.
            let mut fields = text.rsplit_once(')')?.1.split_whitespace();
            if fields.next()? == "Z" {
                return None;
            }
            let parent = fields.next()?.parse().ok()?;
            Some((parent, fields.nth(17)?.parse().ok()?))
        }

        pub fn state(pid: u32) -> State {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(text) => stat(&text).map_or(State::Gone, |(_, started)| State::Alive(started)),
                Err(e) if e.kind() == ErrorKind::NotFound => State::Gone,
                Err(_) => State::Unknown,
            }
        }

        pub fn exe(pid: u32) -> Option<PathBuf> {
            let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
            // Appended by the kernel once the file was replaced, by an upgrade for instance.
            match path.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
                Some(original) => Some(original.into()),
                None => Some(path),
            }
        }

        fn memory(pid: u32) -> u64 {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status"));
            status
                .unwrap_or_default()
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .and_then(|kb| kb.split_whitespace().next()?.parse::<u64>().ok())
                .map_or(0, |kb| kb * 1024)
        }

        pub fn list(names: &HashSet<OsString>) -> Vec<Proc> {
            let Ok(entries) = std::fs::read_dir("/proc") else {
                return Vec::new();
            };
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
                .filter_map(|pid| {
                    let exe = exe(pid);
                    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
                    let name = exe
                        .as_deref()
                        .and_then(|path| path.file_name())
                        .unwrap_or(OsStr::new(comm.trim()));
                    if !names.contains(name) {
                        return None;
                    }
                    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                    let (parent, started) = stat(&text)?;
                    // Threads are not listed by /proc, only processes.
                    Some(Proc {
                        pid,
                        parent,
                        started,
                        exe: exe.unwrap_or_default(),
                        memory: memory(pid),
                    })
                })
                .collect()
        }
    }

    /// macOS and the BSDs have no /proc: ask `ps`.
    #[cfg(not(target_os = "linux"))]
    mod table {
        use super::{Proc, State};
        use std::{collections::HashSet, ffi::OsString, path::PathBuf, process::Command};

        /// `pid ppid rss stat lstart(5 words) comm`; `comm` is the executable path on macOS.
        fn rows(pid: Option<u32>) -> Option<Vec<Proc>> {
            let mut ps = Command::new("/bin/ps");
            ps.env("LC_ALL", "C").env("TZ", "UTC").args(["-ww", "-o"]);
            ps.arg("pid=,ppid=,rss=,stat=,lstart=,comm=");
            match pid {
                Some(pid) => ps.args(["-p", &pid.to_string()]),
                None => ps.arg("-A"),
            };
            let output = ps.output().ok()?;
            let text = String::from_utf8_lossy(&output.stdout);
            Some(text.lines().filter_map(row).collect())
        }

        fn row(line: &str) -> Option<Proc> {
            let mut rest = line.trim_start();
            let mut words = [""; 9];
            for word in &mut words {
                let (head, tail) = rest.split_once(char::is_whitespace)?;
                (*word, rest) = (head, tail.trim_start());
            }
            if words[3].starts_with('Z') {
                return None;
            }
            // FNV-1a of the start date: an identity, not a time.
            let started = words[4..9]
                .concat()
                .bytes()
                .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                    (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
                });
            Some(Proc {
                pid: words[0].parse().ok()?,
                parent: words[1].parse().ok()?,
                started,
                exe: rest.trim_end().into(),
                memory: words[2].parse::<u64>().ok()? * 1024,
            })
        }

        pub fn state(pid: u32) -> State {
            match rows(Some(pid)) {
                Some(rows) => rows
                    .first()
                    .map_or(State::Gone, |p| State::Alive(p.started)),
                None => State::Unknown,
            }
        }

        pub fn exe(pid: u32) -> Option<PathBuf> {
            rows(Some(pid))?.pop().map(|p| p.exe)
        }

        pub fn list(names: &HashSet<OsString>) -> Vec<Proc> {
            let mut all = rows(None).unwrap_or_default();
            all.retain(|p| p.exe.file_name().is_some_and(|name| names.contains(name)));
            all
        }
    }

    pub use table::{exe, list, state};

    /// Kills `target`, unless its pid now names another process, and waits for its end.
    pub fn kill(target: &Proc) -> bool {
        let Ok(pid) = i32::try_from(target.pid) else {
            return false;
        };
        // SAFETY: plain system call; a positive pid names a single process.
        let killed = pid > 1
            && state(target.pid) == State::Alive(target.started)
            && unsafe { signal(pid, SIGKILL) } == 0;
        let deadline = Instant::now() + KILL_WAIT;
        while killed && state(target.pid) == State::Alive(target.started) {
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        killed
    }

    pub fn written_by_us(path: &Path) -> bool {
        // SAFETY: cannot fail.
        let us = unsafe { geteuid() };
        std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.uid() == us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::process::SERVE_ARGS;
    use std::{
        process::{Child, Command, Stdio},
        time::Instant,
    };

    /// Far above what is needed: a loaded machine must not fail a test.
    const PATIENCE: Duration = Duration::from_secs(30);

    fn wait_until(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while !done() {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    fn obscura() -> Option<PathBuf> {
        let default = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/vendor/obscura-v0.3.0-stealth/obscura.exe"
        );
        let path = std::env::var_os("OBSCURA_PATH").map_or_else(|| default.into(), PathBuf::from);
        path.is_file().then_some(path)
    }

    /// A process started by a test, killed at its end whatever happens.
    struct Started(Child);

    impl Drop for Started {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Started {
        fn spawn(command: &mut Command) -> Self {
            let child = command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            Self(child)
        }

        /// Ready on a port Obscura chose itself: one picked here could be taken before it binds.
        fn serve(exe: &Path) -> Self {
            let ready = scratch().with_extension("json");
            let mut server = Self::spawn(Command::new(exe).args(SERVE_ARGS).arg(&ready));
            let listening = wait_until(|| ready.is_file() || !server.alive());
            let _ = std::fs::remove_file(&ready);
            assert!(listening && server.alive(), "Obscura did not start");
            server
        }

        fn alive(&mut self) -> bool {
            matches!(self.0.try_wait(), Ok(None))
        }
    }

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!("x-mcp-test-{:032x}", rand::random::<u128>()))
    }

    fn proc(pid: u32, parent: u32, started: u64) -> Proc {
        Proc {
            pid,
            parent,
            started,
            exe: "obscura".into(),
            memory: 0,
        }
    }

    #[test]
    fn only_a_recorded_process_of_a_dead_owner_is_an_orphan() {
        let record = |pid, owner| {
            let record = Record {
                pid,
                started: 10,
                exe: "obscura".into(),
                owner,
                owner_started: 1,
            };
            (PathBuf::new(), record)
        };
        // Owners: 1 is this server, 2 another live one, 3 is gone, 4's pid was reused.
        let records = [record(11, 1), record(12, 2), record(13, 3), record(14, 4)];
        let state = |pid| match pid {
            1 | 2 => State::Alive(1),
            3 => State::Gone,
            _ => State::Alive(99),
        };
        let all = [
            proc(11, 1, 10),
            proc(12, 2, 10),
            proc(13, 3, 10),
            proc(14, 4, 10),
            // A worker of the orphan, another program's Obscura, and a reused pid.
            proc(15, 13, 11),
            proc(16, 777, 10),
            proc(13, 778, 50),
        ];
        let origins: Vec<Origin> = all
            .iter()
            .map(|p| origin(p, &all, &records, 1, &state))
            .collect();
        use Origin::*;
        let expected = [
            Server,
            OtherServer,
            Orphan,
            Orphan,
            Orphan,
            External,
            External,
        ];
        assert_eq!(origins, expected);
    }

    #[test]
    fn the_sweep_kills_orphans_and_nothing_else() {
        let Some(exe) = obscura() else { return };
        let dir = scratch();
        let mut orphan = Started::serve(&exe);
        let mut owned = Started::serve(&exe);
        let mut external = Started::serve(&exe);
        // The owner of the orphan: a process of this test, ended once recorded.
        let owner = Started::serve(&exe);
        let orphan_pid = orphan.0.id();
        let owner_pid = owner.0.id();
        let claims = [
            claim_for(&dir, orphan_pid, owner_pid).unwrap(),
            claim_for(&dir, owned.0.id(), std::process::id()).unwrap(),
        ];
        assert_eq!(sweep(&dir, &exe), 0, "killed under a live owner");
        drop(owner);
        assert!(
            wait_until(|| os::state(owner_pid) == State::Gone),
            "the owner did not exit"
        );

        assert_eq!(sweep(&dir, &exe), 1);
        assert!(wait_until(|| !orphan.alive()), "the orphan survived");
        assert!(
            wait_until(|| os::state(orphan_pid) == State::Gone),
            "the orphan is still visible to the OS"
        );
        assert!(owned.alive() && external.alive());
        assert_eq!(sweep(&dir, &exe), 0);
        assert_eq!(records(&dir).len(), 1, "the orphan is still recorded");
        drop(claims);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A port followed by two free ones: the workers listen on those after their parent's.
    #[cfg(windows)]
    fn three_free_ports() -> u16 {
        use std::net::TcpListener;
        loop {
            let bind = |port| TcpListener::bind(("127.0.0.1", port));
            let first = bind(0).unwrap();
            let port = first.local_addr().unwrap().port();
            if port < u16::MAX - 2 && bind(port + 1).is_ok() && bind(port + 2).is_ok() {
                return port;
            }
        }
    }

    /// The workers of `serve --workers` outlive their parent, unless the job object ends them.
    #[cfg(windows)]
    #[test]
    fn the_job_object_ends_the_workers() {
        use std::os::windows::io::AsRawHandle;
        let Some(exe) = obscura() else { return };
        let names = names(&exe, &[]);
        let tree = |root: u32| {
            let all = os::list(&names);
            all.iter()
                .filter(|p| lineage(p, &all).any(|a| a.pid == root))
                .cloned()
                .collect::<Vec<_>>()
        };
        // Another program can still take a port before Obscura binds it: then try others.
        let (mut root, job, processes) = (0..5)
            .find_map(|_| {
                // `--workers` excludes `--ready-file`, hence the ports chosen here.
                let port = three_free_ports().to_string();
                let mut root = Started::spawn(Command::new(&exe).args([
                    "serve",
                    "--stealth",
                    "--workers",
                    "2",
                    "--port",
                    &port,
                ]));
                let job = crate::browser::process::job::Job::kill_on_close(root.0.as_raw_handle())
                    .ok()?;
                let mut processes = Vec::new();
                wait_until(|| {
                    processes = tree(root.0.id());
                    processes.len() == 3 || !root.alive()
                });
                (processes.len() == 3).then_some((root, job, processes))
            })
            .expect("the workers did not start");
        drop(job);
        assert!(wait_until(|| !root.alive()), "the parent survived");
        for p in processes {
            assert!(
                wait_until(|| os::state(p.pid) != State::Alive(p.started)),
                "{} survived",
                p.pid
            );
        }
    }
}
