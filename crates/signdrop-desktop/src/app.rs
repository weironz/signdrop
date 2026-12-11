use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    base::Disableable as _,
    component::{
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        slider::{Slider, SliderEvent, SliderState},
        switch::Switch,
    },
    prelude::FluentBuilder as _,
    *,
};
use image::RgbaImage;
use signdrop_core::{
    AppConfig, DocumentState, DragMode, FontRenderer, LayerTarget, LocateOptions, LocateResult,
    OcrEngine, SignatureMeta, TemplateMemory, compose_document, encode_png, locate_signature,
    model::INK_PRESETS, tint_and_rotate_signature,
};
use signdrop_ocr::RustoOcrEngine;
use signdrop_platform::{
    LocalStorage, MergeFileKind, UpdateCheckResult, check_for_update, classify_merge_path,
    download_and_apply_update, load_system_font, pick_image_file, pick_sign_document_file,
    read_clipboard_image, save_png_file, today_date_string, write_clipboard_image,
};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_LOGO_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

use crate::image_util::rgba_to_render_image;
use crate::merger::PdfMergerState;
use crate::stage::{SharedCanvasMetrics, StageRenderData, build_stage_canvas};
use crate::wizard::{ExtractionWizard, WizardAction, checkerboard_backdrop};

actions!(
    signdrop,
    [
        PasteImage,
        CopyResult,
        SavePng,
        UndoMove,
        CycleCandidate,
        NudgeLeft,
        NudgeRight,
        NudgeUp,
        NudgeDown,
        NudgeFastLeft,
        NudgeFastRight,
        NudgeFastUp,
        NudgeFastDown,
    ]
);

