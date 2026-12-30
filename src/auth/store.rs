//! Session file, encrypted for the current Windows user (DPAPI) or mode 0600 elsewhere.
use super::SessionCookies;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use zeroize::{Zeroize, Zeroizing};

const VERSION: u32 = 1;

#[derive(Clone)]
pub struct Session {
    pub cookies: SessionCookies,
    pub handle: Option<String>,
}

/// Changes whenever another process replaces the file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    modified: SystemTime,
    len: u64,
}

impl Stamp {
    fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            modified: metadata.modified()?,
            len: metadata.len(),
        })
    }
}

pub enum LoadError {
    /// Possibly transient.
    Io(io::Error),
    /// The content cannot be used; the reason is in French.
    Unreadable(&'static str),
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    auth_token: String,
    ct0: String,
    handle: Option<String>,
    saved_at: String,
}

impl Drop for Stored {
    fn drop(&mut self) {
        self.auth_token.zeroize();
        self.ct0.zeroize();
    }
}

pub struct Store {
    pub path: PathBuf,
}

impl Store {
    /// `None` when there is no file.
    pub fn stamp(&self) -> io::Result<Option<Stamp>> {
        absent_as_none(Stamp::of(&self.path))
    }

    pub fn load(&self) -> Result<Option<Session>, LoadError> {
        let Some(sealed) = absent_as_none(fs::read(&self.path)).map_err(LoadError::Io)? else {
            return Ok(None);
        };
        let plain = unseal(&sealed).map_err(|_| {
            LoadError::Unreadable("fichier abîmé ou créé par un autre utilisateur Windows")
        })?;
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        let damaged = |_| LoadError::Unreadable("contenu abîmé");
        if serde_json::from_slice::<Header>(&plain)
            .map_err(damaged)?
            .version
            != VERSION
        {
            return Err(LoadError::Unreadable("format d'une autre version de x-mcp"));
        }
        let mut stored: Stored = serde_json::from_slice(&plain).map_err(damaged)?;
        Ok(Some(Session {
            cookies: SessionCookies {
                auth_token: Zeroizing::new(std::mem::take(&mut stored.auth_token)),
                ct0: Zeroizing::new(std::mem::take(&mut stored.ct0)),
            },
            handle: stored.handle.take(),
        }))
    }

    /// Replaces the file atomically and returns its stamp.
    pub fn save(&self, session: &Session) -> Result<Stamp> {
        let stored = Stored {
            version: VERSION,
            auth_token: session.cookies.auth_token.to_string(),
            ct0: session.cookies.ct0.to_string(),
            handle: session.handle.clone(),
            saved_at: chrono::Utc::now().to_rfc3339(),
        };
        let plain = Zeroizing::new(serde_json::to_vec(&stored)?);
        let sealed = seal(&plain).context("impossible de chiffrer la session")?;

        let mut temp = self.path.clone().into_os_string();
        temp.push(format!(".{:016x}.tmp", rand::random::<u64>()));
        let temp = PathBuf::from(temp);
        write_and_rename(&sealed, &temp, &self.path)
            .inspect_err(|_| drop(fs::remove_file(&temp)))
            .with_context(|| {
                format!(
                    "impossible d'enregistrer la session dans {}",
                    self.path.display()
                )
            })
    }

    pub fn delete(&self) -> Result<()> {
        absent_as_none(fs::remove_file(&self.path))
            .with_context(|| format!("impossible de supprimer {}", self.path.display()))?;
        Ok(())
    }
}

fn absent_as_none<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn write_and_rename(content: &[u8], temp: &Path, target: &Path) -> io::Result<Stamp> {
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(temp)?;
    file.write_all(content)?;
    file.sync_all()?;
    drop(file);
    // Taken before the rename, which keeps it: a later writer cannot be mistaken for us.
    let stamp = Stamp::of(temp)?;
    let mut attempts = 0;
    while let Err(e) = fs::rename(temp, target) {
        // On Windows an antivirus or indexer may hold the target for a moment.
        attempts += 1;
        if e.kind() != ErrorKind::PermissionDenied || attempts == 10 {
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(stamp)
}

#[cfg(windows)]
use dpapi::{seal, unseal};

#[cfg(windows)]
mod dpapi {
    use std::{
        io::{Error, Result},
        ptr::{null, null_mut},
        slice,
    };
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    use zeroize::{Zeroize, Zeroizing};

    pub fn seal(plain: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        transform(plain, |input, output| {
            // SAFETY: both blobs are valid for the call; every other pointer may be null.
            unsafe {
                CryptProtectData(
                    input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    output,
                )
            }
        })
    }

    pub fn unseal(sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        transform(sealed, |input, output| {
            // SAFETY: as above.
            unsafe {
                CryptUnprotectData(
                    input,
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    output,
                )
            }
        })
    }

    fn transform(
        data: &[u8],
        call: impl FnOnce(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> i32,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let size = u32::try_from(data.len()).map_err(Error::other)?;
        // The input is only read, despite the mutable pointer in the type.
        let input = CRYPT_INTEGER_BLOB {
            cbData: size,
            pbData: data.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        if call(&input, &mut output) == 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: on success `pbData` points to `cbData` initialised bytes allocated with LocalAlloc
        // and owned by us; they are copied, wiped, then freed once.
        unsafe {
            let bytes = slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let copy = Zeroizing::new(bytes.to_vec());
            bytes.zeroize();
            LocalFree(output.pbData.cast());
            Ok(copy)
        }
    }
}

/// No per-user encryption service to rely on: the file mode protects the content.
#[cfg(not(windows))]
fn seal(plain: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(plain.to_vec()))
}
#[cfg(not(windows))]
use seal as unseal;
