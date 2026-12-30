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
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};

pub struct Browser {
    config: BrowserConfig,
    slots: Arc<Semaphore>,
    process: Mutex<Option<Process>>,
    cookie_domain: String,
}

impl Browser {
    /// Does not start the process; the first `new_page` does.
    pub fn new(config: BrowserConfig) -> Self {
        let slots = Arc::new(Semaphore::new(config.max_pages.max(1)));
        Self {
            config,
            slots,
            process: Mutex::new(None),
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
        let slot = self.slots.clone().acquire_owned().await?;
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
        Cdp::connect(&process.url, Some(&process.token)).await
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