#[derive(Debug, Clone, Copy)]
struct ActiveDrag {
    target: LayerTarget,
    mode: DragMode,
    start_doc_x: f32,
    start_doc_y: f32,
    orig_x_ratio: f32,
    orig_y_ratio: f32,
    orig_scale_pct: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OcrStatus {
    Loading,
    Ready,
    Unavailable(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppMode {
    Sign,
    MergePdf,
}

#[derive(Clone)]
pub(crate) struct ActivePdfSignContext {
    pub file_name: String,
    pub bytes: Arc<Vec<u8>>,
    pub page_count: usize,
    pub current_page: usize,
    pub linked_merge_page_id: Option<u64>,
    pub is_image_from_merge: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateState {
    Idle,
    Checking,
    Downloading(String),
    Applying(String),
}

pub struct SignDropApp {
    pub(crate) mode: AppMode,
    pub(crate) merger: PdfMergerState,
    pub(crate) active_pdf_sign: Option<ActivePdfSignContext>,
    focus_handle: FocusHandle,
    storage: LocalStorage,
    config: AppConfig,
    signatures: Vec<SignatureMeta>,
    active_sig_id: Option<String>,
    templates: Vec<TemplateMemory>,
    pub(crate) font_renderer: Option<FontRenderer>,

    // Shared background OCR engine
    ocr_engine: Arc<Mutex<Option<Arc<RustoOcrEngine>>>>,
    ocr_status: OcrStatus,
    update_state: UpdateState,
    locating: bool,
    doc_generation: u64,

    // Document & image caches
    pub(crate) app_logo: Option<Arc<RenderImage>>,
    pub(crate) bg_raw: Option<RgbaImage>,
    bg_render: Option<Arc<RenderImage>>,
    pub(crate) sig_raw: Option<RgbaImage>,
    sig_render: Option<Arc<RenderImage>>,
    sig_rotated_size: (u32, u32),
    sig_preview_render: Option<Arc<RenderImage>>,

    // Interactive state
    pub(crate) state: DocumentState,
    last_locate: Option<LocateResult>,
    active_candidate_idx: usize,
    show_locate_highlight: bool,
    drag: Option<ActiveDrag>,
    metrics: SharedCanvasMetrics,
    pub(crate) dialog_open: bool,

    // Controls
    scale_slider: Entity<SliderState>,
    rotate_slider: Entity<SliderState>,
    opacity_slider: Entity<SliderState>,
    date_size_slider: Entity<SliderState>,
    date_input: Entity<InputState>,
    user_name_input: Entity<InputState>,
    rename_input: Entity<InputState>,
    renaming_sig: bool,
    wizard: Option<Entity<ExtractionWizard>>,
    _subscriptions: Vec<Subscription>,

    // Toast feedback
    toast: Option<String>,
    toast_gen: u64,
}

impl SignDropApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let storage = LocalStorage::open_default().unwrap_or_else(|_| {
            LocalStorage::open_at(std::env::temp_dir().join("signdrop-fallback"), true)
                .expect("fallback storage")
        });
        let config = storage.load_config();
        let signatures = storage.list_signatures();
        let templates = storage.load_templates();
        let font_renderer = load_system_font();
        let today = today_date_string();

        let mut state = DocumentState::from_config(&config, today.clone());

        // Resolve initial signature from local library
        let active_sig_id = config
            .default_signature_id
            .clone()
            .filter(|id| signatures.iter().any(|s| &s.id == id))
            .or_else(|| signatures.first().map(|s| s.id.clone()));

        let sig_raw = active_sig_id
            .as_deref()
            .and_then(|id| storage.load_signature_image(id).ok());

        if let Some(ref raw) = sig_raw {
            state.sig_width = raw.width();
            state.sig_height = raw.height();
        }

        // Build sliders & text inputs
        let scale_slider = cx.new(|_| {
            SliderState::new()
                .min(4.0)
                .max(55.0)
                .step(0.5)
                .default_value(state.sig_scale_pct)
        });
        let rotate_slider = cx.new(|_| {
            SliderState::new()
                .min(-180.0)
                .max(180.0)
                .step(1.0)
                .default_value(state.sig_rotate_deg)
        });
        let opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(40.0)
                .max(100.0)
                .step(1.0)
                .default_value((state.sig_opacity * 100.0).round())
        });
        let date_size_slider = cx.new(|_| {
            SliderState::new()
                .min(1.0)
                .max(6.0)
                .step(0.1)
                .default_value(state.date_size_pct)
        });

        let date_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx);
            st.set_value(today, window, cx);
            st
        });
        let initial_user_name = config.user_name.clone().unwrap_or_default();
        let user_name_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx);
            st.set_value(initial_user_name, window, cx);
            st
        });
        let rename_input = cx.new(|cx| InputState::new(window, cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.subscribe(&scale_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.state.sig_scale_pct = val.start();
                    this.save_preferences();
                    cx.notify();
                }
            }),
        );
        subscriptions.push(
            cx.subscribe(&rotate_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.state.sig_rotate_deg = val.start();
                    this.rebuild_signature_cache();
                    this.save_preferences();
                    cx.notify();
                }
            }),
        );
        subscriptions.push(
            cx.subscribe(&opacity_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.state.sig_opacity = (val.start() / 100.0).clamp(0.4, 1.0);
                    this.rebuild_signature_cache();
                    this.save_preferences();
                    cx.notify();
                }
            }),
        );
        subscriptions.push(
            cx.subscribe(&date_size_slider, |this, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.state.date_size_pct = val.start();
                    this.save_preferences();
                    cx.notify();
                }
            }),
        );
        subscriptions.push(
            cx.subscribe(&date_input, |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.state.date_text = input.read(cx).value().to_string();
                    cx.notify();
                }
            }),
        );
        subscriptions.push(
            cx.subscribe(&user_name_input, |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let v = input.read(cx).value().trim().to_string();
                    this.config.user_name = if v.is_empty() { None } else { Some(v) };
                    let _ = this.storage.save_config(&this.config);
                    cx.notify();
                }
            }),
        );

        let app_logo = image::load_from_memory(APP_LOGO_PNG)
            .ok()
            .map(|img| rgba_to_render_image(&img.to_rgba8()));

        let ocr_engine: Arc<Mutex<Option<Arc<RustoOcrEngine>>>> = Arc::new(Mutex::new(None));
        let mut app = Self {
            mode: AppMode::Sign,
            merger: PdfMergerState::default(),
            active_pdf_sign: None,
            focus_handle: cx.focus_handle(),
            storage,
            config,
            signatures,
            active_sig_id,
            templates,
            font_renderer,
            ocr_engine,
            ocr_status: OcrStatus::Loading,
            update_state: UpdateState::Idle,
            locating: false,
            doc_generation: 0,
            app_logo,
            bg_raw: None,
            bg_render: None,
            sig_raw,
            sig_render: None,
            sig_rotated_size: (1, 1),
            sig_preview_render: None,
            state,
            last_locate: None,
            active_candidate_idx: 0,
            show_locate_highlight: false,
            drag: None,
            metrics: Rc::new(Cell::new(None)),
            dialog_open: false,
            scale_slider,
            rotate_slider,
            opacity_slider,
            date_size_slider,
            date_input,
            user_name_input,
            rename_input,
            renaming_sig: false,
            wizard: None,
            _subscriptions: subscriptions,
            toast: None,
            toast_gen: 0,
        };

        app.rebuild_signature_cache();
        app.spawn_ocr_init(cx);
        app.focus_handle.focus(window, cx);
        app
    }

    fn resolve_ocr_models_dir(&self) -> (PathBuf, bool) {
        if let Some(bundled) = LocalStorage::bundled_models_dir() {
            (bundled, false)
        } else {
            (self.storage.models_dir(), true)
        }
    }

    fn spawn_ocr_init(&mut self, cx: &mut Context<Self>) {
        let (models_dir, allow_download) = self.resolve_ocr_models_dir();
        let slot = self.ocr_engine.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { RustoOcrEngine::initialize(Some(&models_dir), allow_download) })
                .await;

            let _ = this.update(cx, |this, cx| match res {
                Ok(engine) => {
                    if let Ok(mut guard) = slot.lock() {
                        *guard = Some(Arc::new(engine));
                    }
                    this.ocr_status = OcrStatus::Ready;
                    cx.notify();
                }
                Err(e) => {
                    this.ocr_status = OcrStatus::Unavailable(e.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn show_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_gen += 1;
        let current_gen = self.toast_gen;
        self.toast = Some(msg.into());
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2800))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.toast_gen == current_gen {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn check_and_auto_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_state != UpdateState::Idle {
            return;
        }
        self.update_state = UpdateState::Checking;
        let is_portable = self.storage.is_portable();
        self.show_toast(format!("正在检查更新（当前 v{APP_VERSION}）..."), cx);

        cx.spawn_in(window, async move |this, cx| {
            let check_res = cx
                .background_executor()
                .spawn(async move { check_for_update(APP_VERSION) })
                .await;

            match check_res {
                Ok(UpdateCheckResult::UpToDate { current, .. }) => {
                    let _ = this.update(cx, |this, cx| {
                        this.update_state = UpdateState::Idle;
                        this.show_toast(format!("当前已是最新版本 (v{current})"), cx);
                    });
                }
                Ok(UpdateCheckResult::UpdateAvailable(info)) => {
                    let tag = info.tag_name.clone();
                    let _ = this.update(cx, |this, cx| {
                        this.update_state = UpdateState::Downloading(tag.clone());
                        this.show_toast(format!("发现新版本 {tag}，正在下载并自动校验更新..."), cx);
                    });

                    let dl_info = info.clone();
                    let apply_res = cx
                        .background_executor()
                        .spawn(async move { download_and_apply_update(&dl_info, is_portable) })
                        .await;

                    match apply_res {
                        Ok(_) => {
                            let tag_done = info.tag_name.clone();
                            let _ = this.update(cx, |this, cx| {
                                this.update_state = UpdateState::Applying(tag_done.clone());
                                this.show_toast(
                                    format!("校验通过，正在退出当前程序并自动更新至 {tag_done}..."),
                                    cx,
                                );
                            });
                            cx.background_executor()
                                .timer(Duration::from_millis(250))
                                .await;
                            std::process::exit(0);
                        }
                        Err(e) => {
                            let _ = this.update(cx, |this, cx| {
                                this.update_state = UpdateState::Idle;
                                this.show_toast(format!("自动更新失败: {e}"), cx);
                            });
                        }
                    }
                }
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.update_state = UpdateState::Idle;
                        this.show_toast(format!("检查更新失败: {e}"), cx);
                    });
                }
            }
        })
        .detach();
    }

    fn save_preferences(&mut self) {
        self.state.sync_to_config(&mut self.config);
        self.config.default_signature_id = self.active_sig_id.clone();
        let _ = self.storage.save_config(&self.config);
    }

    fn save_template_memory(&mut self) {
        if let Some(ref loc) = self.last_locate
            && !loc.fingerprint.is_empty()
            && self.state.bg_height > 0
        {
            let tpl = TemplateMemory {
                fingerprint: loc.fingerprint.clone(),
                title_keywords: Vec::new(),
                aspect_ratio: self.state.bg_width as f32 / self.state.bg_height as f32,
                sig_x_ratio: self.state.sig_x_ratio,
                sig_y_ratio: self.state.sig_y_ratio,
                sig_scale_pct: self.state.sig_scale_pct,
                date_x_ratio: self.state.date_x_ratio,
                date_y_ratio: self.state.date_y_ratio,
                updated_at: today_date_string(),
            };
            let _ = self.storage.upsert_template(tpl);
            self.templates = self.storage.load_templates();
        }
    }

    fn rebuild_signature_cache(&mut self) {
        let Some(ref raw) = self.sig_raw else {
            self.sig_render = None;
            self.sig_preview_render = None;
            return;
        };

        let preview = tint_and_rotate_signature(raw, self.state.ink_rgb, 0.0, 1.0);
        self.sig_preview_render = Some(rgba_to_render_image(&preview));

        let transformed = tint_and_rotate_signature(
            raw,
            self.state.ink_rgb,
            self.state.sig_rotate_deg,
            self.state.sig_opacity,
        );
        self.sig_rotated_size = transformed.dimensions();
        self.sig_render = Some(rgba_to_render_image(&transformed));
    }

    fn sync_sliders(&self, window: &mut Window, cx: &mut Context<Self>) {
        let scale = self.state.sig_scale_pct;
        let rot = self.state.sig_rotate_deg;
        let op = (self.state.sig_opacity * 100.0).round();
        let dsz = self.state.date_size_pct;
        self.scale_slider
            .update(cx, |s, cx| s.set_value(scale, window, cx));
        self.rotate_slider
            .update(cx, |s, cx| s.set_value(rot, window, cx));
        self.opacity_slider
            .update(cx, |s, cx| s.set_value(op, window, cx));
        self.date_size_slider
            .update(cx, |s, cx| s.set_value(dsz, window, cx));
    }

    pub(crate) fn load_document_image(
        &mut self,
        img: RgbaImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (w, h) = img.dimensions();
        self.doc_generation += 1;
        self.state.bg_width = w;
        self.state.bg_height = h;
        self.state.selected = Some(LayerTarget::Signature);
        self.bg_render = Some(rgba_to_render_image(&img));
        self.bg_raw = Some(img);
        self.last_locate = None;
        self.active_candidate_idx = 0;
        self.show_locate_highlight = false;
        cx.notify();

        if self.config.auto_locate {
            self.trigger_smart_locate(window, cx);
        } else {
            self.show_toast(format!("已载入单据 ({w}×{h})"), cx);
        }
    }

    fn trigger_smart_locate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bg) = self.bg_raw.clone() else {
            return;
        };
        let current_gen = self.doc_generation;
        let sig_aspect = self.state.sig_aspect();
        let user_name = self.config.user_name.clone();
        let templates = self.templates.clone();
        let ocr_slot = self.ocr_engine.clone();
        let (models_dir, allow_download) = self.resolve_ocr_models_dir();

        self.locating = true;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let locate_res = cx
                .background_executor()
                .spawn(async move {
                    let engine_opt = ocr_slot.lock().ok().and_then(|g| g.clone()).or_else(|| {
                        RustoOcrEngine::initialize(Some(&models_dir), allow_download)
                            .ok()
                            .map(Arc::new)
                    });
                    let boxes = if let Some(ref eng) = engine_opt {
                        eng.recognize(&bg).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    locate_signature(
                        &bg,
                        &boxes,
                        &templates,
                        &LocateOptions {
                            sig_aspect,
                            user_name,
                        },
                    )
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| {
                if this.doc_generation != current_gen {
                    return;
                }
                this.locating = false;
                this.apply_locate_result(locate_res, window, cx);
            });
        })
        .detach();
    }

    fn apply_locate_result(
        &mut self,
        res: LocateResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let best_label = res.candidates.first().map(|c| c.label.clone());
        let cand_count = res.candidates.len();
        if let Some(best) = res.candidates.first() {
            self.state.push_undo();
            self.state.sig_x_ratio = best.center_x_ratio;
            self.state.sig_y_ratio = best.center_y_ratio;
            self.state.sig_scale_pct = best.suggested_scale_pct;
            self.state.sig_rotate_deg = 0.0;
            self.rebuild_signature_cache();
        }
        if let Some((dx, dy)) = res.date_pos {
            self.state.date_x_ratio = dx;
            self.state.date_y_ratio = dy;
        }
        self.last_locate = Some(res);
        self.active_candidate_idx = 0;
        self.show_locate_highlight = best_label.is_some();
        self.sync_sliders(window, cx);
        self.save_preferences();

        if let Some(label) = best_label {
            let extra = if cand_count > 1 {
                format!("（共 {cand_count} 个候选，按 Tab 切换）")
            } else {
                String::new()
            };
            self.show_toast(format!("已自动定位至「{label}」{extra}"), cx);
        } else {
            self.show_toast("未识别到明确签字栏，已沿用上次位置（可手动拖拽）", cx);
        }
    }

    fn cycle_candidate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ref loc) = self.last_locate else {
            return;
        };
        if loc.candidates.len() <= 1 {
            return;
        }
        self.active_candidate_idx = (self.active_candidate_idx + 1) % loc.candidates.len();
        let cand = loc.candidates[self.active_candidate_idx].clone();
        self.state.push_undo();
        self.state.sig_x_ratio = cand.center_x_ratio;
        self.state.sig_y_ratio = cand.center_y_ratio;
        self.state.sig_scale_pct = cand.suggested_scale_pct;
        self.show_locate_highlight = true;
        self.sync_sliders(window, cx);
        self.show_toast(
            format!(
                "已切换候选位 ({}/{}): 「{}」",
                self.active_candidate_idx + 1,
                loc.candidates.len(),
                cand.label
            ),
            cx,
        );
    }

    fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match read_clipboard_image() {
            Ok(Some(img)) => {
                self.active_pdf_sign = None;
                self.load_document_image(img, window, cx);
            }
            Ok(None) => self.show_toast("剪贴板中没有图片，请先在聊天窗口复制单据截图", cx),
            Err(e) => self.show_toast(format!("读取剪贴板失败: {e}"), cx),
        }
    }

    fn open_document_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        cx.spawn_in(window, async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    pick_sign_document_file("选择需要签名的图片或 PDF 文档")
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.dialog_open = false;
                if let Some(path) = picked {
                    this.load_document_path(path, window, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn load_document_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if classify_merge_path(&path) == Some(MergeFileKind::Pdf) {
            self.load_pdf_for_signing(path, window, cx);
            return;
        }
        self.active_pdf_sign = None;
        match image::open(&path) {
            Ok(dyn_img) => self.load_document_image(dyn_img.to_rgba8(), window, cx),
            Err(e) => self.show_toast(format!("无法读取文档: {e}"), cx),
        }
    }

    fn open_extraction_wizard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        cx.spawn_in(window, async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let path = pick_image_file("选择白纸手写签名照片（打开抠图预览向导）")?;
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("我的签名")
                        .to_string();
                    Some((stem, image::open(&path).map(|d| d.to_rgba8())))
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| {
                this.dialog_open = false;
                let Some((stem, img_res)) = picked else {
                    return;
                };
                let Ok(rgba) = img_res else {
                    this.show_toast("无法打开选中的照片", cx);
                    return;
                };
                let weak = cx.entity().downgrade();
                let wizard = cx.new(|cx| {
                    ExtractionWizard::new(rgba, stem, window, cx, move |action, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.wizard = None;
                            match action {
                                WizardAction::Cancel => cx.notify(),
                                WizardAction::Save { name, image } => {
                                    this.persist_and_activate_signature(
                                        &name,
                                        image,
                                        "已抠图并保存",
                                        cx,
                                    );
                                }
                            }
                        });
                    })
                });
                this.wizard = Some(wizard);
                cx.notify();
            });
        })
        .detach();
    }

    fn import_transparent_png(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        cx.spawn_in(window, async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let path = pick_image_file("选择已有透明底签名 PNG")?;
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("我的签名")
                        .to_string();
                    Some((stem, image::open(&path).map(|d| d.to_rgba8())))
                })
                .await;

            let _ = this.update_in(cx, |this, _, cx| {
                this.dialog_open = false;
                let Some((stem, img_res)) = picked else {
                    return;
                };
                match img_res {
                    Ok(rgba) => this.persist_and_activate_signature(&stem, rgba, "已导入", cx),
                    Err(e) => this.show_toast(format!("无法打开选中的签名图片: {e}"), cx),
                }
            });
        })
        .detach();
    }

    fn persist_and_activate_signature(
        &mut self,
        name: &str,
        final_sig: RgbaImage,
        action_verb: &str,
        cx: &mut Context<Self>,
    ) {
        match self.storage.save_signature(name, &final_sig) {
            Ok(meta) => {
                self.signatures = self.storage.list_signatures();
                self.active_sig_id = Some(meta.id);
                self.state.sig_width = final_sig.width();
                self.state.sig_height = final_sig.height();
                self.sig_raw = Some(final_sig);
                self.rebuild_signature_cache();
                self.save_preferences();
                self.show_toast(format!("{action_verb}签名「{}」", meta.name), cx);
            }
            Err(e) => self.show_toast(format!("保存签名失败: {e}"), cx),
        }
    }

    fn begin_rename_signature(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ref id) = self.active_sig_id else {
            return;
        };
        let current = self
            .signatures
            .iter()
            .find(|s| &s.id == id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        self.rename_input
            .update(cx, |st, cx| st.set_value(current, window, cx));
        self.renaming_sig = true;
        cx.notify();
    }

    fn commit_rename_signature(&mut self, cx: &mut Context<Self>) {
        let Some(ref id) = self.active_sig_id else {
            self.renaming_sig = false;
            return;
        };
        let new_name = self.rename_input.read(cx).value().trim().to_string();
        self.renaming_sig = false;
        if new_name.is_empty() {
            cx.notify();
            return;
        }
        match self.storage.rename_signature(id, &new_name) {
            Ok(Some(meta)) => {
                self.signatures = self.storage.list_signatures();
                self.show_toast(format!("已重命名为「{}」", meta.name), cx);
            }
            Ok(None) => cx.notify(),
            Err(e) => self.show_toast(format!("重命名失败: {e}"), cx),
        }
    }

    fn delete_signature_by_id(&mut self, id: String, cx: &mut Context<Self>) {
        if let Err(e) = self.storage.delete_signature(&id) {
            self.show_toast(format!("删除签名失败: {e}"), cx);
            return;
        }
        self.signatures = self.storage.list_signatures();
        if self.active_sig_id.as_deref() == Some(id.as_str()) {
            self.renaming_sig = false;
            if let Some(first) = self.signatures.first().cloned() {
                self.select_signature(first.id, cx);
            } else {
                self.active_sig_id = None;
                self.sig_raw = None;
                self.rebuild_signature_cache();
                self.save_preferences();
            }
        }
        self.show_toast("已删除签名", cx);
    }

    fn select_signature(&mut self, id: String, cx: &mut Context<Self>) {
        match self.storage.load_signature_image(&id) {
            Ok(img) => {
                self.active_sig_id = Some(id);
                self.state.sig_width = img.width();
                self.state.sig_height = img.height();
                self.sig_raw = Some(img);
                self.rebuild_signature_cache();
                self.save_preferences();
                cx.notify();
            }
            Err(e) => self.show_toast(format!("加载签名失败: {e}"), cx),
        }
    }

    fn copy_result_to_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(ref bg) = self.bg_raw else {
            return;
        };
        let composed = compose_document(
            bg,
            self.sig_raw.as_ref(),
            &self.state,
            self.font_renderer.as_ref(),
        );
        match write_clipboard_image(&composed) {
            Ok(()) => {
                self.save_preferences();
                self.save_template_memory();
                self.show_toast("已复制到剪贴板！切回微信/钉钉/飞书按 Ctrl+V 即可发送", cx);
            }
            Err(e) => self.show_toast(format!("写入剪贴板失败: {e}"), cx),
        }
    }

    fn save_result_png(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        let Some(bg) = self.bg_raw.clone() else {
            return;
        };
        let sig = self.sig_raw.clone();
        let state = self.state.clone();
        let font = self.font_renderer.clone();
        let default_name = format!("已签名_{}.png", today_date_string());
        self.dialog_open = true;

        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let path = save_png_file(&default_name)?;
                    let composed = compose_document(&bg, sig.as_ref(), &state, font.as_ref());
                    let res = encode_png(&composed).and_then(|bytes| {
                        std::fs::write(&path, bytes)?;
                        Ok(path)
                    });
                    Some(res)
                })
                .await;

            let _ = this.update_in(cx, |this, _, cx| {
                this.dialog_open = false;
                let Some(res) = outcome else {
                    return;
                };
                match res {
                    Ok(path) => {
                        this.save_preferences();
                        this.save_template_memory();
                        this.show_toast(format!("已保存至 {}", path.display()), cx);
                    }
                    Err(e) => this.show_toast(format!("保存 PNG 失败: {e}"), cx),
                }
            });
        })
        .detach();
    }

    fn reset_position(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.push_undo();
        self.state.sig_x_ratio = 0.85;
        self.state.sig_y_ratio = 0.78;
        self.state.sig_scale_pct = 14.0;
        self.state.sig_rotate_deg = 0.0;
        self.state.date_x_ratio = 0.82;
        self.state.date_y_ratio = 0.92;
        self.show_locate_highlight = false;
        self.rebuild_signature_cache();
        self.sync_sliders(window, cx);
        self.save_preferences();
        self.show_toast("已重置签名与日期位置", cx);
    }

    fn measured_date_w(&self) -> Option<f32> {
        let font = self.font_renderer.as_ref()?;
        let (w, _) = font.measure_text(&self.state.date_text, self.state.date_font_size_px());
        Some(w)
    }

    fn handle_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bg_raw.is_none() {
            return;
        }
        self.focus_handle.focus(window, cx);
        let Some(metrics) = self.metrics.get() else {
            return;
        };
        let (doc_x, doc_y, scale_factor) = metrics.to_doc_coords(ev.position);
        let hit = self
            .state
            .hit_test(doc_x, doc_y, scale_factor, self.measured_date_w());

        match hit {
            Some(h) => {
                self.state.push_undo();
                self.state.selected = Some(h.target);
                self.show_locate_highlight = false;
                let (orig_x, orig_y) = match h.target {
                    LayerTarget::Signature => (self.state.sig_x_ratio, self.state.sig_y_ratio),
                    LayerTarget::Date => (self.state.date_x_ratio, self.state.date_y_ratio),
                };
                self.drag = Some(ActiveDrag {
                    target: h.target,
                    mode: h.mode,
                    start_doc_x: doc_x,
                    start_doc_y: doc_y,
                    orig_x_ratio: orig_x,
                    orig_y_ratio: orig_y,
                    orig_scale_pct: self.state.sig_scale_pct,
                });
                cx.notify();
            }
            None => {
                self.state.selected = None;
                self.drag = None;
                cx.notify();
            }
        }
    }

    fn handle_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.drag else {
            return;
        };
        let Some(metrics) = self.metrics.get() else {
            return;
        };
        let (doc_x, doc_y, _) = metrics.to_doc_coords(ev.position);

        match drag.mode {
            DragMode::Move => {
                let dx = (doc_x - drag.start_doc_x) / metrics.doc_w.max(1.0);
                let dy = (doc_y - drag.start_doc_y) / metrics.doc_h.max(1.0);
                match drag.target {
                    LayerTarget::Signature => {
                        self.state.sig_x_ratio = (drag.orig_x_ratio + dx).clamp(0.02, 0.98);
                        self.state.sig_y_ratio = (drag.orig_y_ratio + dy).clamp(0.02, 0.98);
                    }
                    LayerTarget::Date => {
                        self.state.date_x_ratio = (drag.orig_x_ratio + dx).clamp(0.02, 0.98);
                        self.state.date_y_ratio = (drag.orig_y_ratio + dy).clamp(0.02, 0.98);
                    }
                }
            }
            DragMode::Resize => {
                let dx_pct = ((doc_x - drag.start_doc_x) / metrics.doc_w.max(1.0)) * 200.0;
                self.state.sig_scale_pct =
                    ((drag.orig_scale_pct + dx_pct).clamp(4.0, 55.0) * 2.0).round() / 2.0;
                self.sync_sliders(window, cx);
            }
            DragMode::Rotate => {
                let (cx_doc, cy_doc) = self.state.sig_box().center();
                // Top-center handle sits at -90° (upwards), so angle 0° is straight up.
                let raw_deg = (doc_y - cy_doc).atan2(doc_x - cx_doc).to_degrees() + 90.0;
                let mut deg = ((raw_deg + 180.0).rem_euclid(360.0)) - 180.0;
                // Gentle magnetic snap near cardinal angles (-180, -90, 0, 90, 180)
                for snap in [-180.0f32, -90.0, 0.0, 90.0, 180.0] {
                    if (deg - snap).abs() <= 3.5 {
                        deg = snap;
                        break;
                    }
                }
                self.state.sig_rotate_deg = deg.round();
                self.rebuild_signature_cache();
                self.sync_sliders(window, cx);
            }
        }
        cx.notify();
    }

    fn handle_mouse_up(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drag.take().is_some() {
            self.save_preferences();
            cx.notify();
        }
    }

    fn handle_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bg_raw.is_none() {
            return;
        }
        let Some(metrics) = self.metrics.get() else {
            return;
        };
        let (doc_x, doc_y, scale_factor) = metrics.to_doc_coords(ev.position);
        let hit = self
            .state
            .hit_test(doc_x, doc_y, scale_factor, self.measured_date_w());

        if matches!(
            hit,
            Some(h) if h.target == LayerTarget::Signature
        ) {
            let dy: f32 = ev.delta.pixel_delta(px(20.0)).y.into();
            if dy.abs() > 0.01 {
                let step = if dy > 0.0 { 1.0 } else { -1.0 };
                self.state.sig_scale_pct = (self.state.sig_scale_pct + step).clamp(4.0, 55.0);
                self.sync_sliders(window, cx);
                self.save_preferences();
                cx.notify();
            }
        }
    }

    fn nudge(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if self.state.nudge_selected(dx, dy) {
            self.show_locate_highlight = false;
            self.save_preferences();
            cx.notify();
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_doc = self.bg_raw.is_some();
        let ocr_pill = match &self.ocr_status {
            OcrStatus::Loading => div()
                .text_xs()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(rgb(0xfef3c7))
                .text_color(rgb(0x92400e))
                .child("离线 OCR 初始化中..."),
            OcrStatus::Ready => div()
                .text_xs()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(rgb(0xecfdf5))
                .text_color(rgb(0x047857))
                .child(if self.locating {
                    "智能定位中..."
                } else {
                    "离线 OCR 就绪"
                }),
            OcrStatus::Unavailable(_) => div()
                .text_xs()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(rgb(0xf1f5f9))
                .text_color(rgb(0x475569))
                .child("几何定位模式"),
        };

        let version_pill = {
            let (label, bg_hex, fg_hex, border_hex) = match &self.update_state {
                UpdateState::Idle => (
                    format!("v{APP_VERSION} · 检查更新"),
                    0xf8fafc,
                    0x475569,
                    0xcbd5e1,
                ),
                UpdateState::Checking => {
                    ("检查更新中...".to_string(), 0xfef3c7, 0x92400e, 0xfde68a)
                }
                UpdateState::Downloading(tag) => {
                    (format!("下载 {tag}..."), 0xeff6ff, 0x1d4ed8, 0xbfdbfe)
                }
                UpdateState::Applying(tag) => {
                    (format!("安装 {tag}..."), 0xecfdf5, 0x047857, 0xa7f3d0)
                }
            };
            div()
                .id("btn-check-update")
                .cursor_pointer()
                .text_xs()
                .px_2p5()
                .py_0p5()
                .rounded_full()
                .bg(rgb(bg_hex))
                .border_1()
                .border_color(rgb(border_hex))
                .text_color(rgb(fg_hex))
                .hover(|s| s.bg(rgb(0xeff6ff)).text_color(rgb(0x1d4ed8)))
                .child(label)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.check_and_auto_update(window, cx);
                }))
        };

        let mode_switcher = {
            let is_sign = self.mode == AppMode::Sign;
            let merge_label = if self.merger.items.is_empty() {
                "PDF 合并".to_string()
            } else {
                format!("PDF 合并 ({} 页)", self.merger.total_pages())
            };
            div()
                .flex()
                .items_center()
                .p_0p5()
                .rounded_lg()
                .bg(rgb(0xf1f5f9))
                .border_1()
                .border_color(rgb(0xe2e8f0))
                .child(
                    div()
                        .id("tab-mode-sign")
                        .cursor_pointer()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .font_weight(if is_sign {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .bg(if is_sign {
                            rgb(0xffffff)
                        } else {
                            rgb(0xf1f5f9)
                        })
                        .text_color(if is_sign {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x64748b)
                        })
                        .child("智能签名")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.mode = AppMode::Sign;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("tab-mode-merge")
                        .cursor_pointer()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .font_weight(if !is_sign {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .bg(if !is_sign {
                            rgb(0xffffff)
                        } else {
                            rgb(0xf1f5f9)
                        })
                        .text_color(if !is_sign {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x64748b)
                        })
                        .child(merge_label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.mode = AppMode::MergePdf;
                            cx.notify();
                        })),
                )
        };

        let right_actions = if self.mode == AppMode::Sign {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("btn-open")
                        .label("打开图片/PDF")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_document_dialog(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-paste")
                        .label("粘贴截图")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.paste_from_clipboard(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-locate")
                        .label("智能定位")
                        .disabled(!has_doc || self.locating)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.trigger_smart_locate(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-reset")
                        .label("重置")
                        .disabled(!has_doc)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reset_position(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-send-merge")
                        .label("加入合并")
                        .disabled(!has_doc)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_signed_doc_to_merger(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-copy")
                        .primary()
                        .label("复制成品图")
                        .disabled(!has_doc)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.copy_result_to_clipboard(cx);
                        })),
                )
                .child(
                    Button::new("btn-save")
                        .label("保存 PNG")
                        .disabled(!has_doc)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save_result_png(window, cx);
                        })),
                )
        } else {
            let can_export = !self.merger.items.is_empty() && !self.merger.merging;
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("hdr-merge-folder")
                        .label("选择文件夹")
                        .disabled(self.merger.scanning)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_merge_folder_dialog(window, cx);
                        })),
                )
                .child(
                    Button::new("hdr-merge-files")
                        .label("添加文件")
                        .disabled(self.merger.scanning)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_merge_files_dialog(window, cx);
                        })),
                )
                .child(
                    Button::new("hdr-merge-clear")
                        .label("清空")
                        .disabled(self.merger.items.is_empty() || self.merger.merging)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.merger.clear();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("hdr-merge-export")
                        .primary()
                        .label(if self.merger.merging {
                            "合并中..."
                        } else {
                            "合并导出 PDF"
                        })
                        .disabled(!can_export)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.export_merged_pdf(window, cx);
                        })),
                )
        };

        div()
            .h(px(56.0))
            .w_full()
            .px_5()
            .bg(rgb(0xffffff))
            .border_b_1()
            .border_color(rgb(0xe2e8f0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(self.app_logo.clone(), |el, logo| {
                                el.child(img(logo).w(px(28.0)).h(px(28.0)))
                            })
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0x0f172a))
                                    .child("SignDrop"),
                            ),
                    )
                    .child(mode_switcher)
                    .child(version_pill)
                    .when(self.mode == AppMode::Sign, |el| el.child(ocr_pill)),
            )
            .child(right_actions)
    }

    fn render_stage(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if let Some(bg_render) = &self.bg_render {
            let active_cand = self
                .last_locate
                .as_ref()
                .and_then(|l| l.candidates.get(self.active_candidate_idx))
                .cloned();

            build_stage_canvas(StageRenderData {
                bg_render: bg_render.clone(),
                sig_render: self.sig_render.clone(),
                sig_rotated_size: self.sig_rotated_size,
                state: self.state.clone(),
                measured_date_w: self.measured_date_w(),
                active_candidate: active_cand,
                show_locate_highlight: self.show_locate_highlight,
                metrics: self.metrics.clone(),
            })
            .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_8()
                .child(
                    div()
                        .w(px(540.0))
                        .py_12()
                        .px_8()
                        .rounded_xl()
                        .bg(rgb(0xffffff))
                        .border_2()
                        .border_dashed()
                        .border_color(rgb(0xcbd5e1))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .when_some(self.app_logo.clone(), |el, logo| {
                            el.child(img(logo).w(px(56.0)).h(px(56.0)).mb_1())
                        })
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0x0f172a))
                                .child("按 Ctrl + V 粘贴单据截图，或将图片拖入窗口"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x64748b))
                                .child("微信 / 钉钉 / 飞书复制工资单 → Ctrl+V 自动进格 → Ctrl+Shift+C 一键发回"),
                        )
                        .child(
                            div()
                                .mt_3()
                                .flex()
                                .gap_3()
                                .child(
                                    Button::new("empty-paste")
                                        .primary()
                                        .label("从剪贴板粘贴")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.paste_from_clipboard(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("empty-open")
                                        .label("选择本地图片 / PDF")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_document_dialog(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element()
        };

        let pdf_banner = self.render_sign_pdf_banner(cx);

        div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .children(pdf_banner)
            .child(
                div()
                    .id("stage-wrap")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(rgb(0xf1f5f9))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
                    .on_mouse_move(cx.listener(Self::handle_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
                    .on_scroll(cx.listener(Self::handle_scroll_wheel))
                    .child(content),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cur_hex = signdrop_core::rgb_to_hex(self.state.ink_rgb);
        let active_ink_name = INK_PRESETS
            .iter()
            .find(|p| p.hex.eq_ignore_ascii_case(&cur_hex))
            .map(|p| p.name)
            .unwrap_or("自定义墨水");

        let sig_preview = if let Some(ref prev) = self.sig_preview_render {
            img(prev.clone())
                .max_w_full()
                .max_h(px(64.0))
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(rgb(0x94a3b8))
                .child("尚未导入签名 — 请点击下方按钮拍照抠图或导入 PNG")
                .into_any_element()
        };

        let swatches =
            div()
                .flex()
                .items_center()
                .gap_2()
                .children(INK_PRESETS.iter().enumerate().map(|(idx, preset)| {
                    let active = preset.rgb == self.state.ink_rgb;
                    let preset_rgb = preset.rgb;
                    let color_u32 = ((preset_rgb[0] as u32) << 16)
                        | ((preset_rgb[1] as u32) << 8)
                        | (preset_rgb[2] as u32);
                    div()
                        .id(("ink-swatch", idx))
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded_full()
                        .bg(rgb(color_u32))
                        .cursor_pointer()
                        .border_2()
                        .border_color(if active { rgb(0x2563eb) } else { rgb(0xe2e8f0) })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.state.ink_rgb = preset_rgb;
                            this.rebuild_signature_cache();
                            this.save_preferences();
                            cx.notify();
                        }))
                }));

        let sig_list_row = if !self.signatures.is_empty() {
            div()
                .flex()
                .flex_wrap()
                .gap_1p5()
                .children(self.signatures.iter().enumerate().map(|(idx, meta)| {
                    let selected = self.active_sig_id.as_deref() == Some(&meta.id);
                    let id_sel = meta.id.clone();
                    let id_del = meta.id.clone();
                    div()
                        .id(("sig-item", idx))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .bg(if selected {
                            rgb(0xeff6ff)
                        } else {
                            rgb(0xffffff)
                        })
                        .border_1()
                        .border_color(if selected {
                            rgb(0x2563eb)
                        } else {
                            rgb(0xe2e8f0)
                        })
                        .child(
                            div()
                                .id(("sig-pick", idx))
                                .cursor_pointer()
                                .text_color(if selected {
                                    rgb(0x1d4ed8)
                                } else {
                                    rgb(0x334155)
                                })
                                .child(meta.name.clone())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select_signature(id_sel.clone(), cx);
                                })),
                        )
                        .child(
                            div()
                                .id(("sig-del", idx))
                                .cursor_pointer()
                                .px_1()
                                .rounded_sm()
                                .text_color(rgb(0x94a3b8))
                                .child("×")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.delete_signature_by_id(id_del.clone(), cx);
                                })),
                        )
                }))
                .into_any_element()
        } else {
            div().into_any_element()
        };

        let rename_row = if self.renaming_sig {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(div().flex_1().child(Input::new(&self.rename_input)))
                .child(
                    Button::new("btn-rename-ok")
                        .primary()
                        .label("保存")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.commit_rename_signature(cx);
                        })),
                )
                .into_any_element()
        } else {
            div().into_any_element()
        };

        div()
            .id("sidebar-scroll")
            .w(px(320.0))
            .h_full()
            .bg(rgb(0xffffff))
            .border_l_1()
            .border_color(rgb(0xe2e8f0))
            .p_4()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_4()
            // Card 1: Signature & Ink
            .child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(0xf8fafc))
                    .border_1()
                    .border_color(rgb(0xe2e8f0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x0f172a))
                                    .child("签名库与样式"),
                            )
                            .when(self.active_sig_id.is_some() && !self.renaming_sig, |d| {
                                d.child(
                                    div()
                                        .id("btn-start-rename")
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(0x2563eb))
                                        .child("重命名")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.begin_rename_signature(window, cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .relative()
                            .h(px(76.0))
                            .w_full()
                            .rounded_md()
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
                                    .p_2()
                                    .child(sig_preview),
                            ),
                    )
                    .child(rename_row)
                    .child(sig_list_row)
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("btn-extract-sig")
                                    .label("拍照抠图向导")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_extraction_wizard(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("btn-import-png")
                                    .label("导入透明 PNG")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.import_transparent_png(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(rgb(0x64748b))
                                    .child("墨水颜色")
                                    .child(active_ink_name),
                            )
                            .child(swatches),
                    )
                    .child(self.render_slider_field(
                        "签名大小",
                        format!("{:.1}%", self.state.sig_scale_pct),
                        &self.scale_slider,
                    ))
                    .child(self.render_slider_field(
                        "旋转角度（可拖画布上方圆点自由旋转）",
                        format!("{:.0}°", self.state.sig_rotate_deg),
                        &self.rotate_slider,
                    ))
                    .child(
                        div().flex().items_center().gap_1p5().children(
                            [
                                ("rot-m90", "-90°", -90.0f32),
                                ("rot-0", "0°", 0.0),
                                ("rot-p90", "+90°", 90.0),
                                ("rot-180", "180°", 180.0),
                            ]
                            .into_iter()
                            .map(|(id, label, deg)| {
                                let active = (self.state.sig_rotate_deg - deg).abs() < 0.5;
                                div()
                                    .id(id)
                                    .cursor_pointer()
                                    .flex_1()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if active {
                                        rgb(0x2563eb)
                                    } else {
                                        rgb(0xe2e8f0)
                                    })
                                    .bg(if active { rgb(0xeff6ff) } else { rgb(0xf8fafc) })
                                    .text_center()
                                    .text_xs()
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active { rgb(0x1d4ed8) } else { rgb(0x475569) })
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.state.push_undo();
                                        this.state.sig_rotate_deg = deg;
                                        this.rebuild_signature_cache();
                                        this.sync_sliders(window, cx);
                                        this.save_preferences();
                                        cx.notify();
                                    }))
                            }),
                        ),
                    )
                    .child(self.render_slider_field(
                        "笔迹浓淡",
                        format!("{}%", (self.state.sig_opacity * 100.0).round() as i32),
                        &self.opacity_slider,
                    )),
            )
            // Card 2: Date & Remark
            .child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(0xf8fafc))
                    .border_1()
                    .border_color(rgb(0xe2e8f0))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x0f172a))
                                    .child("附加日期 / 备注"),
                            )
                            .child(
                                Switch::new("sw-date")
                                    .checked(self.state.show_date)
                                    .label("显示")
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.state.show_date = *checked;
                                        this.save_preferences();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(Input::new(&self.date_input))
                    .child(self.render_slider_field(
                        "日期字号",
                        format!("{:.1}%", self.state.date_size_pct),
                        &self.date_size_slider,
                    )),
            )
            // Card 3: Smart Locate & Shortcuts
            .child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(0xf8fafc))
                    .border_1()
                    .border_color(rgb(0xe2e8f0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x0f172a))
                                    .child("智能定位设置"),
                            )
                            .child(
                                Switch::new("sw-autolocate")
                                    .checked(self.config.auto_locate)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.config.auto_locate = *checked;
                                        let _ = this.storage.save_config(&this.config);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .child("我的姓名（可选，多人表格自动锁定所在行）"),
                    )
                    .child(Input::new(&self.user_name_input))
                    .child(
                        div()
                            .mt_1()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child("Ctrl+V：粘贴新单据并自动进格")
                            .child("Ctrl+Shift+C：一键复制高清成品图")
                            .child("Tab：切换多签字候选格 · Ctrl+Z：撤销")
                            .child("滚轮缩放 · 方向键 1px / Shift 10px 微调"),
                    ),
            )
    }

    fn render_slider_field(
        &self,
        label: &'static str,
        value_text: String,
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
                            .child(value_text),
                    ),
            )
            .child(Slider::new(slider))
    }
}

