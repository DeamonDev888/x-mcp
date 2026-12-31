//! Obscura process management and a small CDP client.
//!
//! `Browser` starts `obscura serve` lazily, restarts it if it dies, and caps open pages.
pub(crate) mod cdp;
mod diagnostics;
pub(crate) mod download;
mod page;
pub(crate) mod process;
mod zombies;

pub use diagnostics::{Diagnostics, JsError, Stealth, StealthBuild};
pub use page::{Element, Page, ResponseBody, Sel, WaitUntil};
pub use zombies::{Origin, ProcessInfo};

use crate::{auth::SessionCookies, config::BrowserConfig};
use anyhow::Result;
use cdp::Cdp;
use diagnostics::{Inspector, Journal};
use process::Process;
use std::{
    ffi::OsStr,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::{
    process::Command,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
};

/// How often an unused browser is looked for.
const REAP_EVERY: Duration = Duration::from_secs(15);
/// How often the memory of the browser is measured.
const MEASURE_EVERY: Duration = Duration::from_secs(5);
/// Past this many times the limit, the browser is recycled even under open pages.
const CRITICAL_FACTOR: u64 = 2;

/// A lock that a panic elsewhere does not disable.
fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A helper program: no input, no console window on Windows, killed if no longer awaited.
fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
}

/// Why a browser using `memory` bytes must be recycled now, if it must. Open pages are only cut
/// when the memory is critical. A `limit_mb` of zero means no limit.
fn over_memory(memory: u64, limit_mb: u64, pages_in_use: usize) -> bool {
    let limit = limit_mb.saturating_mul(1 << 20);
    limit != 0
        && (memory >= limit.saturating_mul(CRITICAL_FACTOR)
            || (memory > limit && pages_in_use == 0))
}

async fn tree_memory(pid: u32, exe: &Path) -> u64 {
    let exe = exe.to_owned();
    tokio::task::spawn_blocking(move || zombies::tree_memory(pid, &exe))
        .await
        .unwrap_or(0)
}

/// Kills what a server that is gone left behind. Blocking.
fn sweep_blocking(exe: &Path) {
    zombies::sweep(&zombies::registry_dir(), exe);
}

async fn sweep(exe: &Path) {
    let exe = exe.to_owned();
    if let Err(e) = tokio::task::spawn_blocking(move || sweep_blocking(&exe)).await {
        tracing::warn!("orphaned browsers were not looked for: {e}");
    }
}

/// One of the `max_pages` places. Freeing it restarts the idle countdown.
pub(crate) struct Slot {
    _permit: OwnedSemaphorePermit,
    last_used: Arc<StdMutex<Instant>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        *lock(&self.last_used) = Instant::now();
    }
}

/// What can be said of the browser without starting it.
#[derive(Debug, serde::Serialize)]
pub struct BrowserStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub pages_in_use: usize,
    pub max_pages: usize,
    /// Since the last page was closed; 0 while one is open.
    pub idle_seconds: u64,
    /// 0: never stopped for being idle.
    pub idle_timeout_seconds: u64,
    /// The browser is recycled above this; 0: no limit.
    pub memory_limit_mb: u64,
    /// Every Obscura process of the machine, whoever started it.
    pub process_count: usize,
    pub total_memory_mb: u64,
    /// Left behind by an x-mcp that is gone; killed before the next browser start.
    pub orphan_count: usize,
    pub processes: Vec<ProcessInfo>,
}

pub struct Browser {
    config: BrowserConfig,
    slots: Arc<Semaphore>,
    process: Arc<Mutex<Option<Process>>>,
    last_used: Arc<StdMutex<Instant>>,
    cookie_domain: String,
    journal: Arc<Journal>,
    inspector: Inspector,
}

impl Browser {
    /// Does not start the process; the first `new_page` does. Clears, in the background, what a
    /// crashed server may have left running.
    pub fn new(config: BrowserConfig) -> Self {
        let exe = config.obscura_path.clone();
        std::thread::spawn(move || sweep_blocking(&exe));
        let slots = Arc::new(Semaphore::new(config.max_pages.max(1)));
        Self {
            config,
            slots,
            process: Arc::default(),
            last_used: Arc::new(StdMutex::new(Instant::now())),
            cookie_domain: page::X_DOMAIN.into(),
            journal: Arc::default(),
            inspector: Inspector::default(),
        }
    }

    /// Tests only: installs the session on a local, plain HTTP server instead of X.
    #[doc(hidden)]
    pub fn set_cookie_domain(&mut self, domain: impl Into<String>) {
        self.cookie_domain = domain.into();
    }

    /// Waits for a free slot (`max_pages`). The slot is freed when the `Page` is closed or dropped.
    /// The page is signed in with `session`, or signed out; pages never share cookies.
    pub async fn new_page(&self, session: Option<&SessionCookies>) -> Result<Page> {
        let slot = Slot {
            _permit: self.slots.clone().acquire_owned().await?,
            last_used: self.last_used.clone(),
        };
        // One connection per page: Obscura runs connections in parallel, but
        // serialises the JavaScript of pages that share one.
        let cdp = self.connect(1).await?;
        Page::open(cdp, slot, session, self.cookie_domain.clone()).await
    }

