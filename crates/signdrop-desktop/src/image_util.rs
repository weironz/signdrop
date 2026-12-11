use std::sync::Arc;

use gpui_kit::RenderImage;
use image::{Frame, RgbaImage};

/// Convert a standard RGBA `image::RgbaImage` into a GPUI `RenderImage` (which expects BGRA).
pub fn rgba_to_render_image(src: &RgbaImage) -> Arc<RenderImage> {
    let mut bgra = src.clone();
    for px in bgra.pixels_mut() {
        px.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(bgra)]))
}

/// Convert RGB triple + alpha to GPUI `Rgba` color.
pub fn rgb_to_gpui(rgb: [u8; 3], alpha: f32) -> gpui_kit::Rgba {
    gpui_kit::Rgba {
        r: rgb[0] as f32 / 255.0,
        g: rgb[1] as f32 / 255.0,
        b: rgb[2] as f32 / 255.0,
        a: alpha.clamp(0.0, 1.0),
    }
}