impl Focusable for SignDropApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SignDropApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep spring layout smoothly reflowing if window width changed while in MergePdf mode.
        if self.mode == AppMode::MergePdf && !self.merger.items.is_empty() {
            let keys = self.merger.active_card_keys();
            let layout = self.merger.layout();
            let needs_reflow = keys.iter().enumerate().any(|(idx, key)| {
                let (tx, ty) = layout.slot_pos(idx);
                self.merger
                    .springs
                    .get(key)
                    .is_some_and(|sp| (sp.x - tx).abs() > 0.5 || (sp.y - ty).abs() > 0.5)
            });
            if needs_reflow && !self.merger.anim_scheduled {
                self.ensure_merge_anim_loop(window, cx);
            }
        }

        let toast_el = self.toast.clone().map(|msg| {
            div()
                .absolute()
                .bottom_5()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px_4()
                        .py_2()
                        .rounded_lg()
                        .bg(rgb(0x0f172a))
                        .text_color(rgb(0xffffff))
                        .text_sm()
                        .child(msg),
                )
        });

        div()
            .key_context("SignDrop")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &PasteImage, window, cx| {
                this.paste_from_clipboard(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyResult, _, cx| {
                this.copy_result_to_clipboard(cx);
            }))
            .on_action(cx.listener(|this, _: &SavePng, window, cx| {
                this.save_result_png(window, cx);
            }))
            .on_action(cx.listener(|this, _: &UndoMove, window, cx| {
                if this.state.undo() {
                    this.rebuild_signature_cache();
                    this.sync_sliders(window, cx);
                    this.save_preferences();
                    this.show_toast("已撤销上一步位置调整", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CycleCandidate, window, cx| {
                this.cycle_candidate(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NudgeLeft, _, cx| this.nudge(-1.0, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeRight, _, cx| this.nudge(1.0, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeUp, _, cx| this.nudge(0.0, -1.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeDown, _, cx| this.nudge(0.0, 1.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeFastLeft, _, cx| this.nudge(-10.0, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeFastRight, _, cx| this.nudge(10.0, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeFastUp, _, cx| this.nudge(0.0, -10.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeFastDown, _, cx| this.nudge(0.0, 10.0, cx)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.handle_external_drop(paths.paths(), window, cx);
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xf1f5f9))
            .child(self.render_header(cx))
            .child(if self.mode == AppMode::Sign {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(self.render_stage(cx))
                    .child(self.render_sidebar(cx))
                    .into_any_element()
            } else {
                self.render_merge_workspace(cx).into_any_element()
            })
            .children(toast_el)
            .children(self.render_page_lightbox(cx))
            .children(self.wizard.clone())
    }
}

pub fn bind_shortcuts(cx: &mut App) {
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-v", PasteImage, Some("SignDrop")),
        KeyBinding::new("cmd-shift-c", CopyResult, Some("SignDrop")),
        KeyBinding::new("cmd-s", SavePng, Some("SignDrop")),
        KeyBinding::new("cmd-z", UndoMove, Some("SignDrop")),
    ]);

    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        KeyBinding::new("ctrl-v", PasteImage, Some("SignDrop")),
        KeyBinding::new("ctrl-shift-c", CopyResult, Some("SignDrop")),
        KeyBinding::new("ctrl-s", SavePng, Some("SignDrop")),
        KeyBinding::new("ctrl-z", UndoMove, Some("SignDrop")),
    ]);

    cx.bind_keys([
        KeyBinding::new("tab", CycleCandidate, Some("SignDrop")),
        KeyBinding::new("left", NudgeLeft, Some("SignDrop")),
        KeyBinding::new("right", NudgeRight, Some("SignDrop")),
        KeyBinding::new("up", NudgeUp, Some("SignDrop")),
        KeyBinding::new("down", NudgeDown, Some("SignDrop")),
        KeyBinding::new("shift-left", NudgeFastLeft, Some("SignDrop")),
        KeyBinding::new("shift-right", NudgeFastRight, Some("SignDrop")),
        KeyBinding::new("shift-up", NudgeFastUp, Some("SignDrop")),
        KeyBinding::new("shift-down", NudgeFastDown, Some("SignDrop")),
    ]);
}
