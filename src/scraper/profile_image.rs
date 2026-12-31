//! Avatar and banner. Obscura decodes no image: X's crop editor cannot size or draw one. The file
//! is therefore cropped here, and the editor is handed that file back as its own result.
use super::*;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, imageops::FilterType};
use std::sync::atomic::AtomicU64;

#[derive(Debug, Clone, Copy)]
pub(super) enum Slot {
    Banner,
    Avatar,
}

impl Slot {
    /// The size X shows it at.
    fn size(self) -> (u32, u32) {
        match self {
            Self::Banner => (1500, 500),
            Self::Avatar => (400, 400),
        }
    }

    /// Its place among the two file inputs of the profile form.
    fn input(self) -> usize {
        match self {
            Self::Banner => 0,
            Self::Avatar => 1,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Banner => "bannière",
            Self::Avatar => "photo de profil",
        }
    }
}

/// The cropped copy that is sent to X, deleted on drop.
pub(super) struct Prepared {
    slot: Slot,
    path: PathBuf,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Crops the centre of the image to the shape of `slot`, at its size.
pub(super) async fn prepare(source: &Path, slot: Slot) -> Result<Prepared> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("x-mcp-{}-{number}.png", std::process::id());
    let prepared = Prepared {
        slot,
        path: std::env::temp_dir().join(name),
    };
    let (source, target) = (source.to_owned(), prepared.path.clone());
    tokio::task::spawn_blocking(move || -> Result<()> {
        let unreadable = || {
            format!(
                "{} : image illisible (PNG, JPEG ou WebP) : {}",
                slot.label(),
                source.display()
            )
        };
        let mut decoder = ImageReader::open(&source)
            .and_then(ImageReader::with_guessed_format)
            .with_context(unreadable)?
            .into_decoder()
            .with_context(unreadable)?;
        // Phones store photos sideways and say so in EXIF.
        let orientation = decoder.orientation().with_context(unreadable)?;
        let mut image = DynamicImage::from_decoder(decoder).with_context(unreadable)?;
        image.apply_orientation(orientation);
        let (width, height) = slot.size();
        image
            .resize_to_fill(width, height, FilterType::Lanczos3)
            .save_with_format(&target, ImageFormat::Png)
            .context("écriture de l'image recadrée")
    })
    .await??;
    Ok(prepared)
}

/// Gives the crop editor the dimensions of the chosen file, then that file as its result.
const SHIM: &str = r#"([width, height]) => {
    const state = window.__xmcpImage ??= {};
    Object.assign(state, { width, height, file: null, served: false });
    if (state.installed) return;
    state.installed = true;
    const bitmap = window.createImageBitmap;
    window.createImageBitmap = async function (source, ...rest) {
        if (!(source instanceof Blob)) return bitmap.call(this, source, ...rest);
        state.file = source;
        const canvas = document.createElement('canvas');
        canvas.width = state.width;
        canvas.height = state.height;
        canvas.close = () => {};
        return canvas;
    };
    const toBlob = HTMLCanvasElement.prototype.toBlob;
    HTMLCanvasElement.prototype.toBlob = function (done, ...rest) {
        const file = state.file;
        if (!file) return toBlob.call(this, done, ...rest);
        state.file = null;
        state.served = true;
        setTimeout(() => done(file));
    };
}"#;

impl XScraper {
    /// Chooses the image in the profile form and applies X's crop. Nothing is saved yet.
    pub(super) async fn choose_image(&self, image: &Prepared) -> Result<()> {
        let what = image.slot.label();
        let inputs = r#"input[type="file"][accept*="image"]"#;
        let input = self
            .expect(
                &format!("champ d'envoi ({what})"),
                secs(10),
                || async move {
                    let mut found = self.page.find_all(inputs).await?;
                    Ok((found.len() == 2).then(|| found.swap_remove(image.slot.input())))
                },
            )
            .await?;
        let (width, height) = image.slot.size();
        self.page.call::<()>(SHIM, json!([width, height])).await?;
        input
            .set_files(&[&image.path])
            .await
            .with_context(|| format!("envoi de la {what}"))?;
        let labels = ["Apply".to_owned(), "Appliquer".to_owned()];
        let apply = || self.exact(r#"[data-testid="applyButton"], button"#, &labels);
        let button = self
            .expect(&format!("recadrage de la {what}"), secs(20), apply)
            .await?;
        // The editor is ready once it has asked for the dimensions.
        let loaded = || async {
            let asked: bool = self
                .page
                .call("() => !!window.__xmcpImage.file", Value::Null)
                .await?;
            Ok(asked.then_some(()))
        };
        self.expect(&format!("lecture de la {what}"), secs(20), loaded)
            .await?;
        self.pause(800, 1500).await;
        button
            .call::<()>("el => { el.click(); }", Value::Null)
            .await?;
        let applied = || async {
            let served: bool = self
                .page
                .call("() => window.__xmcpImage.served", Value::Null)
                .await?;
            Ok((served && apply().await?.is_none()).then_some(()))
        };
        self.expect(&format!("application de la {what}"), secs(20), applied)
            .await?;
        self.pause(800, 1500).await;
        Ok(())
    }
}
