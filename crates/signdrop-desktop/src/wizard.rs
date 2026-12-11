use std::sync::Arc;

use gpui_kit::{
    component::{
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        slider::{Slider, SliderEvent, SliderState},
        switch::Switch,
    },
    *,
};
use image::RgbaImage;
use signdrop_core::{ExtractOptions, extract_signature};

use crate::image_util::rgba_to_render_image;

/// Paint a crisp light checkerboard pattern (for transparent PNG preview boxes).
pub fn checkerboard_backdrop() -> impl IntoElement {
    canvas(
        |bounds, _, _| bounds,
        |bounds, _, window, _| {
            let tile = 10.0f32;
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();

            window.paint_quad(PaintQuad {
                bounds,
                corner_radii: Corners::all(px(6.0)),
                background: rgb(0xffffff).into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });

            let cols = (w / tile).ceil() as usize;
            let rows = (h / tile).ceil() as usize;
            for r in 0..rows {
                for c in 0..cols {
                    if (r + c) % 2 == 1 {
                        let x = ox + c as f32 * tile;
                        let y = oy + r as f32 * tile;
                        let tw = (ox + w - x).min(tile);
                        let th = (oy + h - y).min(tile);
                        if tw > 0.0 && th > 0.0 {
                            window.paint_quad(PaintQuad {
                                bounds: Bounds::new(point(px(x), px(y)), size(px(tw), px(th))),
                                corner_radii: Corners::default(),
                                background: rgb(0xe5e7eb).into(),
                                border_widths: Edges::default(),
                                border_color: transparent_black(),
                                border_style: BorderStyle::Solid,
                            });
                        }
                    }
                }
            }
        },
    )
    .size_full()
}

pub enum WizardAction {
    Cancel,
    Save { name: String, image: RgbaImage },
}

type WizardCallback = Arc<dyn Fn(WizardAction, &mut Window, &mut App) + 'static>;

pub struct ExtractionWizard {
    raw_photo: RgbaImage,
    orig_render: Arc<RenderImage>,
    extracted_raw: Option<RgbaImage>,
    extracted_render: Option<Arc<RenderImage>>,
    error_msg: Option<String>,

    crop_left: f32,
    crop_right: f32,
    crop_top: f32,
    crop_bottom: f32,
    black_point: f32,
    white_point: f32,
    upscale_2x: bool,

    name_input: Entity<InputState>,
    crop_x_slider: Entity<SliderState>,
    crop_y_slider: Entity<SliderState>,
    black_slider: Entity<SliderState>,
    white_slider: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
    on_finish: WizardCallback,
}

impl ExtractionWizard {
    pub fn new(
        photo: RgbaImage,
        default_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_finish: impl Fn(WizardAction, &mut Window, &mut App) + 'static,
    ) -> Self {
        let orig_render = rgba_to_render_image(&photo);

        let name_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx);
            st.set_value(default_name, window, cx);
            st
        });
        let crop_x_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(38.0)
                .step(1.0)
                .default_value(0.0)
        });
        let crop_y_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(38.0)
                .step(1.0)
                .default_value(0.0)
        });
        let black_slider = cx.new(|_| {
            SliderState::new()
                .min(0.18)
                .max(0.68)
                .step(0.02)
                .default_value(0.42)
        });
        let white_slider = cx.new(|_| {
            SliderState::new()
                .min(0.68)
                .max(0.96)
                .step(0.02)
                .default_value(0.86)
        });

        let mut subs = Vec::new();
        subs.push(
            cx.subscribe(&crop_x_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(v) = ev {
                    let pct = v.start() / 100.0;
                    this.crop_left = pct;
                    this.crop_right = pct;
                    this.recompute();
                    cx.notify();
                }
            }),
        );
        subs.push(
            cx.subscribe(&crop_y_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(v) = ev {
                    let pct = v.start() / 100.0;
                    this.crop_top = pct;
                    this.crop_bottom = pct;
                    this.recompute();
                    cx.notify();
                }
            }),
        );
        subs.push(
            cx.subscribe(&black_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(v) = ev {
                    this.black_point = v.start();
                    this.recompute();
                    cx.notify();
                }
            }),
        );
        subs.push(
            cx.subscribe(&white_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(v) = ev {
                    this.white_point = v.start();
                    this.recompute();
                    cx.notify();
                }
            }),
        );

        let mut wizard = Self {
            raw_photo: photo,
            orig_render,
            extracted_raw: None,
            extracted_render: None,
            error_msg: None,
            crop_left: 0.0,
            crop_right: 0.0,
            crop_top: 0.0,
            crop_bottom: 0.0,
            black_point: 0.42,
            white_point: 0.86,
            upscale_2x: true,
            name_input,
            crop_x_slider,
            crop_y_slider,
            black_slider,
            white_slider,
            _subscriptions: subs,
            on_finish: Arc::new(on_finish),
        };
        wizard.recompute();
        wizard
    }

    fn recompute(&mut self) {
        let roi = if self.crop_left > 0.0
            || self.crop_right > 0.0
            || self.crop_top > 0.0
            || self.crop_bottom > 0.0
        {
            Some([
                self.crop_left,
                self.crop_top,
                (1.0 - self.crop_right).max(self.crop_left + 0.1),
                (1.0 - self.crop_bottom).max(self.crop_top + 0.1),
            ])
        } else {
            None
        };

        let opts = ExtractOptions {
            roi,
            upscale: if self.upscale_2x { 2 } else { 1 },
            black_point: self.black_point,
            white_point: self.white_point.max(self.black_point + 0.08),
            ..Default::default()
        };

        match extract_signature(&self.raw_photo, &opts) {
            Ok(img) => {
                self.extracted_render = Some(rgba_to_render_image(&img));
                self.extracted_raw = Some(img);
                self.error_msg = None;
            }
            Err(e) => {
                self.extracted_render = None;
                self.extracted_raw = None;
                self.error_msg = Some(format!("未检测到有效笔迹：{e}"));
            }
        }
    }

    fn apply_center_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.crop_left = 0.22;
        self.crop_right = 0.22;
        self.crop_top = 0.24;
        self.crop_bottom = 0.24;
        self.crop_x_slider
            .update(cx, |s, cx| s.set_value(22.0, window, cx));
        self.crop_y_slider
            .update(cx, |s, cx| s.set_value(24.0, window, cx));
        self.recompute();
        cx.notify();
    }

    fn reset_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.crop_left = 0.0;
        self.crop_right = 0.0;
        self.crop_top = 0.0;
        self.crop_bottom = 0.0;
        self.crop_x_slider
            .update(cx, |s, cx| s.set_value(0.0, window, cx));
        self.crop_y_slider
            .update(cx, |s, cx| s.set_value(0.0, window, cx));
        self.recompute();
        cx.notify();
    }

    fn render_slider_row(
        label: &'static str,
        value: String,
        slider: &Entity<SliderState>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_xs()
                    .child(div().text_color(rgb(0x64748b)).child(label))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x0f172a))
                            .child(value),
                    ),
            )
            .child(Slider::new(slider))
    }
}

