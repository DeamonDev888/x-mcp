//! Obscura process management and a small CDP client.
//!
//! `Browser` starts `obscura serve` lazily, restarts it if it dies, and caps open pages.
pub(crate) mod cdp;
mod page;
pub(crate) mod process;

pub use page::{Element, Page, ResponseBody, Sel, WaitUntil};

use crate::{auth::SessionCookies, config::BrowserConfig};
use anyhow::Result;
use cdp::Cdp;
use process::Process;
use std::{
    sync::{Arc, Mutex as StdMutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

/// How often an unused browser is looked for.
const REAP_EVERY: Duration = Duration::from_secs(15);

/// One of the `max_pages` places. Freeing it restarts the idle countdown.
pub(crate) struct Slot {
    _permit: OwnedSemaphorePermit,
    last_used: Arc<StdMutex<Instant>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        *self
            .last_used
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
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
}

pub struct Browser {
    config: BrowserConfig,
    slots: Arc<Semaphore>,
    process: Arc<Mutex<Option<Process>>>,
    last_used: Arc<StdMutex<Instant>>,
    cookie_domain: String,
}

impl Browser {
    /// Does not start the process; the first `new_page` does.
    pub fn new(config: BrowserConfig) -> Self {
        let slots = Arc::new(Semaphore::new(config.max_pages.max(1)));
        Self {
            config,
            slots,
            process: Arc::default(),
            last_used: Arc::new(StdMutex::new(Instant::now())),
            cookie_domain: page::X_DOMAIN.into(),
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
        let cdp = self.connect().await?;
        Page::open(cdp, slot, session, self.cookie_domain.clone()).await
    }

    async fn connect(&self) -> Result<Cdp> {
        let mut guard = self.process.lock().await;
        if let Some(process) = guard.as_mut()
            && !process.is_alive()
        {
            tracing::warn!("Obscura died, restarting it");
            *guard = None;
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
        let process = guard.insert(Process::start(&self.config).await?);
        self.stop_when_idle(process.pid());
        Cdp::connect(&process.url, Some(&process.token)).await
    }

    /// Starts the browser ahead of the first page.
    pub async fn start(&self) -> Result<()> {
        *self
            .last_used
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
        self.connect().await.map(drop)
    }

    pub async fn status(&self) -> BrowserStatus {
        let pid = self.pid().await;
        let max_pages = self.config.max_pages.max(1);
        let pages_in_use = max_pages - self.slots.available_permits();
        let idle = self
            .last_used
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed();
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
        }
    }

    /// Watches the process `pid` and stops it once no page was open for `idle_timeout`. This also
    /// ends what a frozen page may still be computing.
    fn stop_when_idle(&self, pid: Option<u32>) {
        let timeout = self.config.idle_timeout;
        if timeout.is_zero() {
            return;
        }
        let process = Arc::downgrade(&self.process);
        let (slots, last_used) = (self.slots.clone(), self.last_used.clone());
        let max_pages = self.config.max_pages.max(1);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(REAP_EVERY.min(timeout)).await;
                let Some(process) = process.upgrade() else {
                    return;
                };
                let mut guard = process.lock().await;
                if guard.as_ref().and_then(Process::pid) != pid {
                    return;
                }
                // Checked under the lock: a page that just took a slot will start another one.
                let idle = last_used
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .elapsed();
                if slots.available_permits() == max_pages && idle >= timeout {
                    if let Some(unused) = guard.take() {
                        tracing::info!("Obscura stopped after {} s without use", idle.as_secs());
                        unused.kill().await;
                    }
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
    }
}
