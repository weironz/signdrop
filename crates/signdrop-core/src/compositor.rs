use std::io::Cursor;
use std::sync::Arc;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use anyhow::{Context, Result};
use image::{ImageFormat, Rgba, RgbaImage, imageops};

use crate::model::DocumentState;

/// Pure-Rust TrueType/OpenType glyph rasterizer for burning date/remark text into exported PNGs.
#[derive(Clone)]
pub struct FontRenderer {
    font: Arc<FontVec>,
}

impl FontRenderer {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        let font = FontVec::try_from_vec(bytes).context("invalid TTF/OTF font bytes")?;
        Ok(Self {
            font: Arc::new(font),
        })
    }

    /// Measure `(width, height)` in pixels for a single-line string at `font_size_px`.
    pub fn measure_text(&self, text: &str, font_size_px: f32) -> (f32, f32) {
        let scale = PxScale::from(font_size_px.max(8.0));
        let scaled = self.font.as_scaled(scale);
        let mut width = 0.0f32;
        let mut prev = None;
        for ch in text.chars() {
            let gid = scaled.glyph_id(ch);
            if let Some(p) = prev {
                width += scaled.kern(p, gid);
            }
            width += scaled.h_advance(gid);
            prev = Some(gid);
        }
        let height = scaled.ascent() - scaled.descent();
        (width, height.max(font_size_px))
    }

    /// Alpha-blend centered single-line text onto `canvas`.
    pub fn draw_text_centered(
        &self,
        canvas: &mut RgbaImage,
        text: &str,
        center: (f32, f32),
        font_size_px: f32,
        rgb: [u8; 3],
        opacity: f32,
    ) {
        if text.is_empty() {
            return;
        }
        let (center_x, center_y) = center;
        let scale = PxScale::from(font_size_px.max(8.0));
        let scaled = self.font.as_scaled(scale);
        let (total_w, _) = self.measure_text(text, font_size_px);

        let start_x = center_x - total_w * 0.5;
        let baseline_y = center_y + (scaled.ascent() + scaled.descent()) * 0.5;

        let cw = canvas.width() as i32;
        let ch = canvas.height() as i32;
        let op = opacity.clamp(0.0, 1.0);

        let mut caret_x = start_x;
        let mut prev = None;

        for ch_val in text.chars() {
            let gid = scaled.glyph_id(ch_val);
            if let Some(p) = prev {
                caret_x += scaled.kern(p, gid);
            }
            let glyph = gid.with_scale_and_position(scale, point(caret_x, baseline_y));
            if let Some(outlined) = self.font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                let ox = bounds.min.x.floor() as i32;
                let oy = bounds.min.y.floor() as i32;
                outlined.draw(|gx, gy, cov| {
                    let px = ox + gx as i32;
                    let py = oy + gy as i32;
                    if px >= 0 && py >= 0 && px < cw && py < ch {
                        let a = (cov * op).clamp(0.0, 1.0);
                        if a > 0.002 {
                            let dst = canvas.get_pixel_mut(px as u32, py as u32);
                            blend_pixel(dst, rgb, a);
                        }
                    }
                });
            }
            caret_x += scaled.h_advance(gid);
            prev = Some(gid);
        }
    }
}

/// Recolor a transparent signature mask and optionally apply smooth bilinear rotation + opacity.
///
/// Used both by the GPUI preview cache (solving GPUI's axis-aligned `paint_image` constraint)
/// and by `compose_document` so preview and export remain 100% pixel-consistent.
pub fn tint_and_rotate_signature(
    sig: &RgbaImage,
    ink_rgb: [u8; 3],
    rotate_deg: f32,
    opacity: f32,
) -> RgbaImage {
    let op = opacity.clamp(0.0, 1.0);
    let [ir, ig, ib] = ink_rgb;
    let w = sig.width();
    let h = sig.height();
    if w == 0 || h == 0 {
        return RgbaImage::new(1, 1);
    }

    // Fast path: no rotation
    if rotate_deg.abs() < 0.05 {
        let mut out = RgbaImage::new(w, h);
        for (dst, src) in out.pixels_mut().zip(sig.pixels()) {
            let a = (src[3] as f32 * op).round().clamp(0.0, 255.0) as u8;
            *dst = if a == 0 {
                Rgba([0, 0, 0, 0])
            } else {
                Rgba([ir, ig, ib, a])
            };
        }
        return out;
    }

    let rad = rotate_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let fw = w as f32;
    let fh = h as f32;

    let out_w = (fw * cos_a.abs() + fh * sin_a.abs()).ceil().max(1.0) as u32;
    let out_h = (fw * sin_a.abs() + fh * cos_a.abs()).ceil().max(1.0) as u32;

    let src_cx = fw * 0.5;
    let src_cy = fh * 0.5;
    let dst_cx = out_w as f32 * 0.5;
    let dst_cy = out_h as f32 * 0.5;

    let mut out = RgbaImage::from_pixel(out_w, out_h, Rgba([0, 0, 0, 0]));
    for dy in 0..out_h {
        let ry = (dy as f32 + 0.5) - dst_cy;
        for dx in 0..out_w {
            let rx = (dx as f32 + 0.5) - dst_cx;
            // Inverse rotate to sample source
            let sx = rx * cos_a + ry * sin_a + src_cx - 0.5;
            let sy = -rx * sin_a + ry * cos_a + src_cy - 0.5;
            let alpha_sample = sample_alpha_bilinear(sig, sx, sy) * op;
            let a = alpha_sample.round().clamp(0.0, 255.0) as u8;
            if a > 0 {
                out.put_pixel(dx, dy, Rgba([ir, ig, ib, a]));
            }
        }
    }

    out
}

