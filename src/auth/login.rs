//! Visible sign-in window: Chrome or Edge with a throwaway profile, watched over CDP.
//!
//! Nothing is typed, read or injected in the page. Only the cookies of the X site and the
//! addresses of the open tabs are looked at.
use super::SessionCookies;
use crate::browser::cdp::{Cdp, CdpError};
#[cfg(windows)]
use crate::browser::process::job::Job;
use anyhow::{Context, Result, bail};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const START_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Our temporary profiles, and nothing else, have this prefix.
const PROFILE_PREFIX: &str = "x-mcp-login-";

pub struct Request {
    pub browser: PathBuf,
    /// Cookies are read for the site of this address only.
    pub url: String,
    pub timeout: Duration,
    pub headless: bool,
    pub cancel: CancellationToken,
    /// Where the throwaway profile is created: the temporary directory, except in tests.
    pub profile_root: PathBuf,
}

/// Blocks until the window is closed and its profile deleted. `save` is called at most once.
pub fn run(request: &Request, save: impl FnOnce(SessionCookies) -> Result<()>) -> Result<()> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        clean_leftovers(&request.profile_root);
        let site = Url::parse(&request.url).context("adresse de connexion invalide")?;
        let profile = Profile::create(&request.profile_root).context("impossible de créer le profil temporaire du navigateur")?;
        let mut window = Window::open(request, &profile.dir)?;
        let outcome = tokio::select! {
            _ = request.cancel.cancelled() => {
                Err(anyhow::anyhow!("Connexion interrompue : arrêt du serveur ou déconnexion demandée."))
            }
            found = window.wait_for_session(&site, request.timeout) => found.and_then(save),
        };
        window.close().await;
        profile.delete().await;
        outcome
    })
}

pub fn find_browser(configured: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = configured {
        if path.is_file() {
            return Ok(path.to_owned());
        }
        bail!(
            "Navigateur introuvable : {}. Corrigez X_LOGIN_BROWSER.",
            path.display()
        );
    }
    candidates().into_iter().find(|path| path.is_file()).context(
        "Ni Chrome ni Edge n'a été trouvé. Indiquez le chemin du navigateur dans X_LOGIN_BROWSER, \
         ou importez vos cookies avec `x-mcp import-cookies`.",
    )
}

#[cfg(windows)]
fn candidates() -> Vec<PathBuf> {
    let roots = [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "LOCALAPPDATA",
    ];
    [
        r"Google\Chrome\Application\chrome.exe",
        r"Microsoft\Edge\Application\msedge.exe",
    ]
    .iter()
    .flat_map(|exe| {
        roots
            .iter()
            .filter_map(move |root| Some(Path::new(&std::env::var_os(root)?).join(exe)))
    })
    .collect()
}

