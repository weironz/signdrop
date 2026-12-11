use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InkPreset {
    pub name: &'static str,
    pub hex: &'static str,
    pub rgb: [u8; 3],
}

pub const INK_PRESETS: &[InkPreset] = &[
    InkPreset {
        name: "签字笔深黑",
        hex: "#121418",
        rgb: [0x12, 0x14, 0x18],
    },
    InkPreset {
        name: "纯碳素黑",
        hex: "#000000",
        rgb: [0x00, 0x00, 0x00],
    },
    InkPreset {
        name: "蓝黑钢笔",
        hex: "#16325C",
        rgb: [0x16, 0x32, 0x5C],
    },
    InkPreset {
        name: "圆珠笔蓝",
        hex: "#1D4ED8",
        rgb: [0x1D, 0x4E, 0xD8],
    },
];

pub fn parse_hex_rgb(hex: &str) -> [u8; 3] {
    let s = hex.trim().trim_start_matches('#');
    if s.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&s[0..2], 16),
            u8::from_str_radix(&s[2..4], 16),
            u8::from_str_radix(&s[4..6], 16),
        )
    {
        return [r, g, b];
    }
    [0x12, 0x14, 0x18]
}

pub fn rgb_to_hex(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoxRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl BoxRect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn from_edges(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0.0),
            h: (y1 - y0).max(0.0),
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    pub fn intersects(&self, other: &BoxRect) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignatureMeta {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub default_signature_id: Option<String>,
    pub ink_color_hex: String,
    pub sig_scale_pct: f32,
    pub sig_rotate_deg: f32,
    pub sig_opacity: f32,
    pub sig_x_ratio: f32,
    pub sig_y_ratio: f32,
    pub show_date: bool,
    pub date_size_pct: f32,
    pub date_x_ratio: f32,
    pub date_y_ratio: f32,
    pub user_name: Option<String>,
    pub auto_locate: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            default_signature_id: None,
            ink_color_hex: "#121418".to_string(),
            sig_scale_pct: 14.0,
            sig_rotate_deg: 0.0,
            sig_opacity: 0.96,
            sig_x_ratio: 0.85,
            sig_y_ratio: 0.78,
            show_date: true,
            date_size_pct: 2.2,
            date_x_ratio: 0.82,
            date_y_ratio: 0.92,
            user_name: None,
            auto_locate: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateMemory {
    pub fingerprint: String,
    pub title_keywords: Vec<String>,
    pub aspect_ratio: f32,
    pub sig_x_ratio: f32,
    pub sig_y_ratio: f32,
    pub sig_scale_pct: f32,
    pub date_x_ratio: f32,
    pub date_y_ratio: f32,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerTarget {
    Signature,
    Date,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragMode {
    Move,
    Resize,
    Rotate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitResult {
    pub target: LayerTarget,
    pub mode: DragMode,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacementSnapshot {
    pub sig_x_ratio: f32,
    pub sig_y_ratio: f32,
    pub sig_scale_pct: f32,
    pub sig_rotate_deg: f32,
    pub date_x_ratio: f32,
    pub date_y_ratio: f32,
    pub date_size_pct: f32,
}

#[derive(Debug, Clone)]
pub struct DocumentState {
    pub bg_width: u32,
    pub bg_height: u32,
    pub sig_width: u32,
    pub sig_height: u32,
    pub ink_rgb: [u8; 3],
    pub sig_scale_pct: f32,
    pub sig_rotate_deg: f32,
    pub sig_opacity: f32,
    pub sig_x_ratio: f32,
    pub sig_y_ratio: f32,
    pub show_date: bool,
    pub date_text: String,
    pub date_size_pct: f32,
    pub date_x_ratio: f32,
    pub date_y_ratio: f32,
    pub selected: Option<LayerTarget>,
    undo_stack: Vec<PlacementSnapshot>,
}

impl DocumentState {
    pub fn from_config(cfg: &AppConfig, date_text: String) -> Self {
        Self {
            bg_width: 0,
            bg_height: 0,
            sig_width: 484,
            sig_height: 285,
            ink_rgb: parse_hex_rgb(&cfg.ink_color_hex),
            sig_scale_pct: cfg.sig_scale_pct,
            sig_rotate_deg: cfg.sig_rotate_deg,
            sig_opacity: cfg.sig_opacity,
            sig_x_ratio: cfg.sig_x_ratio,
            sig_y_ratio: cfg.sig_y_ratio,
            show_date: cfg.show_date,
            date_text,
            date_size_pct: cfg.date_size_pct,
            date_x_ratio: cfg.date_x_ratio,
            date_y_ratio: cfg.date_y_ratio,
            selected: Some(LayerTarget::Signature),
            undo_stack: Vec::new(),
        }
    }

    pub fn sync_to_config(&self, cfg: &mut AppConfig) {
        cfg.ink_color_hex = rgb_to_hex(self.ink_rgb);
        cfg.sig_scale_pct = self.sig_scale_pct;
        cfg.sig_rotate_deg = self.sig_rotate_deg;
        cfg.sig_opacity = self.sig_opacity;
        cfg.sig_x_ratio = self.sig_x_ratio;
        cfg.sig_y_ratio = self.sig_y_ratio;
        cfg.show_date = self.show_date;
        cfg.date_size_pct = self.date_size_pct;
        cfg.date_x_ratio = self.date_x_ratio;
        cfg.date_y_ratio = self.date_y_ratio;
    }

    pub fn push_undo(&mut self) {
        let snap = PlacementSnapshot {
            sig_x_ratio: self.sig_x_ratio,
            sig_y_ratio: self.sig_y_ratio,
            sig_scale_pct: self.sig_scale_pct,
            sig_rotate_deg: self.sig_rotate_deg,
            date_x_ratio: self.date_x_ratio,
            date_y_ratio: self.date_y_ratio,
            date_size_pct: self.date_size_pct,
        };
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > 50 {
                self.undo_stack.remove(0);
            }
        }
    }

    pub fn undo(&mut self) -> bool {
        if let Some(snap) = self.undo_stack.pop() {
            self.sig_x_ratio = snap.sig_x_ratio;
            self.sig_y_ratio = snap.sig_y_ratio;
            self.sig_scale_pct = snap.sig_scale_pct;
            self.sig_rotate_deg = snap.sig_rotate_deg;
            self.date_x_ratio = snap.date_x_ratio;
            self.date_y_ratio = snap.date_y_ratio;
            self.date_size_pct = snap.date_size_pct;
            true
        } else {
            false
        }
    }

    pub fn sig_aspect(&self) -> f32 {
        if self.sig_width == 0 {
            0.6
        } else {
            self.sig_height as f32 / self.sig_width as f32
        }
    }

    /// Signature bounding box in original document image pixel coordinates.
    pub fn sig_box(&self) -> BoxRect {
        let w = self.bg_width.max(1) as f32;
        let h = self.bg_height.max(1) as f32;
        let sw = w * (self.sig_scale_pct / 100.0);
        let sh = sw * self.sig_aspect();
        let cx = w * self.sig_x_ratio;
        let cy = h * self.sig_y_ratio;
        BoxRect::new(cx - sw * 0.5, cy - sh * 0.5, sw, sh)
    }

    /// Estimated date bounding box in original document image pixel coordinates.
    pub fn date_box(&self, measured_w: Option<f32>) -> BoxRect {
        let w = self.bg_width.max(1) as f32;
        let h = self.bg_height.max(1) as f32;
        let font_size = (w * (self.date_size_pct / 100.0)).max(12.0);
        let tw = measured_w.unwrap_or_else(|| {
            let char_units: f32 = self
                .date_text
                .chars()
                .map(|c| if c.is_ascii() { 0.62 } else { 1.05 })
                .sum();
            (char_units * font_size).max(40.0)
        }) + 12.0;
        let th = font_size * 1.3;
        let cx = w * self.date_x_ratio;
        let cy = h * self.date_y_ratio;
        BoxRect::new(cx - tw * 0.5, cy - th * 0.5, tw, th)
    }

    pub fn date_font_size_px(&self) -> f32 {
        (self.bg_width.max(1) as f32 * (self.date_size_pct / 100.0)).max(12.0)
    }

    /// Axis-aligned bounding box of the rotated signature in document pixel coordinates.
    pub fn sig_rotated_box(&self) -> BoxRect {
        let sbox = self.sig_box();
        let rad = self.sig_rotate_deg.to_radians();
        let c = rad.cos().abs();
        let s = rad.sin().abs();
        let rw = (sbox.w * c + sbox.h * s).max(1.0);
        let rh = (sbox.w * s + sbox.h * c).max(1.0);
        let (cx, cy) = sbox.center();
        BoxRect::new(cx - rw * 0.5, cy - rh * 0.5, rw, rh)
    }

    /// Document pixel coordinates of the top-center circular rotation handle (`26px` screen offset above box).
    pub fn sig_rotate_handle_pos(&self, scale_factor: f32) -> (f32, f32) {
        let rbox = self.sig_rotated_box();
        let stem = 26.0 * scale_factor.max(0.5);
        (rbox.x + rbox.w * 0.5, rbox.y - stem)
    }

    /// Hit test in document image pixel coordinates. `scale_factor` is `doc_px / screen_px`.
    pub fn hit_test(
        &self,
        doc_x: f32,
        doc_y: f32,
        scale_factor: f32,
        measured_date_w: Option<f32>,
    ) -> Option<HitResult> {
        let rbox = self.sig_rotated_box();
        let handle_radius = 14.0 * scale_factor.max(0.5);

        // 1. Top-center rotation handle
        let (rx, ry) = self.sig_rotate_handle_pos(scale_factor);
        if ((doc_x - rx).powi(2) + (doc_y - ry).powi(2)).sqrt() <= handle_radius {
            return Some(HitResult {
                target: LayerTarget::Signature,
                mode: DragMode::Rotate,
            });
        }

        // 2. Bottom-right resize handle
        let hx = rbox.right();
        let hy = rbox.bottom();
        if ((doc_x - hx).powi(2) + (doc_y - hy).powi(2)).sqrt() <= handle_radius {
            return Some(HitResult {
                target: LayerTarget::Signature,
                mode: DragMode::Resize,
            });
        }

        // 3. Signature body move
        if rbox.contains(doc_x, doc_y) {
            return Some(HitResult {
                target: LayerTarget::Signature,
                mode: DragMode::Move,
            });
        }
        if self.show_date && !self.date_text.trim().is_empty() {
            let dbox = self.date_box(measured_date_w);
            if dbox.contains(doc_x, doc_y) {
                return Some(HitResult {
                    target: LayerTarget::Date,
                    mode: DragMode::Move,
                });
            }
        }
        None
    }

    pub fn nudge_selected(&mut self, dx_px: f32, dy_px: f32) -> bool {
        if self.bg_width == 0 || self.bg_height == 0 {
            return false;
        }
        let dx = dx_px / self.bg_width as f32;
        let dy = dy_px / self.bg_height as f32;
        match self.selected {
            Some(LayerTarget::Signature) => {
                self.sig_x_ratio = (self.sig_x_ratio + dx).clamp(0.02, 0.98);
                self.sig_y_ratio = (self.sig_y_ratio + dy).clamp(0.02, 0.98);
                true
            }
            Some(LayerTarget::Date) => {
                self.date_x_ratio = (self.date_x_ratio + dx).clamp(0.02, 0.98);
                self.date_y_ratio = (self.date_y_ratio + dy).clamp(0.02, 0.98);
                true
            }
            None => false,
        }
    }
}
