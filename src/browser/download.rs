//! Obscura is a dependency: when it is missing, the official release is downloaded, checked against
//! the pinned checksum and unpacked. The archive is the one built with the `stealth` feature and
//! without a rendering engine.
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, sync::Mutex};

/// Changing it means changing `ASSET` checksums too, from the release's `SHA256SUMS`.
const VERSION: &str = "v0.3.0";
/// Folder of the downloaded release; a path inside it is ours to fill.
const DIR: &str = "obscura-v0.3.0-stealth";
const RELEASES: &str = "https://github.com/h4ckf0r0day/obscura/releases/download";
const UNPACK_TIMEOUT: Duration = Duration::from_secs(120);

/// Removed when dropped, also when the download is abandoned half way.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Archive of this platform and its SHA-256.
const ASSET: Option<(&str, &str)> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some((
        "obscura-x86_64-windows-no-render-stealth.zip",
        "f79de02cd7e433e804e07e42bd1f070e5127cdf6f3a72fa0aa0008f0957ae365",
    ))
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some((
        "obscura-x86_64-linux-no-render-stealth.tar.gz",
        "04cadfb85d1db73056c41780455337255d49b4772677ff32a2bba598fb0f0141",
    ))
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    Some((
        "obscura-aarch64-linux-no-render-stealth.tar.gz",
        "e3940496b77508da8ed902e318c75b942e72b726db6ed2542f676a7e053c3bf9",
    ))
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    Some((
        "obscura-x86_64-macos-no-render-stealth.tar.gz",
        "78445fbf60080a61f1796feef2fe436b64597ddc7ffc82e461a4dd608791a4c2",
    ))
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some((
        "obscura-aarch64-macos-no-render-stealth.tar.gz",
        "d0fae1b3575c7a799d0d60aeb9fa02c242c756c162fbecc7b8cd8430f3aefbfb",
    ))
} else {
    None
};

/// Where the official executable lives under `root`.
pub fn managed_path(root: &Path) -> PathBuf {
    let exe = format!("obscura{}", std::env::consts::EXE_SUFFIX);
    root.join("vendor").join(DIR).join(exe)
}

/// Downloads Obscura if `exe` is missing and is the managed path. A path chosen with
/// `OBSCURA_PATH` is left alone.
pub(crate) async fn ensure(exe: &Path) -> Result<()> {
    // One download at a time in this process.
    static LOCK: Mutex<()> = Mutex::const_new(());
    let Some(dir) = exe.parent().filter(|d| d.ends_with(DIR)) else {
        return Ok(());
    };
    let _guard = LOCK.lock().await;
    if exe.is_file() {
        return Ok(());
    }
    let (asset, checksum) =
        ASSET.context("pas de version officielle d'Obscura pour ce système : OBSCURA_PATH")?;
    let parent = dir.parent().context("dossier d'Obscura sans parent")?;
    // Unpacked aside, then renamed: an interrupted download leaves nothing that looks installed.
    let staging = Staging(parent.join(format!(".{DIR}-{:032x}", rand::random::<u128>())));
    tokio::fs::create_dir_all(&staging.0).await?;
    install(&staging.0, exe, asset, checksum)
        .await
        .context("téléchargement d'Obscura")?;
    if !exe.is_file() {
        bail!("l'archive d'Obscura ne contient pas {}", exe.display());
    }
    Ok(())
}

async fn install(staging: &Path, exe: &Path, asset: &str, checksum: &str) -> Result<()> {
    let url = format!("{RELEASES}/{VERSION}/{asset}");
    tracing::info!(%url, "Obscura absent, téléchargement");
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()?;
    let mut response = client.get(&url).send().await?.error_for_status()?;
    let archive = staging.join(asset);
    let mut file = tokio::fs::File::create(&archive).await?;
    let mut hash = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        hash.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    let found: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if found != checksum {
        bail!("somme de contrôle inattendue pour {asset}, archive rejetée");
    }
    let unpacked = staging.join("unpacked");
    tokio::fs::create_dir(&unpacked).await?;
    // The system's tar reads both formats; on Windows, another `tar` in the PATH may not.
    let tar = match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => Path::new(&root).join("System32").join("tar.exe"),
        _ => "tar".into(),
    };
    let mut tar = super::command(tar);
    tar.arg("-xf").arg(&archive).arg("-C").arg(&unpacked);
    let status = tokio::time::timeout(UNPACK_TIMEOUT, tar.status())
        .await
        .context("décompression trop longue")?
        .context("tar")?;
    if !status.success() {
        bail!("décompression impossible ({status})");
    }
    publish(&unpacked, exe).await
}

/// Renames the unpacked release into place. Another x-mcp may have done it meanwhile: its copy,
/// possibly running already, is left alone.
async fn publish(unpacked: &Path, exe: &Path) -> Result<()> {
    if exe.is_file() {
        return Ok(());
    }
    let dir = exe.parent().context("dossier d'Obscura sans parent")?;
    // Left over from a partial copy by hand: replaced.
    let _ = tokio::fs::remove_dir_all(dir).await;
    match tokio::fs::rename(unpacked, dir).await {
        Err(e) if !exe.is_file() => {
            Err(e).with_context(|| format!("installation impossible dans {}", dir.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_is_a_sha256() {
        if let Some((asset, checksum)) = ASSET {
            assert!(asset.contains("stealth"));
            assert_eq!(checksum.len(), 64);
        }
        assert!(
            managed_path(Path::new("root"))
                .parent()
                .unwrap()
                .ends_with(DIR)
        );
    }

    #[tokio::test]
    async fn an_installed_release_is_not_replaced() {
        let root = std::env::temp_dir().join(format!("x-mcp-test-{:032x}", rand::random::<u128>()));
        let (unpacked, exe) = (root.join("unpacked"), managed_path(&root));
        for (file, content) in [
            (unpacked.join(exe.file_name().unwrap()), "new"),
            (exe.clone(), "old"),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        }
        publish(&unpacked, &exe).await.unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_chosen_path_is_never_downloaded() {
        let exe = std::env::temp_dir()
            .join("x-mcp-no-such-dir")
            .join("obscura");
        ensure(&exe).await.unwrap();
        assert!(!exe.exists());
    }
}
