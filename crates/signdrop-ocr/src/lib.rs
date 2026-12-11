use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use image::{RgbaImage, imageops};
use rusto::{
    DetectTextBuilderExt, DetectTextResult, InitializeConfig, RustO,
    download::parse_config_with_auto_download,
};
use signdrop_core::{OcrEngine, TextBox};

/// Pure-Rust cross-platform offline OCR engine backed by `rusto-rs` (`ppocrv6-tiny-fp16`).
pub struct RustoOcrEngine {
    inner: Mutex<RustO>,
}

impl RustoOcrEngine {
    /// Initialize PP-OCRv6 Tiny FP16 (~3.1 MB weights, Simplified Chinese + English).
    ///
    /// If `models_dir` already contains the weights, initialization is 100% offline.
    /// Otherwise, if `allow_download` is true, weights are cached into `models_dir` once.
    pub fn initialize(models_dir: Option<&Path>, allow_download: bool) -> Result<Self> {
        rusto::init();
        let json = match models_dir {
            Some(dir) => {
                let escaped = dir.display().to_string().replace('\\', "\\\\");
                format!(r#"{{"model":"ppocrv6-tiny-fp16","cache_dir":"{escaped}"}}"#)
            }
            None => r#"{"model":"ppocrv6-tiny-fp16"}"#.to_string(),
        };

        let cfg = if allow_download {
            parse_config_with_auto_download(&json)
                .map_err(|e| anyhow::anyhow!("failed to prepare PP-OCRv6 Tiny config: {e}"))?
        } else {
            InitializeConfig::from_json(&json)
                .map_err(|e| anyhow::anyhow!("offline PP-OCRv6 Tiny models not found: {e}"))?
        };

        let engine = RustO::initialize(cfg).context("failed to initialize RustO engine")?;
        Ok(Self {
            inner: Mutex::new(engine),
        })
    }
}

impl OcrEngine for RustoOcrEngine {
    fn recognize(&self, image: &RgbaImage) -> Result<Vec<TextBox>> {
        let orig_w = image.width();
        let orig_h = image.height();
        if orig_w == 0 || orig_h == 0 {
            return Ok(Vec::new());
        }

        // Downscale very large screenshots to max side 1280px for fast detection, then map boxes back.
        let max_side = orig_w.max(orig_h);
        let (work_rgba, inv_scale) = if max_side > 1280 {
            let ratio = 1280.0 / max_side as f32;
            let nw = ((orig_w as f32 * ratio).round() as u32).max(1);
            let nh = ((orig_h as f32 * ratio).round() as u32).max(1);
            let resized = imageops::resize(image, nw, nh, imageops::FilterType::Triangle);
            (resized, 1.0 / ratio)
        } else {
            (image.clone(), 1.0f32)
        };

        let w = work_rgba.width();
        let h = work_rgba.height();
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for px in work_rgba.pixels() {
            let a = px[3] as f32 / 255.0;
            let inv = 1.0 - a;
            rgb.push((px[0] as f32 * a + 255.0 * inv).round() as u8);
            rgb.push((px[1] as f32 * a + 255.0 * inv).round() as u8);
            rgb.push((px[2] as f32 * a + 255.0 * inv).round() as u8);
        }

        let stride = (w as usize) * 3;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("OCR engine mutex poisoned"))?;

        let result = guard
            .detect_text_rgb_builder(&rgb, w, h, stride)
            .with_auto_unwarp(false)
            .with_orientation_detection(false)
            .with_line_classification(false)
            .as_lines()
            .run()
            .context("RustO text detection failed")?;

        let mut boxes = Vec::new();
        if let DetectTextResult::Structured(items) = result {
            for item in items {
                let Some((min_x, min_y, max_x, max_y)) = quad_bounds(&item.box_points) else {
                    continue;
                };
                boxes.push(TextBox {
                    text: item.text,
                    x: min_x * inv_scale,
                    y: min_y * inv_scale,
                    w: ((max_x - min_x) * inv_scale).max(1.0),
                    h: ((max_y - min_y) * inv_scale).max(1.0),
                    score: item.score,
                });
            }
        }

        Ok(boxes)
    }
}

fn quad_bounds(pts: &[(f32, f32); 4]) -> Option<(f32, f32, f32, f32)> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &(x, y) in pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if min_x.is_finite() && max_x > min_x && max_y > min_y {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}
