use anyhow::Result;
use image::RgbaImage;
use serde::{Deserialize, Serialize};

use crate::model::{BoxRect, TemplateMemory};

/// Recognized text bounding box in document pixel coordinates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub score: f32,
}

impl TextBox {
    pub fn rect(&self) -> BoxRect {
        BoxRect::new(self.x, self.y, self.w, self.h)
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn normalized_text(&self) -> String {
        self.text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_lowercase()
    }
}

/// Platform-agnostic offline OCR engine abstraction.
pub trait OcrEngine: Send + Sync {
    fn recognize(&self, image: &RgbaImage) -> Result<Vec<TextBox>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CandidateKind {
    TableCell,
    Underline,
    Whitespace,
    Template,
    Fallback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateSlot {
    pub label: String,
    pub rect: BoxRect,
    pub kind: CandidateKind,
    pub confidence: f32,
    pub suggested_scale_pct: f32,
    pub center_x_ratio: f32,
    pub center_y_ratio: f32,
}

#[derive(Debug, Clone, Default)]
pub struct LocateOptions {
    /// Signature aspect ratio (`sig_height / sig_width`) used for Auto-Fit sizing.
    pub sig_aspect: f32,
    /// Optional user name (e.g. "张三") for multi-row roster row disambiguation.
    pub user_name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LocateResult {
    pub candidates: Vec<CandidateSlot>,
    pub date_pos: Option<(f32, f32)>,
    pub template_matched: bool,
    pub fingerprint: String,
    pub table_bottom_y: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
pub struct GridSegment {
    /// Fixed coordinate (`y` for horizontal segment, `x` for vertical segment).
    pub pos: f32,
    /// Span start (`x0` for horizontal, `y0` for vertical).
    pub start: f32,
    /// Span end (`x1` for horizontal, `y1` for vertical).
    pub end: f32,
}

#[derive(Debug, Clone, Default)]
pub struct TableGrid {
    pub h_lines: Vec<GridSegment>,
    pub v_lines: Vec<GridSegment>,
    pub table_bounds: Option<BoxRect>,
}

/// Detect crisp dark table borders while ignoring faint Excel background gridlines.
pub fn detect_table_grid(img: &RgbaImage) -> TableGrid {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w < 32 || h < 32 {
        return TableGrid::default();
    }

    // Build dark-pixel mask: luminance < 130 filters out faint Excel gridlines (~212..230).
    let mut dark = vec![false; w * h];
    for (i, px) in img.pixels().enumerate() {
        let a = px[3] as f32 / 255.0;
        let lum = (0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32) * a
            + 255.0 * (1.0 - a);
        dark[i] = lum < 130.0;
    }

    let min_h_len = ((w as f32 * 0.055) as usize).max(40);
    let min_v_len = ((h as f32 * 0.055) as usize).max(24);
    let max_gap = 2usize;

    // Extract raw horizontal runs
    let mut raw_h: Vec<GridSegment> = Vec::new();
    for y in 0..h {
        let row = y * w;
        let mut x = 0;
        while x < w {
            if !dark[row + x] {
                x += 1;
                continue;
            }
            let start = x;
            let mut end = x;
            let mut gap = 0;
            while x < w {
                if dark[row + x] {
                    end = x;
                    gap = 0;
                } else {
                    gap += 1;
                    if gap > max_gap {
                        break;
                    }
                }
                x += 1;
            }
            if end - start + 1 >= min_h_len {
                raw_h.push(GridSegment {
                    pos: y as f32,
                    start: start as f32,
                    end: end as f32,
                });
            }
        }
    }

    // Extract raw vertical runs
    let mut raw_v: Vec<GridSegment> = Vec::new();
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if !dark[y * w + x] {
                y += 1;
                continue;
            }
            let start = y;
            let mut end = y;
            let mut gap = 0;
            while y < h {
                if dark[y * w + x] {
                    end = y;
                    gap = 0;
                } else {
                    gap += 1;
                    if gap > max_gap {
                        break;
                    }
                }
                y += 1;
            }
            if end - start + 1 >= min_v_len {
                raw_v.push(GridSegment {
                    pos: x as f32,
                    start: start as f32,
                    end: end as f32,
                });
            }
        }
    }

    let h_lines = merge_segments(raw_h, 4.0);
    let v_lines = merge_segments(raw_v, 4.0);

    // Estimate overall table outer bounds from longest border lines
    let mut table_bounds = None;
    let long_h: Vec<&GridSegment> = h_lines
        .iter()
        .filter(|s| (s.end - s.start) >= w as f32 * 0.25)
        .collect();
    if long_h.len() >= 2 {
        let min_x = long_h.iter().map(|s| s.start).fold(f32::INFINITY, f32::min);
        let max_x = long_h
            .iter()
            .map(|s| s.end)
            .fold(f32::NEG_INFINITY, f32::max);
        let min_y = long_h.iter().map(|s| s.pos).fold(f32::INFINITY, f32::min);
        let max_y = long_h
            .iter()
            .map(|s| s.pos)
            .fold(f32::NEG_INFINITY, f32::max);
        if max_x > min_x && max_y > min_y {
            table_bounds = Some(BoxRect::from_edges(min_x, min_y, max_x, max_y));
        }
    }

    TableGrid {
        h_lines,
        v_lines,
        table_bounds,
    }
}

fn merge_segments(mut segs: Vec<GridSegment>, pos_tol: f32) -> Vec<GridSegment> {
    if segs.is_empty() {
        return segs;
    }
    segs.sort_by(|a, b| {
        a.pos
            .total_cmp(&b.pos)
            .then_with(|| a.start.total_cmp(&b.start))
    });

    let mut merged: Vec<(f32, f32, f32, usize)> = Vec::new();
    for s in segs {
        if let Some(last) = merged.last_mut() {
            let avg_pos = last.0 / last.3 as f32;
            let overlaps = s.start <= last.2 + 8.0 && s.end >= last.1 - 8.0;
            if (s.pos - avg_pos).abs() <= pos_tol && overlaps {
                last.0 += s.pos;
                last.1 = last.1.min(s.start);
                last.2 = last.2.max(s.end);
                last.3 += 1;
                continue;
            }
        }
        merged.push((s.pos, s.start, s.end, 1));
    }

    merged
        .into_iter()
        .map(|(sum_pos, start, end, count)| GridSegment {
            pos: sum_pos / count as f32,
            start,
            end,
        })
        .collect()
}

/// Find the dark-bordered cell enclosing point `(px, py)`.
fn find_enclosing_cell(grid: &TableGrid, px: f32, py: f32) -> Option<BoxRect> {
    let margin = 6.0;
    let top = grid
        .h_lines
        .iter()
        .filter(|l| l.pos <= py && l.start - margin <= px && l.end + margin >= px)
        .map(|l| l.pos)
        .fold(f32::NEG_INFINITY, f32::max);

    let bottom = grid
        .h_lines
        .iter()
        .filter(|l| l.pos >= py && l.start - margin <= px && l.end + margin >= px)
        .map(|l| l.pos)
        .fold(f32::INFINITY, f32::min);

    let left = grid
        .v_lines
        .iter()
        .filter(|l| l.pos <= px && l.start - margin <= py && l.end + margin >= py)
        .map(|l| l.pos)
        .fold(f32::NEG_INFINITY, f32::max);

    let right = grid
        .v_lines
        .iter()
        .filter(|l| l.pos >= px && l.start - margin <= py && l.end + margin >= py)
        .map(|l| l.pos)
        .fold(f32::INFINITY, f32::min);

    if top.is_finite()
        && bottom.is_finite()
        && left.is_finite()
        && right.is_finite()
        && (right - left) >= 24.0
        && (bottom - top) >= 16.0
    {
        Some(BoxRect::from_edges(left, top, right, bottom))
    } else {
        None
    }
}

/// Measure fraction of dark ink pixels inside an inset rectangle (`0.0` = completely empty).
fn cell_dark_ratio(img: &RgbaImage, rect: BoxRect) -> f32 {
    let inset_x = (rect.w * 0.08).clamp(4.0, 12.0);
    let inset_y = (rect.h * 0.10).clamp(4.0, 10.0);
    let x0 = ((rect.x + inset_x).floor().max(0.0) as u32).min(img.width());
    let y0 = ((rect.y + inset_y).floor().max(0.0) as u32).min(img.height());
    let x1 = ((rect.right() - inset_x).ceil().max(0.0) as u32).min(img.width());
    let y1 = ((rect.bottom() - inset_y).ceil().max(0.0) as u32).min(img.height());
    if x1 <= x0 || y1 <= y0 {
        return 1.0;
    }

    let mut total = 0u64;
    let mut dark = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let px = img.get_pixel(x, y);
            let lum = 0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32;
            total += 1;
            if lum < 170.0 && px[3] > 128 {
                dark += 1;
            }
        }
    }
    if total == 0 {
        1.0
    } else {
        dark as f32 / total as f32
    }
}

/// Compute Auto-Fit signature width percentage of document width so signature fits nicely in `cell`.
fn compute_auto_fit_scale_pct(cell: BoxRect, doc_w: f32, sig_aspect: f32) -> f32 {
    let aspect = if sig_aspect > 0.05 { sig_aspect } else { 0.59 };
    let max_w = cell.w * 0.78;
    let max_h = cell.h * 0.78;
    let fit_w = max_w.min(max_h / aspect);
    ((fit_w / doc_w.max(1.0)) * 100.0).clamp(4.5, 45.0)
}

/// Score an OCR text box for how likely it is a personal signature label.
/// Returns `None` if unrelated or explicitly excluded (e.g. 核准 / 制表).
fn score_signature_keyword(raw: &str) -> Option<(f32, &'static str)> {
    let s = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();

    // Negative exclusions (approval/accounting stamps, not employee signature)
    const NEGATIVES: &[&str] = &[
        "核准", "审批", "复核", "制表", "审核", "主管", "经理", "财务", "出纳", "会计",
    ];
    for neg in NEGATIVES {
        if s.contains(neg) && !s.contains("领款") && !s.contains("员工") && !s.contains("本人")
        {
            return None;
        }
    }

    // Ranked positive signature phrases
    const POSITIVES: &[(&str, f32)] = &[
        ("领款人签章", 1.00),
        ("领款人签名", 1.00),
        ("领款人签字", 1.00),
        ("员工签字", 0.98),
        ("员工签名", 0.98),
        ("本人签字", 0.98),
        ("本人签名", 0.98),
        ("确认人签字", 0.96),
        ("确认人签名", 0.96),
        ("收款人签字", 0.95),
        ("收款人签章", 0.95),
        ("签字确认", 0.94),
        ("签名确认", 0.94),
        ("签字", 0.90),
        ("签名", 0.90),
        ("签章", 0.88),
        ("signhere", 0.92),
        ("signature", 0.90),
        ("signedby", 0.86),
    ];

    for &(kw, base_score) in POSITIVES {
        if s.contains(kw) {
            // Short concise header cells (e.g. exact "签字" or "领款人签章") score higher than long sentences
            let len_penalty = if s.chars().count() > 12 { 0.82 } else { 1.0 };
            return Some((base_score * len_penalty, kw));
        }
    }

    None
}

fn is_date_keyword(raw: &str) -> bool {
    let s = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    (s.contains("日期") || s == "date" || s.starts_with("date:") || s.starts_with("date："))
        && !s.contains("入职日期")
        && !s.contains("出生日期")
}

/// Compute a lightweight structural fingerprint from top OCR tokens and aspect ratio.
pub fn compute_template_fingerprint(text_boxes: &[TextBox], doc_w: u32, doc_h: u32) -> String {
    let aspect_bucket = if doc_h > 0 {
        ((doc_w as f32 / doc_h as f32) * 10.0).round() as i32
    } else {
        10
    };

    let mut top_tokens: Vec<String> = text_boxes
        .iter()
        .filter(|b| b.y < doc_h as f32 * 0.45)
        .map(|b| b.normalized_text())
        .filter(|t| {
            let len = t.chars().count();
            (2..=14).contains(&len)
                && !t
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '$')
        })
        .take(6)
        .collect();
    top_tokens.sort();
    top_tokens.dedup();