#[cfg(target_os = "macos")]
fn candidates() -> Vec<PathBuf> {
    ["Google Chrome", "Microsoft Edge", "Chromium"]
        .iter()
        .map(|app| format!("/Applications/{app}.app/Contents/MacOS/{app}").into())
        .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn candidates() -> Vec<PathBuf> {
    [
        "google-chrome",
        "google-chrome-stable",
        "microsoft-edge",
        "microsoft-edge-stable",
        "chromium",
        "chromium-browser",
    ]
    .iter()
    .map(|exe| Path::new("/usr/bin").join(exe))
    .collect()
}

struct Window {
    child: Child,
    port_file: PathBuf,
    cdp: Option<Cdp>,
    /// Kills what is left of the browser, even if this program crashes.
    #[cfg(windows)]
    job: Option<Job>,
}

/// What one look at the browser showed.
struct Glance {
    pages: usize,
    /// X shows its "unlock your account" page.
    challenged: bool,
    cookies: Option<SessionCookies>,
}

impl Window {
    fn open(request: &Request, profile: &Path) -> Result<Self> {
        let mut user_data = std::ffi::OsString::from("--user-data-dir=");
        user_data.push(profile);
        let mut command = Command::new(&request.browser);
        command
            .arg(user_data)
            .args([
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if request.headless {
            command.arg("--headless=new");
        }
        let child = command
            .arg(&request.url)
            .spawn()
            .with_context(|| format!("impossible de lancer {}", request.browser.display()))?;
        #[cfg(windows)]
        let job = child.raw_handle().and_then(|handle| {
            Job::kill_on_close(handle)
                .inspect_err(|e| {
                    tracing::warn!("no job object, the sign-in window may outlive a crash: {e}")
                })
                .ok()
        });
        Ok(Self {
            child,
            port_file: profile.join("DevToolsActivePort"),
            cdp: None,
            #[cfg(windows)]
            job,
        })
    }

    async fn connect(&mut self) -> Result<Cdp> {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Ok(text) = fs::read_to_string(&self.port_file)
                && let Some((port, path)) = text.split_once('\n')
                && path.starts_with("/devtools/browser/")
            {
                let url = format!("ws://127.0.0.1:{}{}", port.trim(), path.trim());
                return Cdp::connect(&url, None)
                    .await
                    .context("connexion au navigateur impossible");
            }
            if let Some(status) = self.child.try_wait()? {
                bail!(
                    "Le navigateur s'est arrêté au démarrage ({status}). Essayez-en un autre avec X_LOGIN_BROWSER."
                );
            }
            if Instant::now() > deadline {
                bail!("Le navigateur ne répond pas. Essayez-en un autre avec X_LOGIN_BROWSER.");
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_for_session(&mut self, site: &Url, limit: Duration) -> Result<SessionCookies> {
        let cdp = self.connect().await?;
        self.cdp = Some(cdp.clone());
        let deadline = Instant::now() + limit;
        let mut session = None;
        let mut seen = None;
        let mut had_page = false;
        let end = loop {
            match glance(&cdp, site, &mut session).await {
                Ok(glance) => {
                    had_page |= glance.pages > 0;
                    if had_page && glance.pages == 0 {
                        break "Fenêtre fermée avant la fin de la connexion. Relancez x_auth_login pour réessayer.";
                    }
                    // Taken on the second look: X renews ct0 right after setting auth_token.
                    if let Some(cookies) = glance.cookies {
                        let again = seen.replace(cookies).is_some();
                        if again && !glance.challenged {
                            break "";
                        }
                    }
                }
                Err(CdpError::Closed) => {
                    break "Fenêtre fermée avant la fin de la connexion. Relancez x_auth_login pour réessayer.";
                }
                Err(e) => {
                    tracing::debug!("sign-in window: {e}");
                    session = None;
                }
            }
            if Instant::now() >= deadline {
                break "Délai de connexion dépassé. Relancez x_auth_login pour réessayer.";
            }
            sleep(POLL_INTERVAL.min(deadline - Instant::now())).await;
        };
        // Cookies seen before the window closed or timed out are still a session.
        seen.context(end)
    }

    async fn close(mut self) {
        if let Some(cdp) = &self.cdp {
            let _ = cdp
                .call_within(CALL_TIMEOUT, "Browser.close", json!({}), None)
                .await;
            let _ = timeout(CALL_TIMEOUT, self.child.wait()).await;
        }
        // Does nothing if it has already exited.
        if let Err(e) = self.child.kill().await {
            tracing::warn!("cannot stop the sign-in browser: {e}");
        }
        // Ends helper processes that still hold files of the profile.
        #[cfg(windows)]
        drop(self.job.take());
    }
}

/// `session` is the CDP session of the tab used to ask for cookies.
async fn glance(cdp: &Cdp, site: &Url, session: &mut Option<String>) -> Result<Glance, CdpError> {
    let targets = cdp
        .call_within(CALL_TIMEOUT, "Target.getTargets", json!({}), None)
        .await?;
    let pages: Vec<&Value> = targets["targetInfos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["type"] == "page")
        .collect();
    let challenged = pages.iter().any(|page| {
        page["url"]
            .as_str()
            .and_then(|url| Url::parse(url).ok())
            .is_some_and(|url| {
                url.host_str() == site.host_str() && url.path().starts_with("/account/access")
            })
    });
    let mut glance = Glance {
        pages: pages.len(),
        challenged,
        cookies: None,
    };
    let Some(page) = pages.first() else {
        return Ok(glance);
    };
    if session.is_none() {
        let params = json!({ "targetId": page["targetId"], "flatten": true });
        let attached = cdp
            .call_within(CALL_TIMEOUT, "Target.attachToTarget", params, None)
            .await?;
        *session = attached["sessionId"].as_str().map(str::to_owned);
    }
    // Restricted to one site: the user may also sign in to Google or Apple in this window.
    let params = json!({ "urls": [site.as_str()] });
    let mut reply = cdp
        .call_within(
            CALL_TIMEOUT,
            "Network.getCookies",
            params,
            session.as_deref(),
        )
        .await?;
    let mut take = |name: &str| {
        let cookie = reply["cookies"].as_array_mut()?.iter_mut().find(|c| {
            c["name"] == name
                && c["domain"].as_str().map(|d| d.trim_start_matches('.')) == site.host_str()
        })?;
        match cookie["value"].take() {
            Value::String(value) if !value.is_empty() => Some(Zeroizing::new(value)),
            _ => None,
        }
    };
    glance.cookies = take("auth_token")
        .zip(take("ct0"))
        .map(|(auth_token, ct0)| SessionCookies { auth_token, ct0 });
    Ok(glance)
}

/// Temporary browser profile. It holds a live session, so it must not stay on disk.
/// The lock file next to it tells other processes that it is in use.
struct Profile {
    dir: PathBuf,
    lock_path: PathBuf,
    _lock: File,
}

impl Profile {
    fn create(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let dir = root.join(format!("{PROFILE_PREFIX}{:032x}", rand::random::<u128>()));
        let lock_path = dir.with_extension("lock");
        let lock = File::create_new(&lock_path)?;
        lock.lock()?;
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700).create(&dir)?;
        #[cfg(not(unix))]
        fs::create_dir(&dir)?;
        Ok(Self {
            dir,
            lock_path,
            _lock: lock,
        })
    }

    async fn delete(self) {
        // Windows keeps files locked for a moment after the browser exits.
        for _ in 0..50 {
            if remove_profile(&self.dir, &self.lock_path).is_ok() {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
        tracing::warn!(
            "cannot delete {} yet; the next start will",
            self.dir.display()
        );
    }
}

/// The lock file goes last: it is what marks a leftover.
fn remove_profile(dir: &Path, lock: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => fs::remove_file(lock),
    }
}

/// Deletes profiles that a crash left behind, except those another process is using.
pub fn clean_leftovers(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let lock_path = entry.path();
        let ours = entry.file_name().to_str().is_some_and(|name| {
            name.strip_prefix(PROFILE_PREFIX)
                .and_then(|name| name.strip_suffix(".lock"))
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        });
        if ours
            && let Ok(lock) = File::options().write(true).open(&lock_path)
            && lock.try_lock().is_ok()
            && let Err(e) = remove_profile(&lock_path.with_extension(""), &lock_path)
        {
            tracing::warn!("cannot delete an old sign-in profile: {e}");
        }
    }
}
