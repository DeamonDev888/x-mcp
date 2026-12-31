//! Lifecycle of the `obscura serve` child process.
use super::{
    diagnostics::{Journal, sanitize},
    lock, zombies,
};
use crate::config::BrowserConfig;
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::Child,
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};

const START_TIMEOUT: Duration = Duration::from_secs(30);
/// Output lines quoted when Obscura fails to start.
const TAIL_LINES: usize = 3;

/// The last lines Obscura printed.
type Tail = Arc<Mutex<VecDeque<String>>>;

/// Removed when dropped, also when the start is abandoned half way.
struct ReadyFile(PathBuf);

impl Drop for ReadyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// How Obscura is always started. `--stealth` is the default and is mandatory: no setting,
/// variable or flag of this server turns it off. Keep it here. What it does depends on how
/// Obscura was built: without its `stealth` feature, only tracker blocking (docs/STEALTH.md).
pub(super) const SERVE_ARGS: [&str; 5] = ["serve", "--stealth", "--port", "0", "--ready-file"];

pub struct Process {
    child: Child,
    pub url: String,
    /// Keeps other local programs out of the signed-in session.
    pub token: String,
    #[cfg(windows)]
    _job: Option<job::Job>,
    /// Dropped last: the process is recorded as ours for as long as it may live.
    _claim: Option<zombies::Claim>,
}

/// Written by Obscura once it accepts connections.
#[derive(Deserialize)]
struct Ready {
    port: u16,
    websocket_path: String,
}

impl Process {
    pub(super) async fn start(config: &BrowserConfig, journal: &Arc<Journal>) -> Result<Self> {
        let exe = &config.obscura_path;
        if !exe.is_file() {
            bail!(
                "Obscura not found at {}: set OBSCURA_PATH to obscura.exe",
                exe.display()
            );
        }
        let token: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let ready_file = ReadyFile(std::env::temp_dir().join(format!(
            "x-mcp-obscura-{:032x}.json",
            rand::random::<u128>()
        )));

        let mut command = super::command(exe);
        command
            // Stealth mode included, see `SERVE_ARGS`.
            .args(SERVE_ARGS)
            .arg(&ready_file.0)
            // Required by DOM.setFileInputFiles. Web pages still cannot reach file:// URLs.
            .arg("--allow-file-access")
            // A profile directory would hold the session cookies in plain text.
            .env_remove("OBSCURA_STORAGE_DIR")
            .env("OBSCURA_CDP_TOKEN", &token)
            .env("OBSCURA_NAV_TIMEOUT_MS", "60000")
            .env("OBSCURA_SCRIPT_DEADLINE_MS", "45000")
            .env("OBSCURA_CDP_COMMAND_TIMEOUT_MS", "90000")
            .env("OBSCURA_NETWORK_BODY_BUFFER_BYTES", "16777216")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(proxy) = &config.proxy {
            // Not `--proxy`: a command line, password included, is visible to other programs.
            command.env("OBSCURA_PROXY", proxy);
        }
        if config.allow_private_network {
            command.arg("--allow-private-network");
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("cannot start {}", exe.display()))?;
        #[cfg(windows)]
        let job = child.raw_handle().and_then(|handle| {
            job::Job::kill_on_close(handle)
                .inspect_err(|e| tracing::warn!("no job object, Obscura may outlive a crash: {e}"))
                .ok()
        });
        let claim = child
            .id()
            .and_then(|pid| zombies::claim(&zombies::registry_dir(), pid));
        let tail = Tail::default();
        let readers = [
            forward_log(child.stdout.take(), journal.clone(), tail.clone()),
            forward_log(child.stderr.take(), journal.clone(), tail.clone()),
        ];

        let ready = match wait_ready(&mut child, &ready_file.0).await {
            Ok(ready) => ready,
            Err(error) => {
                // Ended before its record is removed.
                let _ = child.kill().await;
                return Err(with_output(error, readers, &tail).await);
            }
        };
        tracing::info!(pid = child.id(), port = ready.port, "Obscura started");
        Ok(Self {
            child,
            url: format!("ws://127.0.0.1:{}{}", ready.port, ready.websocket_path),
            token,
            #[cfg(windows)]
            _job: job,
            _claim: claim,
        })
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub async fn kill(mut self) {
        if let Err(e) = self.child.kill().await {
            tracing::warn!("cannot stop Obscura: {e}");
        }
    }
}

async fn wait_ready(child: &mut Child, file: &Path) -> Result<Ready> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        // Published by rename, so the content is complete.
        if let Ok(text) = std::fs::read_to_string(file) {
            return serde_json::from_str(&text).context("unexpected Obscura ready file");
        }
        if let Some(status) = child.try_wait()? {
            bail!("Obscura stopped while starting ({status})");
        }
        if Instant::now() > deadline {
            bail!("Obscura was not ready after {} s", START_TIMEOUT.as_secs());
        }
        sleep(Duration::from_millis(20)).await;
    }
}

/// Adds to a start failure what Obscura last said, without anything secret.
async fn with_output(
    error: anyhow::Error,
    readers: [Option<JoinHandle<()>>; 2],
    tail: &Tail,
) -> anyhow::Error {
    // The pipes end with the process: give the readers the time to empty them.
    for reader in readers.into_iter().flatten() {
        let _ = timeout(Duration::from_secs(1), reader).await;
    }
    let said: Vec<String> = lock(tail)
        .iter()
        .map(|line| sanitize(line))
        .filter(|line| !line.is_empty())
        .collect();
    if said.is_empty() {
        error
    } else {
        anyhow!("{error:#}: {}", said.join(" | "))
    }
}

/// The whole output at debug level; JavaScript errors also go to `journal`, which logs them.
fn forward_log(
    pipe: Option<impl AsyncRead + Unpin + Send + 'static>,
    journal: Arc<Journal>,
    tail: Tail,
) -> Option<JoinHandle<()>> {
    let pipe = pipe?;
    Some(tokio::spawn(async move {
        let mut lines = BufReader::new(pipe).split(b'\n');
        while let Ok(Some(line)) = lines.next_segment().await {
            let line = String::from_utf8_lossy(&line);
            tracing::debug!(target: "obscura", "{}", line.trim_end());
            journal.read(&line);
            if !line.trim().is_empty() {
                let mut tail = lock(&tail);
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line.into_owned());
            }
        }
    }))
}

#[cfg(windows)]
pub(crate) mod job {
    use std::{
        io::{Error, Result},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
        ptr::{from_ref, null},
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    /// Windows kills the processes of the job when its last handle closes, even
    /// if this server crashed.
    pub(crate) struct Job(#[allow(dead_code)] OwnedHandle);

    impl Job {
        /// Creates a job and puts `process` in it.
        pub(crate) fn kill_on_close(process: RawHandle) -> Result<Self> {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: null attributes and name are allowed; the handle is checked
            // and owned by nothing else; `info` outlives the call that reads it.
            unsafe {
                let handle = CreateJobObjectW(null(), null());
                if handle.is_null() {
                    return Err(Error::last_os_error());
                }
                let job = OwnedHandle::from_raw_handle(handle);
                let size = size_of_val(&info) as u32;
                let info = from_ref(&info).cast();
                if SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    info,
                    size,
                ) == 0
                    || AssignProcessToJobObject(job.as_raw_handle(), process) == 0
                {
                    return Err(Error::last_os_error());
                }
                Ok(Self(job))
            }
        }
    }
}
