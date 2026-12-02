//! Icon decoding and shrinking.

use image::{ImageReader, Limits, imageops::FilterType};
use lodestone_types::{Error, Result};
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// Largest side of a stored icon.
pub(crate) const MAX_ICON_PX: u32 = 256;
/// Refuse absurd sources (decompression bombs) before decoding.
const MAX_SOURCE_PX: u32 = 8192;

/// Decode `src`, shrink it to fit in 256×256 (keeping aspect, never enlarging) and
/// return PNG bytes. Blocking; call from `spawn_blocking`.
pub(crate) fn render_icon_png(src: &Path) -> Result<Vec<u8>> {
    let mut reader = ImageReader::open(src)
        .map_err(|e| Error::io(src, e))?
        .with_guessed_format()
        .map_err(|e| Error::io(src, e))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_PX);
    limits.max_image_height = Some(MAX_SOURCE_PX);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| Error::parse(format!("icon {}", src.display()), e))?;
    let img = if img.width() > MAX_ICON_PX || img.height() > MAX_ICON_PX {
        img.resize(MAX_ICON_PX, MAX_ICON_PX, FilterType::Lanczos3)
    } else {
        img
    };
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| Error::parse(format!("icon {}", src.display()), e))?;
    Ok(out.into_inner())
}

/// [`render_icon_png`] on the blocking pool.
pub(crate) async fn render_icon_png_async(src: PathBuf) -> Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || render_icon_png(&src))
        .await
        .map_err(|e| Error::other(format!("icon task failed: {e}")))?
}