fn sample_alpha_bilinear(img: &RgbaImage, x: f32, y: f32) -> f32 {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    if x0 < -1 || y0 < -1 || x0 >= w || y0 >= h {
        return 0.0;
    }
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let get_a = |ix: i32, iy: i32| -> f32 {
        if ix < 0 || iy < 0 || ix >= w || iy >= h {
            0.0
        } else {
            img.get_pixel(ix as u32, iy as u32)[3] as f32
        }
    };

    let a00 = get_a(x0, y0);
    let a10 = get_a(x0 + 1, y0);
    let a01 = get_a(x0, y0 + 1);
    let a11 = get_a(x0 + 1, y0 + 1);

    let top = a00 * (1.0 - fx) + a10 * fx;
    let bot = a01 * (1.0 - fx) + a11 * fx;
    top * (1.0 - fy) + bot * fy
}

/// Composite final clean high-resolution document image (without UI selection guides).
pub fn compose_document(
    bg: &RgbaImage,
    sig: Option<&RgbaImage>,
    state: &DocumentState,
    font: Option<&FontRenderer>,
) -> RgbaImage {
    let mut canvas = bg.clone();
    let bg_w = canvas.width() as f32;
    let bg_h = canvas.height() as f32;

    if let Some(sig_raw) = sig {
        let sbox = state.sig_box();
        let target_w = sbox.w.round().max(1.0) as u32;
        let target_h = sbox.h.round().max(1.0) as u32;

        // Resize first in high quality, then tint & rotate around center for sharpest edges
        let resized = imageops::resize(sig_raw, target_w, target_h, imageops::FilterType::Lanczos3);
        let transformed = tint_and_rotate_signature(
            &resized,
            state.ink_rgb,
            state.sig_rotate_deg,
            state.sig_opacity,
        );

        let cx = bg_w * state.sig_x_ratio;
        let cy = bg_h * state.sig_y_ratio;
        let ox = (cx - transformed.width() as f32 * 0.5).round() as i32;
        let oy = (cy - transformed.height() as f32 * 0.5).round() as i32;

        overlay_alpha(&mut canvas, &transformed, ox, oy);
    }

    if state.show_date && !state.date_text.trim().is_empty() {
        let cx = bg_w * state.date_x_ratio;
        let cy = bg_h * state.date_y_ratio;
        let font_size = state.date_font_size_px();
        let date_opacity = (state.sig_opacity * 0.92).clamp(0.0, 1.0);
        if let Some(f) = font {
            f.draw_text_centered(
                &mut canvas,
                &state.date_text,
                (cx, cy),
                font_size,
                state.ink_rgb,
                date_opacity,
            );
        }
    }

    canvas
}

fn overlay_alpha(dst: &mut RgbaImage, src: &RgbaImage, ox: i32, oy: i32) {
    let dw = dst.width() as i32;
    let dh = dst.height() as i32;
    let sw = src.width() as i32;
    let sh = src.height() as i32;

    for sy in 0..sh {
        let dy = oy + sy;
        if dy < 0 || dy >= dh {
            continue;
        }
        for sx in 0..sw {
            let dx = ox + sx;
            if dx < 0 || dx >= dw {
                continue;
            }
            let sp = src.get_pixel(sx as u32, sy as u32);
            if sp[3] == 0 {
                continue;
            }
            let a = sp[3] as f32 / 255.0;
            let dp = dst.get_pixel_mut(dx as u32, dy as u32);
            blend_pixel(dp, [sp[0], sp[1], sp[2]], a);
        }
    }
}

#[inline]
fn blend_pixel(dst: &mut Rgba<u8>, src_rgb: [u8; 3], src_a: f32) {
    let inv = 1.0 - src_a;
    let da = dst[3] as f32 / 255.0;
    let out_a = src_a + da * inv;
    if out_a <= 0.0001 {
        *dst = Rgba([0, 0, 0, 0]);
        return;
    }
    for c in 0..3 {
        let val = (src_rgb[c] as f32 * src_a + dst[c] as f32 * da * inv) / out_a;
        dst[c] = val.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .context("failed to encode PNG")?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AppConfig;

    #[test]
    fn rotation_preserves_ink_and_expands_bounds() {
        let mut sig = RgbaImage::from_pixel(100, 40, Rgba([0, 0, 0, 0]));
        for x in 10..90 {
            sig.put_pixel(x, 20, Rgba([0, 0, 0, 255]));
        }
        let rot = tint_and_rotate_signature(&sig, [0x16, 0x32, 0x5C], 15.0, 0.9);
        assert!(rot.width() > 100);
        assert!(rot.height() > 40);
        let colored = rot
            .pixels()
            .filter(|p| p[3] > 100 && p[0] == 0x16 && p[1] == 0x32 && p[2] == 0x5C)
            .count();
        assert!(colored > 50);
    }

    #[test]
    fn compose_and_encode_png_roundtrip() {
        let bg = RgbaImage::from_pixel(400, 200, Rgba([255, 255, 255, 255]));
        let sig = RgbaImage::from_pixel(80, 40, Rgba([18, 20, 24, 255]));
        let mut state = DocumentState::from_config(&AppConfig::default(), "2026-12-11".into());
        state.bg_width = 400;
        state.bg_height = 200;
        state.sig_width = 80;
        state.sig_height = 40;
        let out = compose_document(&bg, Some(&sig), &state, None);
        let png = encode_png(&out).expect("png encode");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        // Signature area should have darkened pixels
        let dark = out.pixels().filter(|p| p[0] < 50).count();
        assert!(dark > 100);
    }
}