    /// `own_slots`: how many of the slots in use are the caller's.
    async fn connect(&self, own_slots: usize) -> Result<Cdp> {
        // Before the lock: a download takes minutes, during which the status must still answer.
        download::ensure(&self.config.obscura_path).await?;
        let mut guard = self.process.lock().await;
        if let Some(process) = guard.as_mut()
            && !process.is_alive()
        {
            tracing::warn!("Obscura died, restarting it");
            *guard = None;
        }
        // Between two pages is the time to recycle a browser that grew too large: the watcher
        // alone could miss the gap between back to back calls.
        let limit = self.config.max_memory_mb;
        if limit != 0
            && self.pages_in_use() <= own_slots
            && let Some(pid) = guard.as_ref().and_then(Process::pid)
            && over_memory(tree_memory(pid, &self.config.obscura_path).await, limit, 0)
            && let Some(large) = guard.take()
        {
            tracing::info!("Obscura recycled: above {limit} MB");
            large.kill().await;
        }
        if let Some(process) = guard.as_ref() {
            match Cdp::connect(&process.url, Some(&process.token)).await {
                Ok(cdp) => return Ok(cdp),
                Err(error) => {
                    tracing::warn!("Obscura unreachable ({error:#}), restarting it");
                    if let Some(dead) = guard.take() {
                        dead.kill().await;
                    }
                }
            }
        }
        sweep(&self.config.obscura_path).await;
        let process = guard.insert(Process::start(&self.config, &self.journal).await?);
        self.watch(process.pid());
        Cdp::connect(&process.url, Some(&process.token)).await
    }

    /// Starts the browser ahead of the first page.
    pub async fn start(&self) -> Result<()> {
        *lock(&self.last_used) = Instant::now();
        self.connect(0).await.map(drop)
    }

    /// Build of Obscura and JavaScript errors it reported. Does not start the browser.
    pub async fn diagnostics(&self) -> Diagnostics {
        let stealth = process::SERVE_ARGS.contains(&"--stealth");
        self.inspector
            .report(&self.config.obscura_path, stealth, &self.journal)
            .await
    }

    pub async fn status(&self) -> BrowserStatus {
        let pid = self.pid().await;
        let max_pages = self.max_pages();
        let pages_in_use = self.pages_in_use();
        let exe = self.config.obscura_path.clone();
        let processes =
            tokio::task::spawn_blocking(move || zombies::scan(&zombies::registry_dir(), &exe))
                .await
                .unwrap_or_default();
        let idle = lock(&self.last_used).elapsed();
        BrowserStatus {
            running: pid.is_some(),
            pid,
            pages_in_use,
            max_pages,
            idle_seconds: if pid.is_some() && pages_in_use == 0 {
                idle.as_secs()
            } else {
                0
            },
            idle_timeout_seconds: self.config.idle_timeout.as_secs(),
            memory_limit_mb: self.config.max_memory_mb,
            process_count: processes.len(),
            total_memory_mb: processes.iter().map(|p| p.memory_mb).sum(),
            orphan_count: processes
                .iter()
                .filter(|p| p.origin == Origin::Orphan)
                .count(),
            processes,
        }
    }

    fn max_pages(&self) -> usize {
        self.config.max_pages.max(1)
    }

    fn pages_in_use(&self) -> usize {
        self.max_pages() - self.slots.available_permits()
    }

    /// Watches the process `pid`: stops it once no page was open for `idle_timeout` (which also
    /// ends what a frozen page may still be computing), or when it uses too much memory.
    fn watch(&self, pid: Option<u32>) {
        let timeout = self.config.idle_timeout;
        let limit = self.config.max_memory_mb;
        let every = match (timeout.is_zero(), limit) {
            (true, 0) => return,
            (true, _) => MEASURE_EVERY,
            (false, 0) => REAP_EVERY.min(timeout),
            (false, _) => MEASURE_EVERY.min(timeout),
        };
        let process = Arc::downgrade(&self.process);
        let (slots, last_used) = (self.slots.clone(), self.last_used.clone());
        let max_pages = self.max_pages();
        let exe = self.config.obscura_path.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(process) = process.upgrade() else {
                    return;
                };
                let memory = match pid {
                    Some(pid) if limit != 0 => tree_memory(pid, &exe).await,
                    _ => 0,
                };
                let mut guard = process.lock().await;
                if guard.as_ref().and_then(Process::pid) != pid {
                    return;
                }
                // Checked under the lock: a page that just took a slot will start another one.
                let idle = lock(&last_used).elapsed();
                let pages = max_pages - slots.available_permits();
                let unused = !timeout.is_zero() && pages == 0 && idle >= timeout;
                let too_large = over_memory(memory, limit, pages);
                if (unused || too_large)
                    && let Some(ended) = guard.take()
                {
                    if too_large {
                        tracing::warn!(
                            "Obscura recycled: {} MB used, limit {limit} MB, {pages} page(s) open",
                            memory >> 20
                        );
                    } else {
                        tracing::info!("Obscura stopped after {} s without use", idle.as_secs());
                    }
                    ended.kill().await;
                    return;
                }
            }
        });
    }

    /// Process id of the running Obscura, if any.
    pub async fn pid(&self) -> Option<u32> {
        self.process.lock().await.as_ref().and_then(Process::pid)
    }

    /// Stops the Obscura process. Safe to call twice.
    pub async fn close(&self) {
        if let Some(process) = self.process.lock().await.take() {
            process.kill().await;
        }
        sweep(&self.config.obscura_path).await;
    }
}

#[cfg(test)]
mod tests {
    use super::over_memory;

    #[test]
    fn open_pages_are_cut_only_when_memory_is_critical() {
        const MB: u64 = 1 << 20;
        assert!(!over_memory(100 * MB, 100, 0));
        assert!(over_memory(101 * MB, 100, 0));
        assert!(!over_memory(199 * MB, 100, 1), "a page was cut too early");
        assert!(over_memory(200 * MB, 100, 1));
        assert!(!over_memory(u64::MAX, 0, 0), "0 means no limit");
    }
}