impl Render for ExtractionWizard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on_finish_cancel = self.on_finish.clone();
        let on_finish_save = self.on_finish.clone();

        let (out_dims, preview_el) =
            if let (Some(raw), Some(ren)) = (&self.extracted_raw, &self.extracted_render) {
                (
                    format!("{}×{} 透明 PNG", raw.width(), raw.height()),
                    img(ren.clone())
                        .max_w_full()
                        .max_h(px(170.0))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element(),
                )
            } else {
                (
                    "抠图失败".to_string(),
                    div()
                        .text_sm()
                        .text_color(rgb(0xdc2626))
                        .child(
                            self.error_msg
                                .clone()
                                .unwrap_or_else(|| "请调整裁剪或去底阈值".into()),
                        )
                        .into_any_element(),
                )
            };

        let crop_l = self.crop_left;
        let crop_r = self.crop_right;
        let crop_t = self.crop_top;
        let crop_b = self.crop_bottom;
        let orig_img = self.orig_render.clone();
        let (ow, oh) = self.raw_photo.dimensions();

        // Original photo canvas with red dashed crop ROI preview
        let orig_canvas = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, _| {
                let bw: f32 = bounds.size.width.into();
                let bh: f32 = bounds.size.height.into();
                let scale = (bw / ow.max(1) as f32).min(bh / oh.max(1) as f32);
                let dw = ow as f32 * scale;
                let dh = oh as f32 * scale;
                let ox: f32 = f32::from(bounds.origin.x) + (bw - dw) * 0.5;
                let oy: f32 = f32::from(bounds.origin.y) + (bh - dh) * 0.5;
                let img_bounds = Bounds::new(point(px(ox), px(oy)), size(px(dw), px(dh)));

                let _ = window.paint_image(
                    img_bounds,
                    img_bounds,
                    Corners::all(px(4.0)),
                    orig_img.clone(),
                    0,
                    false,
                );

                if crop_l > 0.0 || crop_r > 0.0 || crop_t > 0.0 || crop_b > 0.0 {
                    let rx = ox + dw * crop_l;
                    let ry = oy + dh * crop_t;
                    let rw = (dw * (1.0 - crop_l - crop_r)).max(8.0);
                    let rh = (dh * (1.0 - crop_t - crop_b)).max(8.0);
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(point(px(rx), px(ry)), size(px(rw), px(rh))),
                        corner_radii: Corners::default(),
                        background: transparent_black().into(),
                        border_widths: Edges::all(px(2.0)),
                        border_color: rgb(0xef4444).into(),
                        border_style: BorderStyle::Dashed,
                    });
                }
            },
        )
        .size_full();

        div()
            .id("wizard-backdrop")
            .absolute()
            .inset_0()
            .bg(hsla(222.0 / 360.0, 0.47, 0.11, 0.55))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .w(px(860.0))
                    .h(px(590.0))
                    .rounded_xl()
                    .bg(rgb(0xffffff))
                    .border_1()
                    .border_color(rgb(0xe2e8f0))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Modal Header
                    .child(
                        div()
                            .h(px(54.0))
                            .px_5()
                            .border_b_1()
                            .border_color(rgb(0xe2e8f0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x0f172a))
                                    .child("拍照抠签名向导 — 实时预览与笔迹增强"),
                            )
                            .child(Button::new("wizard-close").label("关闭").on_click(
                                move |_, window, cx| {
                                    on_finish_cancel(WizardAction::Cancel, window, cx);
                                },
                            )),
                    )
                    // Modal Body
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_row()
                            // Left side: Before & After comparison
                            .child(
                                div()
                                    .flex_1()
                                    .p_4()
                                    .bg(rgb(0xf8fafc))
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(0x475569))
                                                    .child(format!(
                                                        "原图（{}×{}，红虚线为裁剪区）",
                                                        ow, oh
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .rounded_lg()
                                                    .bg(rgb(0xffffff))
                                                    .border_1()
                                                    .border_color(rgb(0xe2e8f0))
                                                    .p_2()
                                                    .child(orig_canvas),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .flex()
                                                    .justify_between()
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(0x047857))
                                                            .child("抠图透明结果（实时预览）"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_color(rgb(0x64748b))
                                                            .child(out_dims),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .relative()
                                                    .flex_1()
                                                    .rounded_lg()
                                                    .border_1()
                                                    .border_color(rgb(0xe2e8f0))
                                                    .overflow_hidden()
                                                    .child(checkerboard_backdrop())
                                                    .child(
                                                        div()
                                                            .absolute()
                                                            .inset_0()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .p_3()
                                                            .child(preview_el),
                                                    ),
                                            ),
                                    ),
                            )
                            // Right side: Parameters
                            .child(
                                div()
                                    .w(px(280.0))
                                    .border_l_1()
                                    .border_color(rgb(0xe2e8f0))
                                    .p_4()
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(0x64748b))
                                                    .child("签名名称"),
                                            )
                                            .child(Input::new(&self.name_input)),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(
                                                Button::new("wiz-center-crop")
                                                    .label("自动居中裁边")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.apply_center_crop(window, cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("wiz-reset-crop")
                                                    .label("全图")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.reset_crop(window, cx);
                                                    })),
                                            ),
                                    )
                                    .child(Self::render_slider_row(
                                        "左右裁边（去除桌边）",
                                        format!("{}%", (self.crop_left * 100.0).round() as i32),
                                        &self.crop_x_slider,
                                    ))
                                    .child(Self::render_slider_row(
                                        "上下裁边（去除阴影）",
                                        format!("{}%", (self.crop_top * 100.0).round() as i32),
                                        &self.crop_y_slider,
                                    ))
                                    .child(Self::render_slider_row(
                                        "笔迹加粗（黑点阈值）",
                                        format!("{:.2}", self.black_point),
                                        &self.black_slider,
                                    ))
                                    .child(Self::render_slider_row(
                                        "去底干净度（白点阈值）",
                                        format!("{:.2}", self.white_point),
                                        &self.white_slider,
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(0x475569))
                                                    .child("2x 高清超采样"),
                                            )
                                            .child(
                                                Switch::new("wiz-upscale")
                                                    .checked(self.upscale_2x)
                                                    .on_change(cx.listener(
                                                        |this, checked: &bool, _, cx| {
                                                            this.upscale_2x = *checked;
                                                            this.recompute();
                                                            cx.notify();
                                                        },
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .mt_2()
                                            .text_xs()
                                            .text_color(rgb(0x64748b))
                                            .child("提示：若照片边缘有深色桌面或折痕，调大裁边或点「自动居中裁边」即可精准聚焦中心笔迹。"),
                                    ),
                            ),
                    )
                    // Modal Footer
                    .child(
                        div()
                            .h(px(58.0))
                            .px_5()
                            .border_t_1()
                            .border_color(rgb(0xe2e8f0))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_3()
                            .child({
                                let cb = self.on_finish.clone();
                                Button::new("wiz-cancel")
                                    .label("取消")
                                    .on_click(move |_, window, cx| {
                                        cb(WizardAction::Cancel, window, cx);
                                    })
                            })
                            .child({
                                let ready = self.extracted_raw.is_some();
                                let extracted = self.extracted_raw.clone();
                                let name_input = self.name_input.clone();
                                Button::new("wiz-save")
                                    .primary()
                                    .label("保存并使用此签名")
                                    .on_click(move |_, window, cx| {
                                        if ready && let Some(img) = extracted.clone() {
                                            let mut name =
                                                name_input.read(cx).value().trim().to_string();
                                            if name.is_empty() {
                                                name = "我的签名".to_string();
                                            }
                                            on_finish_save(
                                                WizardAction::Save { name, image: img },
                                                window,
                                                cx,
                                            );
                                        }
                                    })
                            }),
                    ),
            )
    }
}
