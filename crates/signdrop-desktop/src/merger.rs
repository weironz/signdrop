use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::{Bounds, Pixels, Point, RenderImage};
use image::RgbaImage;
use image::imageops::{rotate90, rotate180, rotate270};
use signdrop_core::{ImageCompression, MergeOptions, PdfPageSizeMode, natural_cmp};
use signdrop_platform::{MergeFileKind, MergePageEntry, MergePagePayload};

use crate::image_util::rgba_to_render_image;

pub const GRID_PAD: f32 = 20.0;
pub const GRID_GAP: f32 = 18.0;
pub const LIST_PAD: f32 = 16.0;
pub const LIST_GAP: f32 = 8.0;
pub const LIST_ROW_H: f32 = 62.0;
pub const CAPTION_H: f32 = 44.0;
pub const DRAG_THRESHOLD_PX: f32 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeGranularity {
    /// File inventory level (1 entry per source PDF/image file, showing page count).
    Files,
    /// Expanded single-page level (1 entry per individual page across all files).
    Pages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeViewLayout {
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeSortMode {
    NameAsc,
    NameDesc,
    ModifiedAsc,
    PdfFirst,
    Manual,
}

#[derive(Clone)]
pub struct MergePageCard {
    pub id: u64,
    pub entry: MergePageEntry,
    pub thumb_render: Option<Arc<RenderImage>>,
    pub rotation_deg: u16,
    pub signed: bool,
}

impl MergePageCard {
    pub fn effective_dims(&self) -> (f32, f32) {
        let (w, h) = (
            self.entry.page_width.max(1.0),
            self.entry.page_height.max(1.0),
        );
        if self.rotation_deg % 180 == 90 {
            (h, w)
        } else {
            (w, h)
        }
    }

    pub fn rebuild_rotated_thumb(&mut self) {
        let Some(ref raw) = self.entry.thumbnail_rgba else {
            self.thumb_render = None;
            return;
        };
        let rotated = match self.rotation_deg % 360 {
            90 => rotate90(raw),
            180 => rotate180(raw),
            270 => rotate270(raw),
            _ => raw.clone(),
        };
        self.thumb_render = Some(rgba_to_render_image(&rotated));
    }
}

/// Aggregated view of a source file in the "文件清单" (Files) level.
#[derive(Clone)]
pub struct FileGroupSummary {
    pub group_id: u64,
    pub group_key: String,
    pub file_name: String,
    pub file_stem: String,
    pub kind: MergeFileKind,
    pub page_count: usize,
    pub size_bytes: u64,
    pub cover_thumb: Option<Arc<RenderImage>>,
    pub cover_dims: (f32, f32),
    pub first_page_id: u64,
    pub any_rotated: bool,
    pub any_signed: bool,
    pub error: Option<String>,
}

/// Enlarged Lightbox preview state for inspecting a single page at high resolution.
#[derive(Clone)]
pub struct PageLightboxState {
    pub page_id: u64,
    pub zoom: f32,
    pub hi_res_render: Option<Arc<RenderImage>>,
    pub hi_res_dims: (f32, f32),
    pub loading: bool,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct CardSpring {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub scale: f32,
    pub v_scale: f32,
    pub lift: f32,
    pub v_lift: f32,
}

impl CardSpring {
    pub fn at(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            vx: 0.0,
            vy: 0.0,
            scale: 1.0,
            v_scale: 0.0,
            lift: 0.0,
            v_lift: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GridLayout {
    pub cols: usize,
    pub card_w: f32,
    pub card_h: f32,
    pub thumb_h: f32,
    pub pad: f32,
    pub gap: f32,
    pub content_h: f32,
    pub is_list: bool,
}

impl GridLayout {
    pub fn compute_for(
        viewport_w: f32,
        card_w: f32,
        count: usize,
        view_layout: MergeViewLayout,
    ) -> Self {
        match view_layout {
            MergeViewLayout::List => {
                let row_w = (viewport_w - 2.0 * LIST_PAD).max(320.0);
                let rows = count.max(1);
                let content_h = 2.0 * LIST_PAD
                    + rows as f32 * LIST_ROW_H
                    + (rows.saturating_sub(1)) as f32 * LIST_GAP;
                Self {
                    cols: 1,
                    card_w: row_w,
                    card_h: LIST_ROW_H,
                    thumb_h: LIST_ROW_H,
                    pad: LIST_PAD,
                    gap: LIST_GAP,
                    content_h,
                    is_list: true,
                }
            }
            MergeViewLayout::Grid => {
                let usable_w = (viewport_w - 2.0 * GRID_PAD).max(card_w);
                let cols = (((usable_w + GRID_GAP) / (card_w + GRID_GAP)).floor() as usize).max(1);
                let thumb_h = (card_w * 1.16).round();
                let card_h = thumb_h + CAPTION_H;
                let rows = if count == 0 { 1 } else { count.div_ceil(cols) };
                let content_h = 2.0 * GRID_PAD
                    + rows as f32 * card_h
                    + (rows.saturating_sub(1)) as f32 * GRID_GAP;
                Self {
                    cols,
                    card_w,
                    card_h,
                    thumb_h,
                    pad: GRID_PAD,
                    gap: GRID_GAP,
                    content_h,
                    is_list: false,
                }
            }
        }
    }

    pub fn slot_pos(&self, index: usize) -> (f32, f32) {
        let col = index % self.cols;
        let row = index / self.cols;
        let x = self.pad + col as f32 * (self.card_w + self.gap);
        let y = self.pad + row as f32 * (self.card_h + self.gap);
        (x, y)
    }

    pub fn hit_slot(&self, cx: f32, cy: f32, count: usize) -> Option<usize> {
        if count == 0 {
            return None;
        }
        let step_x = self.card_w + self.gap;
        let step_y = self.card_h + self.gap;
        let rel_y = (cy - self.pad).max(0.0);

        if self.is_list {
            let row = (rel_y / step_y).floor() as usize;
            return Some(row.min(count - 1));
        }

        let rel_x = (cx - self.pad).max(0.0);
        let col = ((rel_x / step_x).floor() as usize).min(self.cols - 1);
        let row = (rel_y / step_y).floor() as usize;

        let slot_cx = self.pad + col as f32 * step_x + self.card_w * 0.5;
        let slot_cy = self.pad + row as f32 * step_y + self.card_h * 0.5;
        if (cx - slot_cx).abs() > self.card_w * 0.62 || (cy - slot_cy).abs() > self.card_h * 0.62 {
            return None;
        }

        let idx = row * self.cols + col;
        Some(idx.min(count - 1))
    }
}

#[derive(Debug, Clone)]
pub enum GridDragState {
    Pending {
        card_key: u64,
        press_win_pos: Point<Pixels>,
        grab_offset_x: f32,
        grab_offset_y: f32,
    },
    Dragging {
        card_key: u64,
        grab_offset_x: f32,
        grab_offset_y: f32,
    },
    Settling {
        card_key: u64,
    },
}

pub struct PdfMergerState {
    pub items: Vec<MergePageCard>,
    pub next_item_id: u64,
    pub group_ids: HashMap<String, u64>,
    pub next_group_id: u64,

    pub granularity: MergeGranularity,
    pub view_layout: MergeViewLayout,
    pub selected_id: Option<u64>,
    pub selected_group_key: Option<String>,
    pub lightbox: Option<PageLightboxState>,
    pub lightbox_gen: u64,

    pub sort_mode: MergeSortMode,
    pub page_size: PdfPageSizeMode,
    pub compression: ImageCompression,
    pub recursive: bool,
    pub scanning: bool,
    pub merging: bool,
    pub last_source_dir: Option<PathBuf>,
    pub card_width: f32,
    pub grid_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub springs: HashMap<u64, CardSpring>,
    pub drag: Option<GridDragState>,
    pub last_frame: Option<Instant>,
    pub anim_scheduled: bool,
}

impl Default for PdfMergerState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            next_item_id: 1,
            group_ids: HashMap::new(),
            next_group_id: 100_000,
            granularity: MergeGranularity::Files,
            view_layout: MergeViewLayout::Grid,
            selected_id: None,
            selected_group_key: None,
            lightbox: None,
            lightbox_gen: 0,
            sort_mode: MergeSortMode::NameAsc,
            page_size: PdfPageSizeMode::FitA4Auto,
            compression: ImageCompression::Smart,
            recursive: false,
            scanning: false,
            merging: false,
            last_source_dir: None,
            card_width: 184.0,
            grid_bounds: Rc::new(Cell::new(None)),
            springs: HashMap::new(),
            drag: None,
            last_frame: None,
            anim_scheduled: false,
        }
    }
}

impl PdfMergerState {
    pub fn viewport_width(&self) -> f32 {
        self.grid_bounds
            .get()
            .map(|b| f32::from(b.size.width).max(320.0))
            .unwrap_or(820.0)
    }

    pub fn active_grid_count(&self) -> usize {
        match self.granularity {
            MergeGranularity::Files => self.file_groups().len(),
            MergeGranularity::Pages => self.items.len(),
        }
    }

    pub fn layout(&self) -> GridLayout {
        GridLayout::compute_for(
            self.viewport_width(),
            self.card_width,
            self.active_grid_count(),
            self.view_layout,
        )
    }

    /// Build ordered source file groups reflecting the current order of `items`.
    pub fn file_groups(&self) -> Vec<FileGroupSummary> {
        let mut order: Vec<String> = Vec::new();
        let mut by_key: HashMap<String, FileGroupSummary> = HashMap::new();

        for item in &self.items {
            let key = item.entry.source_group_key.clone();
            if let Some(grp) = by_key.get_mut(&key) {
                grp.page_count += 1;
                grp.any_rotated |= item.rotation_deg != 0;
                grp.any_signed |= item.signed;
                if grp.error.is_none() {
                    grp.error = item.entry.inspect_error.clone();
                }
            } else {
                let group_id = self.group_ids.get(&key).copied().unwrap_or(item.id);
                order.push(key.clone());
                by_key.insert(
                    key.clone(),
                    FileGroupSummary {
                        group_id,
                        group_key: key,
                        file_name: item.entry.file_name.clone(),
                        file_stem: item.entry.file_stem.clone(),
                        kind: item.entry.kind,
                        page_count: 1,
                        size_bytes: item.entry.size_bytes,
                        cover_thumb: item.thumb_render.clone(),
                        cover_dims: item.effective_dims(),
                        first_page_id: item.id,
                        any_rotated: item.rotation_deg != 0,
                        any_signed: item.signed,
                        error: item.entry.inspect_error.clone(),
                    },
                );
            }
        }

        order
            .into_iter()
            .filter_map(|k| by_key.remove(&k))
            .collect()
    }

    pub fn set_granularity(&mut self, gran: MergeGranularity) {
        if self.granularity != gran {
            self.granularity = gran;
            self.drag = None;
            self.springs.clear();
            self.ensure_springs_initialized();
        }
    }

    pub fn set_view_layout(&mut self, layout: MergeViewLayout) {
        if self.view_layout != layout {
            self.view_layout = layout;
            self.drag = None;
            self.springs.clear();
            self.ensure_springs_initialized();
        }
    }

    pub fn append_entries(&mut self, entries: Vec<MergePageEntry>) -> usize {
        let mut existing_keys: HashSet<(PathBuf, usize)> = self
            .items
            .iter()
            .filter_map(|it| it.entry.path.clone().map(|p| (p, it.entry.page_index)))
            .collect();

        let mut added = 0usize;
        for entry in entries {
            if let Some(ref p) = entry.path
                && !existing_keys.insert((p.clone(), entry.page_index))
            {
                continue;
            }
            if !self.group_ids.contains_key(&entry.source_group_key) {
                let gid = self.next_group_id;
                self.next_group_id += 1;
                self.group_ids.insert(entry.source_group_key.clone(), gid);
            }
            let thumb_render = entry.thumbnail_rgba.as_ref().map(rgba_to_render_image);
            let id = self.next_item_id;
            self.next_item_id += 1;
            self.items.push(MergePageCard {
                id,
                entry,
                thumb_render,
                rotation_deg: 0,
                signed: false,
            });
            added += 1;
        }

        if added > 0 && self.sort_mode != MergeSortMode::Manual {
            self.apply_sort(self.sort_mode);
        }
        self.ensure_springs_initialized();
        added
    }

    pub fn active_card_keys(&self) -> Vec<u64> {
        match self.granularity {
            MergeGranularity::Files => self.file_groups().into_iter().map(|g| g.group_id).collect(),
            MergeGranularity::Pages => self.items.iter().map(|i| i.id).collect(),
        }
    }

    pub fn ensure_springs_initialized(&mut self) {
        let keys = self.active_card_keys();
        let layout = GridLayout::compute_for(
            self.viewport_width(),
            self.card_width,
            keys.len(),
            self.view_layout,
        );
        let active_set: HashSet<u64> = keys.iter().copied().collect();
        self.springs.retain(|id, _| active_set.contains(id));

        for (idx, key) in keys.into_iter().enumerate() {
            let (tx, ty) = layout.slot_pos(idx);
            self.springs
                .entry(key)
                .or_insert_with(|| CardSpring::at(tx, ty));
        }
    }

    pub fn apply_sort(&mut self, mode: MergeSortMode) {
        self.sort_mode = mode;
        match mode {
            MergeSortMode::NameAsc => {
                self.items.sort_by(|a, b| {
                    natural_cmp(&a.entry.file_name, &b.entry.file_name)
                        .then_with(|| a.entry.page_index.cmp(&b.entry.page_index))
                });
            }
            MergeSortMode::NameDesc => {
                self.items.sort_by(|a, b| {
                    natural_cmp(&b.entry.file_name, &a.entry.file_name)
                        .then_with(|| a.entry.page_index.cmp(&b.entry.page_index))
                });
            }
            MergeSortMode::ModifiedAsc => {
                self.items.sort_by(|a, b| {
                    a.entry
                        .modified_unix_secs
                        .cmp(&b.entry.modified_unix_secs)
                        .then_with(|| natural_cmp(&a.entry.file_name, &b.entry.file_name))
                        .then_with(|| a.entry.page_index.cmp(&b.entry.page_index))
                });
            }
            MergeSortMode::PdfFirst => {
                self.items.sort_by(|a, b| {
                    let rank = |k: MergeFileKind| match k {
                        MergeFileKind::Pdf => 0u8,
                        MergeFileKind::Image => 1u8,
                    };
                    rank(a.entry.kind)
                        .cmp(&rank(b.entry.kind))
                        .then_with(|| natural_cmp(&a.entry.file_name, &b.entry.file_name))
                        .then_with(|| a.entry.page_index.cmp(&b.entry.page_index))
                });
            }
            MergeSortMode::Manual => {}
        }
        self.ensure_springs_initialized();
    }

    pub fn zoom_cards(&mut self, delta: f32) {
        self.card_width = (self.card_width + delta).clamp(136.0, 280.0);
        self.ensure_springs_initialized();
    }

    pub fn move_page_step(&mut self, id: u64, delta: isize) {
        if let Some(pos) = self.items.iter().position(|it| it.id == id) {
            let target = pos as isize + delta;
            if target >= 0 && (target as usize) < self.items.len() {
                self.items.swap(pos, target as usize);
                self.sort_mode = MergeSortMode::Manual;
            }
        }
    }

    pub fn move_file_group_indices(&mut self, from_idx: usize, to_idx: usize) {
        let groups = self.file_groups();
        if from_idx == to_idx || from_idx >= groups.len() || to_idx >= groups.len() {
            return;
        }
        let mut keys: Vec<String> = groups.into_iter().map(|g| g.group_key).collect();
        let moved_key = keys.remove(from_idx);
        keys.insert(to_idx, moved_key);

        // Rebuild `self.items` preserving exact internal page order inside each file group.
        let mut buckets: HashMap<String, Vec<MergePageCard>> = HashMap::new();
        for item in self.items.drain(..) {
            buckets
                .entry(item.entry.source_group_key.clone())
                .or_default()
                .push(item);
        }
        for k in keys {
            if let Some(pages) = buckets.remove(&k) {
                self.items.extend(pages);
            }
        }
        self.sort_mode = MergeSortMode::Manual;
    }

    pub fn rotate_file_group(&mut self, group_key: &str, delta_deg: i16) {
        for item in &mut self.items {
            if item.entry.source_group_key == group_key {
                let next =
                    (i32::from(item.rotation_deg) + i32::from(delta_deg)).rem_euclid(360) as u16;
                item.rotation_deg = next;
                item.rebuild_rotated_thumb();
            }
        }
    }

    pub fn delete_file_group(&mut self, group_key: &str) {
        self.items
            .retain(|it| it.entry.source_group_key != group_key);
        if let Some(gid) = self.group_ids.remove(group_key) {
            self.springs.remove(&gid);
        }
        if self.selected_group_key.as_deref() == Some(group_key) {
            self.selected_group_key = self.file_groups().first().map(|g| g.group_key.clone());
        }
        if let Some(sel) = self.selected_id
            && !self.items.iter().any(|it| it.id == sel)
        {
            self.selected_id = self.items.first().map(|it| it.id);
        }
        self.drag = None;
    }

    pub fn rotate_page_by_id(&mut self, id: u64, delta_deg: i16) {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == id) {
            let next = (i32::from(item.rotation_deg) + i32::from(delta_deg)).rem_euclid(360) as u16;
            item.rotation_deg = next;
            item.rebuild_rotated_thumb();
        }
    }

    pub fn delete_page_by_id(&mut self, id: u64) {
        if let Some(pos) = self.items.iter().position(|it| it.id == id) {
            self.items.remove(pos);
            self.springs.remove(&id);
            if self.selected_id == Some(id) {
                self.selected_id = self
                    .items
                    .get(pos.min(self.items.len().saturating_sub(1)))
                    .map(|it| it.id);
            }
            if self.lightbox.as_ref().is_some_and(|lb| lb.page_id == id) {
                self.lightbox = None;
            }
            if matches!(
                self.drag,
                Some(GridDragState::Pending { card_key, .. })
                    | Some(GridDragState::Dragging { card_key, .. })
                    | Some(GridDragState::Settling { card_key })
                if card_key == id
            ) {
                self.drag = None;
            }
        }
    }

    /// Update a queued page with freshly signed lossless PDF bytes (or signed image PNG) + refreshed thumbnail.
    pub fn apply_signed_update(
        &mut self,
        page_id: u64,
        signed_pdf_bytes: Option<Arc<Vec<u8>>>,
        signed_png_bytes: Option<Vec<u8>>,
        new_thumb: RgbaImage,
    ) -> bool {
        let Some(item) = self.items.iter_mut().find(|it| it.id == page_id) else {
            return false;
        };
        if let Some(pdf) = signed_pdf_bytes {
            item.entry.memory_pdf_bytes = Some(pdf);
        }
        if let Some(png) = signed_png_bytes {
            item.entry.size_bytes = png.len() as u64;
            item.entry.memory_bytes = Some(png);
            item.entry.path = None;
        }
        item.entry.thumbnail_rgba = Some(new_thumb);
        item.signed = true;
        item.rebuild_rotated_thumb();
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.group_ids.clear();
        self.springs.clear();
        self.selected_id = None;
        self.selected_group_key = None;
        self.lightbox = None;
        self.drag = None;
        self.last_source_dir = None;
    }

    pub fn begin_card_press(
        &mut self,
        card_key: u64,
        group_key: Option<String>,
        win_pos: Point<Pixels>,
    ) {
        match self.granularity {
            MergeGranularity::Files => {
                self.selected_group_key = group_key;
            }
            MergeGranularity::Pages => {
                self.selected_id = Some(card_key);
            }
        }
        self.ensure_springs_initialized();
        let Some(bounds) = self.grid_bounds.get() else {
            return;
        };
        let gx = f32::from(win_pos.x - bounds.origin.x);
        let gy = f32::from(win_pos.y - bounds.origin.y);
        let Some(sp) = self.springs.get(&card_key) else {
            return;
        };
        self.drag = Some(GridDragState::Pending {
            card_key,
            press_win_pos: win_pos,
            grab_offset_x: gx - sp.x,
            grab_offset_y: gy - sp.y,
        });
    }

    pub fn update_pointer_move(&mut self, win_pos: Point<Pixels>) -> bool {
        let Some(bounds) = self.grid_bounds.get() else {
            return false;
        };
        let gx = f32::from(win_pos.x - bounds.origin.x);
        let gy = f32::from(win_pos.y - bounds.origin.y);

        match self.drag.clone() {
            Some(GridDragState::Pending {
                card_key,
                press_win_pos,
                grab_offset_x,
                grab_offset_y,
            }) => {
                let dx = f32::from(win_pos.x - press_win_pos.x);
                let dy = f32::from(win_pos.y - press_win_pos.y);
                if dx * dx + dy * dy >= DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX {
                    self.drag = Some(GridDragState::Dragging {
                        card_key,
                        grab_offset_x,
                        grab_offset_y,
                    });
                    self.last_frame = Some(Instant::now());
                    return true;
                }
                false
            }
            Some(GridDragState::Dragging {
                card_key,
                grab_offset_x,
                grab_offset_y,
            }) => {
                let keys = self.active_card_keys();
                let layout = GridLayout::compute_for(
                    self.viewport_width(),
                    self.card_width,
                    keys.len(),
                    self.view_layout,
                );
                let raw_left = gx - grab_offset_x;
                let card_left = if layout.is_list {
                    // Gentle X rail resistance keeps vertical list drag smooth & focused
                    layout.pad + (raw_left - layout.pad).clamp(-28.0, 28.0) * 0.25
                } else {
                    raw_left
                };
                let card_top = gy - grab_offset_y;
                let center_x = card_left + layout.card_w * 0.5;
                let center_y = card_top + layout.card_h * 0.5;

                if let Some(sp) = self.springs.get_mut(&card_key) {
                    sp.x = card_left;
                    sp.y = card_top;
                    sp.vx = 0.0;
                    sp.vy = 0.0;
                }

                if let Some(target_idx) = layout.hit_slot(center_x, center_y, keys.len())
                    && let Some(cur_idx) = keys.iter().position(|&k| k == card_key)
                    && target_idx != cur_idx
                {
                    match self.granularity {
                        MergeGranularity::Files => {
                            self.move_file_group_indices(cur_idx, target_idx);
                        }
                        MergeGranularity::Pages => {
                            let card = self.items.remove(cur_idx);
                            self.items.insert(target_idx, card);
                            self.sort_mode = MergeSortMode::Manual;
                        }
                    }
                }

                true
            }
            _ => false,
        }
    }

    pub fn finish_pointer_release(&mut self) -> bool {
        match self.drag.take() {
            Some(GridDragState::Dragging { card_key, .. }) => {
                self.drag = Some(GridDragState::Settling { card_key });
                self.last_frame = Some(Instant::now());
                true
            }
            Some(GridDragState::Pending { .. }) => false,
            other => {
                self.drag = other;
                false
            }
        }
    }

    pub fn active_drag_key(&self) -> Option<u64> {
        match self.drag {
            Some(GridDragState::Dragging { card_key, .. }) => Some(card_key),
            _ => None,
        }
    }

    pub fn elevated_card_key(&self) -> Option<u64> {
        match self.drag {
            Some(GridDragState::Dragging { card_key, .. })
            | Some(GridDragState::Settling { card_key }) => Some(card_key),
            _ => None,
        }
    }

    pub fn step_physics(&mut self, now: Instant) -> bool {
        self.ensure_springs_initialized();
        let dt = self
            .last_frame
            .map(|prev| now.duration_since(prev).as_secs_f32().clamp(0.001, 0.032))
            .unwrap_or(1.0 / 60.0);
        self.last_frame = Some(now);

        let keys = self.active_card_keys();
        let layout = GridLayout::compute_for(
            self.viewport_width(),
            self.card_width,
            keys.len(),
            self.view_layout,
        );
        let dragging_key = self.active_drag_key();

        let pos_k = 440.0f32;
        let pos_c = 41.0f32;
        let lift_k = 520.0f32;
        let lift_c = 44.0f32;

        let mut any_moving = dragging_key.is_some();

        for (idx, key) in keys.into_iter().enumerate() {
            let (tx, ty) = layout.slot_pos(idx);
            let is_dragged = dragging_key == Some(key);
            let target_scale = if is_dragged {
                if layout.is_list { 1.015 } else { 1.05 }
            } else {
                1.0
            };
            let target_lift = if is_dragged { 1.0 } else { 0.0 };

            let sp = self
                .springs
                .entry(key)
                .or_insert_with(|| CardSpring::at(tx, ty));

            if !is_dragged {
                let ax = (tx - sp.x) * pos_k - sp.vx * pos_c;
                let ay = (ty - sp.y) * pos_k - sp.vy * pos_c;
                sp.vx += ax * dt;
                sp.vy += ay * dt;
                sp.x += sp.vx * dt;
                sp.y += sp.vy * dt;

                if (tx - sp.x).abs() < 0.35
                    && (ty - sp.y).abs() < 0.35
                    && sp.vx.abs() < 2.5
                    && sp.vy.abs() < 2.5
                {
                    sp.x = tx;
                    sp.y = ty;
                    sp.vx = 0.0;
                    sp.vy = 0.0;
                } else {
                    any_moving = true;
                }
            }

            let a_sc = (target_scale - sp.scale) * lift_k - sp.v_scale * lift_c;
            sp.v_scale += a_sc * dt;
            sp.scale += sp.v_scale * dt;
            if (target_scale - sp.scale).abs() < 0.001 && sp.v_scale.abs() < 0.01 {
                sp.scale = target_scale;
                sp.v_scale = 0.0;
            } else {
                any_moving = true;
            }

            let a_lf = (target_lift - sp.lift) * lift_k - sp.v_lift * lift_c;
            sp.v_lift += a_lf * dt;
            sp.lift = (sp.lift + sp.v_lift * dt).clamp(0.0, 1.15);
            if (target_lift - sp.lift).abs() < 0.005 && sp.v_lift.abs() < 0.02 {
                sp.lift = target_lift;
                sp.v_lift = 0.0;
            } else {
                any_moving = true;
            }
        }

        if !any_moving {
            if matches!(self.drag, Some(GridDragState::Settling { .. })) {
                self.drag = None;
            }
            self.last_frame = None;
        }
        any_moving
    }

    pub fn total_pages(&self) -> usize {
        self.items.len()
    }

    pub fn unique_source_counts(&self) -> (usize, usize) {
        let mut pdfs: HashSet<String> = HashSet::new();
        let mut images = 0usize;
        for it in &self.items {
            match it.entry.kind {
                MergeFileKind::Pdf => {
                    pdfs.insert(it.entry.source_group_key.clone());
                }
                MergeFileKind::Image => images += 1,
            }
        }
        (pdfs.len(), images)
    }

    pub fn options(&self) -> MergeOptions {
        MergeOptions {
            page_size: self.page_size,
            compression: self.compression,
        }
    }

    pub fn build_payloads(&self) -> Vec<MergePagePayload> {
        self.items
            .iter()
            .filter_map(|it| {
                if let Some(ref mem_pdf) = it.entry.memory_pdf_bytes {
                    return Some(MergePagePayload::MemoryPdfPage {
                        name: it.entry.file_name.clone(),
                        bytes: mem_pdf.clone(),
                        page_index: it.entry.page_index,
                        rotation_deg: it.rotation_deg,
                    });
                }
                if let Some(ref path) = it.entry.path {
                    match it.entry.kind {
                        MergeFileKind::Pdf => Some(MergePagePayload::DiskPdfPage {
                            path: path.clone(),
                            name: it.entry.file_name.clone(),
                            page_index: it.entry.page_index,
                            rotation_deg: it.rotation_deg,
                        }),
                        MergeFileKind::Image => Some(MergePagePayload::DiskImage {
                            path: path.clone(),
                            name: it.entry.file_name.clone(),
                            rotation_deg: it.rotation_deg,
                        }),
                    }
                } else {
                    it.entry
                        .memory_bytes
                        .as_ref()
                        .map(|bytes| MergePagePayload::MemoryImage {
                            name: it.entry.file_name.clone(),
                            bytes: bytes.clone(),
                            rotation_deg: it.rotation_deg,
                        })
                }
            })
            .collect()
    }

    pub fn default_export_name(&self) -> String {
        if let Some(ref dir) = self.last_source_dir
            && let Some(name) = dir.file_name().and_then(|s| s.to_str())
            && !name.trim().is_empty()
        {
            return format!("{name}_合并.pdf");
        }
        format!(
            "SignDrop_合并_{}.pdf",
            signdrop_platform::today_date_string()
        )
    }
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}
