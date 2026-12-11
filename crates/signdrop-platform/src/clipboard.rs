use std::borrow::Cow;

use anyhow::{Context, Result};
use arboard::{Clipboard, ImageData};
use image::RgbaImage;

/// Read an RGBA bitmap image from the OS clipboard if present.
pub fn read_clipboard_image() -> Result<Option<RgbaImage>> {
    let mut cb = Clipboard::new().context("failed to access system clipboard")?;
    match cb.get_image() {
        Ok(img_data) => {
            let w = img_data.width as u32;
            let h = img_data.height as u32;
            let bytes = img_data.bytes.into_owned();
            let img = RgbaImage::from_raw(w, h, bytes)
                .context("clipboard image dimensions do not match RGBA buffer length")?;
            Ok(Some(img))
        }
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(e) => Err(e).context("failed to read image from clipboard"),
    }
}

/// Write an RGBA bitmap image to the OS clipboard.
pub fn write_clipboard_image(img: &RgbaImage) -> Result<()> {
    let mut cb = Clipboard::new().context("failed to access system clipboard")?;
    let data = ImageData {
        width: img.width() as usize,
        height: img.height() as usize,
        bytes: Cow::Borrowed(img.as_raw()),
    };
    cb.set_image(data)
        .context("failed to write image to system clipboard")?;
    Ok(())
}
