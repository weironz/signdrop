use std::collections::VecDeque;

use anyhow::{Result, bail};
use image::{Rgba, RgbaImage, imageops};

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    /// Optional normalized crop ROI `[x0, y0, x1, y1]` in `0.0..=1.0`.
    pub roi: Option<[f32; 4]>,
    /// Upscale factor applied to ROI before matting (1 or 2).
    pub upscale: u32,
    /// Normalized luminance below this becomes 100% opaque ink (default `0.42`).
    pub black_point: f32,
    /// Normalized luminance above this becomes 100% transparent paper (default `0.86`).
    pub white_point: f32,
    /// Connected components smaller than this pixel count are removed as paper specks.
    pub min_component_pixels: usize,
    /// Margin padding around tight signature bounding box in output pixels.
    pub padding: u32,
    /// Output ink RGB color (default `#121418`).
    pub ink_rgb: [u8; 3],
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            roi: None,
            upscale: 2,
            black_point: 0.42,
            white_point: 0.86,
            min_component_pixels: 25,
            padding: 16,
            ink_rgb: [0x12, 0x14, 0x18],
        }
    }
}

/// Extract a crisp, anti-aliased transparent signature PNG from a photo on white paper.
pub fn extract_signature(src: &RgbaImage, opts: &ExtractOptions) -> Result<RgbaImage> {
    let (src_w, src_h) = src.dimensions();
    if src_w == 0 || src_h == 0 {
        bail!("source image is empty");
    }

    let (rx0, ry0, rw, rh) = if let Some([fx0, fy0, fx1, fy1]) = opts.roi {
        let x0 = ((fx0.clamp(0.0, 0.99)) * src_w as f32).round() as u32;
        let y0 = ((fy0.clamp(0.0, 0.99)) * src_h as f32).round() as u32;
        let x1 = ((fx1.clamp(0.01, 1.0)) * src_w as f32).round() as u32;
        let y1 = ((fy1.clamp(0.01, 1.0)) * src_h as f32).round() as u32;
        let w = x1.saturating_sub(x0).max(1);
        let h = y1.saturating_sub(y0).max(1);
        (x0, y0, w, h)
    } else {
        (0, 0, src_w, src_h)
    };

    let cropped = imageops::crop_imm(src, rx0, ry0, rw, rh).to_image();
    let scale = opts.upscale.clamp(1, 3);
    let work = if scale > 1 {
        imageops::resize(
            &cropped,
            rw * scale,
            rh * scale,
            imageops::FilterType::CatmullRom,
        )
    } else {
        cropped
    };

    let w = work.width() as usize;
    let h = work.height() as usize;
    let len = w * h;

    // 1. Grayscale luminance in [0.0, 1.0]
    let mut lum = vec![0.0f32; len];
    for (i, px) in work.pixels().enumerate() {
        let r = px[0] as f32 / 255.0;
        let g = px[1] as f32 / 255.0;
        let b = px[2] as f32 / 255.0;
        // Blend transparent pixels onto white paper
        let a = px[3] as f32 / 255.0;
        let l = 0.299 * r + 0.587 * g + 0.114 * b;
        lum[i] = l * a + (1.0 - a);
    }

    // 2. Smooth local paper illumination estimation:
    //    separable local max filter (morphological dilation) + separable box blur.
    let radius = ((w.min(h) / 22).clamp(12, 42)) as usize;
    let max_field = separable_max_filter(&lum, w, h, radius);
    let bg_field = separable_box_blur(&max_field, w, h, radius);

    // 3. Illumination division + smoothstep alpha matting
    let bp = opts.black_point.clamp(0.05, 0.85);
    let wp = opts.white_point.clamp(bp + 0.05, 0.99);
    let mut alpha = vec![0u8; len];
    for i in 0..len {
        let bg = bg_field[i].max(0.08);
        let norm = (lum[i] / bg).clamp(0.0, 1.0);
        let t = ((norm - bp) / (wp - bp)).clamp(0.0, 1.0);
        // Hermite smoothstep: 0 at ink (bp), 1 at paper (wp)
        let paper = t * t * (3.0 - 2.0 * t);
        let ink_alpha = ((1.0 - paper) * 255.0).round().clamp(0.0, 255.0) as u8;
        alpha[i] = if ink_alpha < 8 { 0 } else { ink_alpha };
    }

    // 4. Connected component filtering (remove small isolated dust specks)
    if opts.min_component_pixels > 1 {
        remove_small_components(&mut alpha, w, h, opts.min_component_pixels);
    }

    // 5. Find tight bounding box of remaining ink pixels
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if alpha[row + x] >= 16 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    if !found {
        bail!("no ink strokes detected in image");
    }

    let pad = opts.padding as usize;
    let crop_w = (max_x - min_x + 1) + pad * 2;
    let crop_h = (max_y - min_y + 1) + pad * 2;

    let mut out = RgbaImage::from_pixel(crop_w as u32, crop_h as u32, Rgba([0, 0, 0, 0]));
    let [ir, ig, ib] = opts.ink_rgb;
    for y in min_y..=max_y {
        let row = y * w;
        for x in min_x..=max_x {
            let a = alpha[row + x];
            if a > 0 {
                let ox = (x - min_x + pad) as u32;
                let oy = (y - min_y + pad) as u32;
                out.put_pixel(ox, oy, Rgba([ir, ig, ib, a]));
            }
        }
    }

    Ok(out)
}

