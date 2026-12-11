use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;
use signdrop_core::{BoxRect, CandidateSlot, DocumentState, LayerTarget};

use crate::image_util::rgb_to_gpui;

/// Live screen-to-document coordinate transform captured during `canvas` prepaint.
#[derive(Debug, Clone, Copy)]
pub struct CanvasMetrics {
    pub doc_bounds: Bounds<Pixels>,
    pub doc_w: f32,
    pub doc_h: f32,
}

impl CanvasMetrics {
    /// Map window-space pointer coordinates into original document image pixels.
    pub fn to_doc_coords(self, pos: Point<Pixels>) -> (f32, f32, f32) {
        let bw: f32 = self.doc_bounds.size.width.into();
        let bh: f32 = self.doc_bounds.size.height.into();
        let ox: f32 = self.doc_bounds.origin.x.into();
        let oy: f32 = self.doc_bounds.origin.y.into();
        let px_x: f32 = pos.x.into();
        let px_y: f32 = pos.y.into();

        let sx = self.doc_w / bw.max(1.0);
        let sy = self.doc_h / bh.max(1.0);
        ((px_x - ox) * sx, (px_y - oy) * sy, sx)
    }

    pub fn doc_rect_to_screen(&self, rect: BoxRect) -> Bounds<Pixels> {
        let bw: f32 = self.doc_bounds.size.width.into();
        let bh: f32 = self.doc_bounds.size.height.into();
        let ox: f32 = self.doc_bounds.origin.x.into();
        let oy: f32 = self.doc_bounds.origin.y.into();
        let sx = bw / self.doc_w.max(1.0);
        let sy = bh / self.doc_h.max(1.0);

        Bounds::new(
            point(px(ox + rect.x * sx), px(oy + rect.y * sy)),
            size(px(rect.w * sx), px(rect.h * sy)),
        )
    }
}

pub type SharedCanvasMetrics = Rc<Cell<Option<CanvasMetrics>>>;

pub struct StageRenderData {
    pub bg_render: Arc<RenderImage>,
    pub sig_render: Option<Arc<RenderImage>>,
    pub sig_rotated_size: (u32, u32),
    pub state: DocumentState,
    pub measured_date_w: Option<f32>,
    pub active_candidate: Option<CandidateSlot>,
    pub show_locate_highlight: bool,
    pub metrics: SharedCanvasMetrics,
}