    // FNV-1a 64-bit hash (deterministic across runs & platforms)
    let mut hash: u64 = 0xcbf29ce484222325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    feed(&mut hash, &aspect_bucket.to_le_bytes());
    for tok in &top_tokens {
        feed(&mut hash, tok.as_bytes());
        feed(&mut hash, b"|");
    }
    format!("tpl-{aspect_bucket}-{hash:016x}")
}

/// Three-layer smart signature & date locator:
/// L1 OCR semantic anchors + L2 table/underline/whitespace geometry + L3 template memory.
pub fn locate_signature(
    img: &RgbaImage,
    text_boxes: &[TextBox],
    templates: &[TemplateMemory],
    opts: &LocateOptions,
) -> LocateResult {
    let doc_w = img.width().max(1) as f32;
    let doc_h = img.height().max(1) as f32;
    let grid = detect_table_grid(img);
    let fingerprint = compute_template_fingerprint(text_boxes, img.width(), img.height());
    let table_bottom_y = grid.table_bounds.map(|b| b.bottom());

    // Optional L1 enhancement: find row Y of configured user name for multi-row tables
    let user_row_y = opts.user_name.as_deref().and_then(|name| {
        let target = name.trim().to_lowercase();
        if target.is_empty() {
            return None;
        }
        text_boxes
            .iter()
            .find(|b| b.normalized_text().contains(&target))
            .map(|b| b.center().1)
    });

    let mut candidates: Vec<CandidateSlot> = Vec::new();

    // L1 + L2: Scan OCR anchors for signature headers/labels
    for tb in text_boxes {
        let Some((mut score, _kw)) = score_signature_keyword(&tb.text) else {
            continue;
        };
        let (ax, ay) = tb.center();
        // Slight preference for right-hand side of document where signature fields usually sit
        if ax > doc_w * 0.5 {
            score += 0.04;
        }

        // L2-A: Table cell strategy
        if let Some(header_cell) = find_enclosing_cell(&grid, ax, ay) {
            // 1) If user_name row was matched below header, check intersection cell first
            if let Some(ry) = user_row_y
                && ry > header_cell.bottom()
                && let Some(row_cell) = find_enclosing_cell(&grid, header_cell.center().0, ry)
                && cell_dark_ratio(img, row_cell) < 0.015
            {
                let (cx, cy) = row_cell.center();
                candidates.push(CandidateSlot {
                    label: tb.text.trim().to_string(),
                    rect: row_cell,
                    kind: CandidateKind::TableCell,
                    confidence: (score + 0.10).min(1.0),
                    suggested_scale_pct: compute_auto_fit_scale_pct(
                        row_cell,
                        doc_w,
                        opts.sig_aspect,
                    ),
                    center_x_ratio: (cx / doc_w).clamp(0.02, 0.98),
                    center_y_ratio: (cy / doc_h).clamp(0.02, 0.98),
                });
                continue;
            }

            // 2) Directly below header cell (standard Excel payslip column layout)
            let probe_below_y = header_cell.bottom() + 14.0;
            if probe_below_y < doc_h
                && let Some(below_cell) =
                    find_enclosing_cell(&grid, header_cell.center().0, probe_below_y)
                && cell_dark_ratio(img, below_cell) < 0.015
            {
                let (cx, cy) = below_cell.center();
                candidates.push(CandidateSlot {
                    label: tb.text.trim().to_string(),
                    rect: below_cell,
                    kind: CandidateKind::TableCell,
                    confidence: (score + 0.06).min(1.0),
                    suggested_scale_pct: compute_auto_fit_scale_pct(
                        below_cell,
                        doc_w,
                        opts.sig_aspect,
                    ),
                    center_x_ratio: (cx / doc_w).clamp(0.02, 0.98),
                    center_y_ratio: (cy / doc_h).clamp(0.02, 0.98),
                });
                continue;
            }

            // 3) Directly to the right of label cell (horizontal key-value table layout)
            let probe_right_x = header_cell.right() + 16.0;
            if probe_right_x < doc_w
                && let Some(right_cell) =
                    find_enclosing_cell(&grid, probe_right_x, header_cell.center().1)
                && cell_dark_ratio(img, right_cell) < 0.015
            {
                let (cx, cy) = right_cell.center();
                candidates.push(CandidateSlot {
                    label: tb.text.trim().to_string(),
                    rect: right_cell,
                    kind: CandidateKind::TableCell,
                    confidence: (score + 0.05).min(1.0),
                    suggested_scale_pct: compute_auto_fit_scale_pct(
                        right_cell,
                        doc_w,
                        opts.sig_aspect,
                    ),
                    center_x_ratio: (cx / doc_w).clamp(0.02, 0.98),
                    center_y_ratio: (cy / doc_h).clamp(0.02, 0.98),
                });
                continue;
            }
        }

        // L2-B: Non-table underline detection to the right of label (e.g. "签字：________")
        if let Some(line) = grid.h_lines.iter().find(|l| {
            l.start >= tb.x + tb.w - 8.0
                && l.start <= tb.x + tb.w + 60.0
                && (l.pos - (tb.y + tb.h)).abs() <= tb.h * 0.9
        }) {
            let ul_w = (line.end - line.start).max(80.0);
            let ul_h = (tb.h * 2.4).max(40.0);
            let rect = BoxRect::new(line.start, (line.pos - ul_h * 0.85).max(0.0), ul_w, ul_h);
            let (cx, cy) = rect.center();
            candidates.push(CandidateSlot {
                label: tb.text.trim().to_string(),
                rect,
                kind: CandidateKind::Underline,
                confidence: score * 0.92,
                suggested_scale_pct: compute_auto_fit_scale_pct(rect, doc_w, opts.sig_aspect),
                center_x_ratio: (cx / doc_w).clamp(0.02, 0.98),
                center_y_ratio: (cy / doc_h).clamp(0.02, 0.98),
            });
            continue;
        }

        // L2-C: Open whitespace immediately to the right of label
        let ws_w = (doc_w - (tb.x + tb.w + 8.0)).clamp(60.0, doc_w * 0.22);
        let ws_h = (tb.h * 2.4).max(36.0);
        let ws_rect = BoxRect::new(tb.x + tb.w + 8.0, (ay - ws_h * 0.5).max(0.0), ws_w, ws_h);
        if ws_rect.right() <= doc_w && cell_dark_ratio(img, ws_rect) < 0.02 {
            let (cx, cy) = ws_rect.center();
            candidates.push(CandidateSlot {
                label: tb.text.trim().to_string(),
                rect: ws_rect,
                kind: CandidateKind::Whitespace,
                confidence: score * 0.82,
                suggested_scale_pct: compute_auto_fit_scale_pct(ws_rect, doc_w, opts.sig_aspect),
                center_x_ratio: (cx / doc_w).clamp(0.02, 0.98),
                center_y_ratio: (cy / doc_h).clamp(0.02, 0.98),
            });
        }
    }

    // Pure geometry fallback: if OCR found nothing (or OCR disabled), check bottom-right empty cell of table
    if candidates.is_empty()
        && let Some(tb) = grid.table_bounds
    {
        let probe_x = (tb.right() - 24.0).max(tb.x + 8.0);
        let probe_y = (tb.bottom() - 20.0).max(tb.y + 8.0);
        if let Some(br_cell) = find_enclosing_cell(&grid, probe_x, probe_y)
            && cell_dark_ratio(img, br_cell) < 0.015
        {
            let (cx, cy) = br_cell.center();
            candidates.push(CandidateSlot {
                label: "表格右下空白格".to_string(),
                rect: br_cell,
                kind: CandidateKind::Fallback,
                confidence: 0.60,
                suggested_scale_pct: compute_auto_fit_scale_pct(br_cell, doc_w, opts.sig_aspect),
                center_x_ratio: (cx / doc_w).clamp(0.02, 0.98),
                center_y_ratio: (cy / doc_h).clamp(0.02, 0.98),
            });
        }
    }

    candidates.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));

    // L3: Check learned template memory
    let mut template_matched = false;
    let mut date_pos = locate_date_position(img, &grid, text_boxes, candidates.first());

    if let Some(tpl) = templates.iter().find(|t| t.fingerprint == fingerprint) {
        template_matched = true;
        // Keep exact table-cell centering if detected, otherwise apply learned template slot
        if candidates.is_empty() {
            let sw = doc_w * (tpl.sig_scale_pct / 100.0);
            let sh = sw * opts.sig_aspect.max(0.4);
            let cx = doc_w * tpl.sig_x_ratio;
            let cy = doc_h * tpl.sig_y_ratio;
            candidates.push(CandidateSlot {
                label: "已记忆模板位置".to_string(),
                rect: BoxRect::new(cx - sw * 0.5, cy - sh * 0.5, sw, sh),
                kind: CandidateKind::Template,
                confidence: 0.95,
                suggested_scale_pct: tpl.sig_scale_pct,
                center_x_ratio: tpl.sig_x_ratio,
                center_y_ratio: tpl.sig_y_ratio,
            });
        }
        date_pos = Some((tpl.date_x_ratio, tpl.date_y_ratio));
    }

    LocateResult {
        candidates,
        date_pos,
        template_matched,
        fingerprint,
        table_bottom_y,
    }
}