fn separable_max_filter(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; w * h];
    let mut deque: VecDeque<(usize, f32)> = VecDeque::with_capacity(radius * 2 + 2);

    // Horizontal pass (O(w*h) monotonic queue)
    for y in 0..h {
        let row = y * w;
        deque.clear();
        for x in 0..w {
            let hi = (x + radius).min(w - 1);
            // Push new elements up to hi
            let start_push = if x == 0 { 0 } else { hi };
            for px in start_push..=hi {
                let val = src[row + px];
                while deque.back().is_some_and(|&(_, v)| v <= val) {
                    deque.pop_back();
                }
                deque.push_back((px, val));
            }
            let lo = x.saturating_sub(radius);
            while deque.front().is_some_and(|&(idx, _)| idx < lo) {
                deque.pop_front();
            }
            tmp[row + x] = deque.front().map_or(src[row + x], |&(_, v)| v);
        }
    }

    // Vertical pass
    let mut dst = vec![0.0f32; w * h];
    for x in 0..w {
        deque.clear();
        for y in 0..h {
            let hi = (y + radius).min(h - 1);
            let start_push = if y == 0 { 0 } else { hi };
            for py in start_push..=hi {
                let val = tmp[py * w + x];
                while deque.back().is_some_and(|&(_, v)| v <= val) {
                    deque.pop_back();
                }
                deque.push_back((py, val));
            }
            let lo = y.saturating_sub(radius);
            while deque.front().is_some_and(|&(idx, _)| idx < lo) {
                deque.pop_front();
            }
            dst[y * w + x] = deque.front().map_or(tmp[y * w + x], |&(_, v)| v);
        }
    }

    dst
}

fn separable_box_blur(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; w * h];
    let mut prefix = vec![0.0f32; w.max(h) + 1];

    // Horizontal prefix-sum box blur
    for y in 0..h {
        let row = y * w;
        prefix[0] = 0.0;
        for x in 0..w {
            prefix[x + 1] = prefix[x] + src[row + x];
        }
        for x in 0..w {
            let lo = x.saturating_sub(radius);
            let hi = (x + radius + 1).min(w);
            tmp[row + x] = (prefix[hi] - prefix[lo]) / (hi - lo) as f32;
        }
    }

    // Vertical prefix-sum box blur
    let mut dst = vec![0.0f32; w * h];
    for x in 0..w {
        prefix[0] = 0.0;
        for y in 0..h {
            prefix[y + 1] = prefix[y] + tmp[y * w + x];
        }
        for y in 0..h {
            let lo = y.saturating_sub(radius);
            let hi = (y + radius + 1).min(h);
            dst[y * w + x] = (prefix[hi] - prefix[lo]) / (hi - lo) as f32;
        }
    }

    dst
}

fn remove_small_components(alpha: &mut [u8], w: usize, h: usize, min_pixels: usize) {
    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut comp = Vec::new();

    const DIRS: [(isize, isize); 8] = [
        (-1, -1),
        (0, -1),
        (1, -1),
        (-1, 0),
        (1, 0),
        (-1, 1),
        (0, 1),
        (1, 1),
    ];

    for start_y in 0..h {
        for start_x in 0..w {
            let idx = start_y * w + start_x;
            if visited[idx] || alpha[idx] < 20 {
                continue;
            }
            visited[idx] = true;
            queue.clear();
            comp.clear();
            queue.push_back((start_x, start_y));
            comp.push(idx);

            while let Some((cx, cy)) = queue.pop_front() {
                for (dx, dy) in DIRS {
                    let nx = cx as isize + dx;
                    let ny = cy as isize + dy;
                    if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                        continue;
                    }
                    let ux = nx as usize;
                    let uy = ny as usize;
                    let nidx = uy * w + ux;
                    if !visited[nidx] && alpha[nidx] >= 20 {
                        visited[nidx] = true;
                        queue.push_back((ux, uy));
                        comp.push(nidx);
                    }
                }
            }

            if comp.len() < min_pixels {
                for &cidx in &comp {
                    alpha[cidx] = 0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_dark_stroke_from_gradient_paper() {
        let mut img = RgbaImage::new(160, 100);
        // Paper with uneven illumination gradient from 245 (left) to 180 (right)
        for y in 0..100 {
            for x in 0..160 {
                let v = (245.0 - (x as f32 / 160.0) * 65.0) as u8;
                img.put_pixel(x, y, Rgba([v, v, v, 255]));
            }
        }
        // Draw a thick signature-like stroke in the middle
        for x in 40..120 {
            let y = 50 + ((x as f32 * 0.15).sin() * 12.0) as i32;
            for dy in -2..=2 {
                img.put_pixel(x, (y + dy) as u32, Rgba([22, 22, 26, 255]));
            }
        }
        // Add an isolated 2x2 dust speck
        img.put_pixel(10, 10, Rgba([30, 30, 30, 255]));
        img.put_pixel(11, 10, Rgba([30, 30, 30, 255]));

        let res = extract_signature(
            &img,
            &ExtractOptions {
                upscale: 1,
                padding: 4,
                min_component_pixels: 15,
                ..Default::default()
            },
        )
        .expect("extraction should succeed");

        assert!(res.width() < 120 && res.height() < 60);
        // Corners should be fully transparent (paper removed + dust speck removed)
        assert_eq!(res.get_pixel(0, 0)[3], 0);
        // Center area should have opaque ink pixels
        let opaque_count = res.pixels().filter(|p| p[3] > 200).count();
        assert!(opaque_count > 100);
    }
}