/// Build the GPU-accelerated interactive document & signature canvas element.
pub fn build_stage_canvas(data: StageRenderData) -> impl IntoElement {
    let data = Rc::new(data);
    let data_prepaint = data.clone();
    let data_paint = data;

    canvas(
        move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
            let avail_w: f32 = bounds.size.width.into();
            let avail_h: f32 = bounds.size.height.into();
            let pad = 28.0f32;
            let max_w = (avail_w - pad * 2.0).max(64.0);
            let max_h = (avail_h - pad * 2.0).max(64.0);

            let doc_w = data_prepaint.state.bg_width.max(1) as f32;
            let doc_h = data_prepaint.state.bg_height.max(1) as f32;

            let scale = (max_w / doc_w).min(max_h / doc_h).min(1.5);
            let disp_w = (doc_w * scale).max(1.0);
            let disp_h = (doc_h * scale).max(1.0);

            let bx: f32 = bounds.origin.x.into();
            let by: f32 = bounds.origin.y.into();
            let ox = bx + (avail_w - disp_w) * 0.5;
            let oy = by + (avail_h - disp_h) * 0.5;

            let doc_bounds = Bounds::new(point(px(ox), px(oy)), size(px(disp_w), px(disp_h)));
            let metrics = CanvasMetrics {
                doc_bounds,
                doc_w,
                doc_h,
            };
            data_prepaint.metrics.set(Some(metrics));
            metrics
        },
        move |_bounds: Bounds<Pixels>,
              metrics: CanvasMetrics,
              window: &mut Window,
              cx: &mut App| {
            let doc_bounds = metrics.doc_bounds;
            let bw: f32 = doc_bounds.size.width.into();
            let scale = bw / metrics.doc_w.max(1.0);

            // 1. Subtle paper drop shadow & white sheet backdrop
            let shadow_bounds = Bounds::new(
                point(doc_bounds.origin.x + px(0.0), doc_bounds.origin.y + px(4.0)),
                doc_bounds.size,
            );
            window.paint_quad(PaintQuad {
                bounds: shadow_bounds,
                corner_radii: Corners::all(px(6.0)),
                background: hsla(220.0 / 360.0, 0.35, 0.12, 0.12).into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
            window.paint_quad(PaintQuad {
                bounds: doc_bounds,
                corner_radii: Corners::all(px(4.0)),
                background: rgb(0xffffff).into(),
                border_widths: Edges::all(px(1.0)),
                border_color: rgb(0xdbe3ee).into(),
                border_style: BorderStyle::Solid,
            });

            // 2. Document background image
            let _ = window.paint_image(
                doc_bounds,
                doc_bounds,
                Corners::all(px(4.0)),
                data_paint.bg_render.clone(),
                0,
                false,
            );

            // 3. Smart-located target cell highlight (subtle emerald frame)
            if data_paint.show_locate_highlight
                && let Some(cand) = &data_paint.active_candidate
            {
                let cell_bounds = metrics.doc_rect_to_screen(cand.rect);
                window.paint_quad(PaintQuad {
                    bounds: cell_bounds,
                    corner_radii: Corners::all(px(2.0)),
                    background: hsla(142.0 / 360.0, 0.72, 0.42, 0.08).into(),
                    border_widths: Edges::all(px(1.5)),
                    border_color: hsla(142.0 / 360.0, 0.72, 0.38, 0.85),
                    border_style: BorderStyle::Dashed,
                });
            }

            // 4. Cached tinted + rotated signature overlay
            if let Some(sig_img) = &data_paint.sig_render {
                let sbox = data_paint.state.sig_box();
                let (rot_w, rot_h) = data_paint.sig_rotated_size;
                let raw_w = data_paint.state.sig_width.max(1) as f32;
                let raw_h = data_paint.state.sig_height.max(1) as f32;
                // Expand drawn bounds proportionally to rotation canvas expansion so strokes never shrink
                let expand_x = rot_w as f32 / raw_w;
                let expand_y = rot_h as f32 / raw_h;
                let draw_w = sbox.w * expand_x;
                let draw_h = sbox.h * expand_y;
                let (cx_doc, cy_doc) = sbox.center();
                let draw_rect =
                    BoxRect::new(cx_doc - draw_w * 0.5, cy_doc - draw_h * 0.5, draw_w, draw_h);
                let draw_bounds = metrics.doc_rect_to_screen(draw_rect);
                let _ = window.paint_image(
                    draw_bounds,
                    draw_bounds,
                    Corners::default(),
                    sig_img.clone(),
                    0,
                    false,
                );

                // Selection box, top-center rotation handle, and bottom-right resize handle
                if data_paint.state.selected == Some(LayerTarget::Signature) {
                    let sel_bounds = metrics.doc_rect_to_screen(draw_rect);
                    window.paint_quad(PaintQuad {
                        bounds: sel_bounds,
                        corner_radii: Corners::all(px(2.0)),
                        background: transparent_black().into(),
                        border_widths: Edges::all(px(1.5)),
                        border_color: rgb(0x2563eb).into(),
                        border_style: BorderStyle::Dashed,
                    });

                    // Top-center stem + circular free-rotation handle (360° drag)
                    let top_cx = sel_bounds.origin.x + sel_bounds.size.width * 0.5;
                    let stem_h = px(26.0);
                    let stem_bounds = Bounds::new(
                        point(top_cx - px(0.75), sel_bounds.origin.y - stem_h),
                        size(px(1.5), stem_h),
                    );
                    window.paint_quad(PaintQuad {
                        bounds: stem_bounds,
                        corner_radii: Corners::default(),
                        background: rgb(0x2563eb).into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });

                    let rr = 7.0f32;
                    let rot_bounds = Bounds::new(
                        point(top_cx - px(rr), sel_bounds.origin.y - stem_h - px(rr)),
                        size(px(rr * 2.0), px(rr * 2.0)),
                    );
                    window.paint_quad(PaintQuad {
                        bounds: rot_bounds,
                        corner_radii: Corners::all(px(rr)),
                        background: rgb(0xffffff).into(),
                        border_widths: Edges::all(px(2.5)),
                        border_color: rgb(0x2563eb).into(),
                        border_style: BorderStyle::Solid,
                    });

                    // Live degree badge next to rotation handle when rotated
                    if data_paint.state.sig_rotate_deg.abs() >= 0.5 {
                        let deg_label: SharedString =
                            format!("{:.0}°", data_paint.state.sig_rotate_deg).into();
                        let run = TextRun {
                            len: deg_label.len(),
                            font: window.text_style().font(),
                            color: rgb(0x1d4ed8).into(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let shaped =
                            window
                                .text_system()
                                .shape_line(deg_label, px(11.0), &[run], None);
                        let _ = shaped.paint(
                            point(top_cx + px(12.0), sel_bounds.origin.y - stem_h - px(7.0)),
                            px(14.0),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }

                    // Bottom-right circular resize handle
                    let r = 6.0f32;
                    let hx = sel_bounds.origin.x + sel_bounds.size.width;
                    let hy = sel_bounds.origin.y + sel_bounds.size.height;
                    let handle_bounds = Bounds::new(
                        point(hx - px(r), hy - px(r)),
                        size(px(r * 2.0), px(r * 2.0)),
                    );
                    window.paint_quad(PaintQuad {
                        bounds: handle_bounds,
                        corner_radii: Corners::all(px(r)),
                        background: rgb(0x2563eb).into(),
                        border_widths: Edges::all(px(2.0)),
                        border_color: rgb(0xffffff).into(),
                        border_style: BorderStyle::Solid,
                    });
                }
            }

            // 5. Date / remark text overlay
            if data_paint.state.show_date && !data_paint.state.date_text.trim().is_empty() {
                let dbox = data_paint.state.date_box(data_paint.measured_date_w);
                let screen_dbox = metrics.doc_rect_to_screen(dbox);
                let font_size_screen = (data_paint.state.date_font_size_px() * scale).max(9.0);
                let text_color: Hsla = rgb_to_gpui(
                    data_paint.state.ink_rgb,
                    (data_paint.state.sig_opacity * 0.92).clamp(0.0, 1.0),
                )
                .into();

                let text: SharedString = data_paint.state.date_text.clone().into();
                let run = TextRun {
                    len: text.len(),
                    font: window.text_style().font(),
                    color: text_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped =
                    window
                        .text_system()
                        .shape_line(text, px(font_size_screen), &[run], None);
                let text_origin = point(
                    screen_dbox.origin.x + (screen_dbox.size.width - shaped.width) * 0.5,
                    screen_dbox.origin.y
                        + (screen_dbox.size.height - px(font_size_screen * 1.15)) * 0.5,
                );
                let _ = shaped.paint(
                    text_origin,
                    px(font_size_screen * 1.15),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );

                if data_paint.state.selected == Some(LayerTarget::Date) {
                    window.paint_quad(PaintQuad {
                        bounds: screen_dbox,
                        corner_radii: Corners::all(px(2.0)),
                        background: transparent_black().into(),
                        border_widths: Edges::all(px(1.5)),
                        border_color: rgb(0x2563eb).into(),
                        border_style: BorderStyle::Dashed,
                    });
                }
            }
        },
    )
    .size_full()
}