/// Find a clean date placement either near a "日期/Date" anchor or in whitespace below the table.
fn locate_date_position(
    img: &RgbaImage,
    grid: &TableGrid,
    text_boxes: &[TextBox],
    best_sig: Option<&CandidateSlot>,
) -> Option<(f32, f32)> {
    let doc_w = img.width().max(1) as f32;
    let doc_h = img.height().max(1) as f32;

    // 1. Explicit "日期 / Date" label
    for tb in text_boxes {
        if !is_date_keyword(&tb.text) {
            continue;
        }
        let (ax, ay) = tb.center();
        if let Some(hc) = find_enclosing_cell(grid, ax, ay) {
            if let Some(below) = find_enclosing_cell(grid, hc.center().0, hc.bottom() + 12.0)
                && cell_dark_ratio(img, below) < 0.015
            {
                let (cx, cy) = below.center();
                return Some((
                    (cx / doc_w).clamp(0.05, 0.95),
                    (cy / doc_h).clamp(0.05, 0.95),
                ));
            }
            if let Some(right) = find_enclosing_cell(grid, hc.right() + 14.0, hc.center().1)
                && cell_dark_ratio(img, right) < 0.015
            {
                let (cx, cy) = right.center();
                return Some((
                    (cx / doc_w).clamp(0.05, 0.95),
                    (cy / doc_h).clamp(0.05, 0.95),
                ));
            }
        }
        let cx = (tb.x + tb.w + doc_w * 0.07).min(doc_w * 0.92);
        return Some((cx / doc_w, (ay / doc_h).clamp(0.05, 0.95)));
    }

    // 2. Clean open whitespace below the table (e.g. Excel payslips without a dedicated Date column)
    let preferred_x = best_sig
        .map(|c| (c.center_x_ratio * doc_w).min(doc_w * 0.84))
        .unwrap_or(doc_w * 0.80);

    if let Some(tb) = grid.table_bounds {
        let space_below = doc_h - tb.bottom();
        if space_below >= 36.0 {
            // Try candidate Y bands below table, avoiding any OCR text boxes (like "制表:" or "备注:")
            let date_box_w = doc_w * 0.14;
            let date_box_h = 26.0;
            let candidate_ys = [
                tb.bottom() + space_below * 0.55,
                doc_h - 24.0,
                tb.bottom() + space_below * 0.78,
                tb.bottom() + 26.0,
            ];
            let candidate_xs = [preferred_x, doc_w * 0.79, doc_w * 0.86];

            for &cy in &candidate_ys {
                if cy - date_box_h * 0.5 < tb.bottom() + 6.0 || cy + date_box_h * 0.5 > doc_h - 4.0
                {
                    continue;
                }
                for &cx in &candidate_xs {
                    let probe = BoxRect::new(
                        cx - date_box_w * 0.5,
                        cy - date_box_h * 0.5,
                        date_box_w,
                        date_box_h,
                    );
                    let overlaps_ocr = text_boxes.iter().any(|t| t.rect().intersects(&probe));
                    if !overlaps_ocr && cell_dark_ratio(img, probe) < 0.015 {
                        return Some((
                            (cx / doc_w).clamp(0.08, 0.92),
                            (cy / doc_h).clamp(0.08, 0.96),
                        ));
                    }
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn locates_empty_cell_below_signature_header_and_ignores_light_gridlines() {
        let mut img = RgbaImage::from_pixel(600, 300, Rgba([255, 255, 255, 255]));
        // Draw faint Excel gridlines everywhere (#E0E0E0)
        for y in (0..300).step_by(25) {
            for x in 0..600 {
                img.put_pixel(x, y, Rgba([224, 224, 224, 255]));
            }
        }
        // Draw crisp black table: y=40, y=100, y=180; x=20, x=420, x=580
        for &y in &[40u32, 100, 180] {
            for x in 20..=580 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
        for &x in &[20u32, 420, 580] {
            for y in 40..=180 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }

        let boxes = vec![
            TextBox {
                text: "签字".into(),
                x: 485.0,
                y: 62.0,
                w: 32.0,
                h: 16.0,
                score: 0.99,
            },
            TextBox {
                text: "制表：".into(),
                x: 430.0,
                y: 205.0,
                w: 40.0,
                h: 16.0,
                score: 0.98,
            },
        ];

        let res = locate_signature(
            &img,
            &boxes,
            &[],
            &LocateOptions {
                sig_aspect: 0.58,
                user_name: None,
            },
        );

        assert!(!res.candidates.is_empty());
        let best = &res.candidates[0];
        assert_eq!(best.kind, CandidateKind::TableCell);
        // Should center inside [420..580, 100..180] -> center (500, 140)
        assert!((best.rect.center().0 - 500.0).abs() < 4.0);
        assert!((best.rect.center().1 - 140.0).abs() < 4.0);
        assert!(res.date_pos.is_some());
    }
}
