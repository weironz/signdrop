use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{
    base::Disableable as _,
    component::{
        button::{Button, ButtonVariants as _},
        switch::Switch,
    },
    prelude::FluentBuilder as _,
    *,
};
use image::imageops::FilterType;
use signdrop_core::{
    ImageCompression, PdfPageSizeMode, compose_document, encode_png, inspect_pdf_page_count,
    render_pdf_single_page, stamp_signature_on_pdf,
};
use signdrop_platform::{
    MergeFileKind, classify_merge_path, entry_from_memory_png, load_system_font_bytes,
    merge_page_queue_to_file, pick_folder, pick_merge_files, render_entry_hi_res, save_pdf_file,
    scan_paths_for_merge_pages, today_date_string,
};

use crate::app::{ActivePdfSignContext, AppMode, SignDropApp};
use crate::image_util::rgba_to_render_image;
use crate::merger::{
    CardSpring, MergeGranularity, MergeSortMode, MergeViewLayout, PageLightboxState,
    format_file_size,
};

impl SignDropApp {
    pub(crate) fn ensure_merge_anim_loop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.merger.anim_scheduled {
            return;
        }
        self.merger.anim_scheduled = true;
        let weak = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.merger.anim_scheduled = false;
                let still_moving = this.merger.step_physics(std::time::Instant::now());
                cx.notify();
                if still_moving {
                    this.ensure_merge_anim_loop(window, cx);
                }
            });
        });
    }

    pub(crate) fn pick_merge_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open || self.merger.scanning {
            return;
        }
        self.dialog_open = true;
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let folder = bg
                .spawn(async move { pick_folder("选择包含 PDF 与图片的文件夹") })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.dialog_open = false;
                if let Some(dir) = folder {
                    this.merger.last_source_dir = Some(dir.clone());
                    this.import_merge_paths(vec![dir], window, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn pick_merge_files_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open || self.merger.scanning {
            return;
        }
        self.dialog_open = true;
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let files = bg
                .spawn(async move { pick_merge_files("选择要合并的 PDF 或图片文件") })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.dialog_open = false;
                if !files.is_empty() {
                    if this.merger.last_source_dir.is_none()
                        && let Some(parent) = files[0].parent()
                    {
                        this.merger.last_source_dir = Some(parent.to_path_buf());
                    }
                    this.import_merge_paths(files, window, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn import_merge_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.merger.scanning {
            return;
        }
        self.merger.scanning = true;
        let recursive = self.merger.recursive;
        let bg = cx.background_executor().clone();
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let entries = bg
                .spawn(async move { scan_paths_for_merge_pages(&paths, recursive) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.merger.scanning = false;
                if entries.is_empty() {
                    this.show_toast("未找到支持的 PDF 或图片文件", cx);
                } else {
                    let added = this.merger.append_entries(entries);
                    if added == 0 {
                        this.show_toast("所选文件均已在队列中", cx);
                    } else {
                        let (pdf_n, img_n) = this.merger.unique_source_counts();
                        this.ensure_merge_anim_loop(window, cx);
                        this.show_toast(
                            format!(
                                "已纳管 {} 个文件（共 {} 页，新增 {added} 页）",
                                pdf_n + img_n,
                                this.merger.total_pages()
                            ),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_external_drop(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        // In Sign mode, dropping a single image or single PDF opens it directly for smart signing!
        if self.mode == AppMode::Sign
            && paths.len() == 1
            && paths[0].is_file()
            && classify_merge_path(&paths[0]).is_some()
        {
            self.load_document_path(paths[0].clone(), window, cx);
            return;
        }

        if paths.len() == 1 && paths[0].is_dir() {
            self.merger.last_source_dir = Some(paths[0].clone());
        } else if self.merger.last_source_dir.is_none()
            && let Some(parent) = paths[0].parent()
        {
            self.merger.last_source_dir = Some(parent.to_path_buf());
        }
        self.mode = AppMode::MergePdf;
        self.import_merge_paths(paths.to_vec(), window, cx);
    }

    pub(crate) fn add_signed_doc_to_merger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bg_img) = self.bg_raw.clone() else {
            return;
        };
        let sig_img = self.sig_raw.clone();
        let state = self.state.clone();
        let font = self.font_renderer.clone();
        let idx = self.merger.items.len() + 1;
        let name = format!("{idx:02}_已签名单据_{}.png", today_date_string());
        let bg = cx.background_executor().clone();

        cx.spawn_in(window, async move |this, cx| {
            let res = bg
                .spawn(async move {
                    let composed =
                        compose_document(&bg_img, sig_img.as_ref(), &state, font.as_ref());
                    let bytes = encode_png(&composed)?;
                    entry_from_memory_png(name, bytes)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(entry) => {
                    this.merger.append_entries(vec![entry]);
                    this.ensure_merge_anim_loop(window, cx);
                    this.show_toast(
                        format!(
                            "已加入 PDF 合并队列（当前共 {} 页）",
                            this.merger.total_pages()
                        ),
                        cx,
                    );
                    cx.notify();
                }
                Err(e) => this.show_toast(format!("加入合并队列失败: {e}"), cx),
            });
        })
        .detach();
    }

    pub(crate) fn export_merged_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open || self.merger.merging || self.merger.items.is_empty() {
            return;
        }
        let default_name = self.merger.default_export_name();
        let payloads = self.merger.build_payloads();
        let options = self.merger.options();
        self.dialog_open = true;
        let bg = cx.background_executor().clone();

        cx.spawn_in(window, async move |this, cx| {
            let out_path = bg.spawn(async move { save_pdf_file(&default_name) }).await;
            let Some(path) = out_path else {
                let _ = this.update(cx, |this, _| {
                    this.dialog_open = false;
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.dialog_open = false;
                this.merger.merging = true;
                cx.notify();
            });
            let bg2 = cx.background_executor().clone();
            let path_clone = path.clone();
            let result = bg2
                .spawn(async move { merge_page_queue_to_file(&payloads, options, &path_clone) })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.merger.merging = false;
                match result {
                    Ok(report) => {
                        this.show_toast(
                            format!(
                                "合并成功：共 {} 页（{}）已保存至 {}",
                                report.total_pages,
                                format_file_size(report.pdf_bytes.len() as u64),
                                path.display()
                            ),
                            cx,
                        );
                    }
                    Err(e) => this.show_toast(format!("合并 PDF 失败: {e:#}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ==================== PDF Page Lightbox (Click-to-Enlarge) ====================

    pub(crate) fn open_page_lightbox(
        &mut self,
        page_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = self
            .merger
            .items
            .iter()
            .find(|it| it.id == page_id)
            .cloned()
        else {
            return;
        };
        self.merger.lightbox_gen += 1;
        let gen_id = self.merger.lightbox_gen;
        let dims = card.effective_dims();
        self.merger.lightbox = Some(PageLightboxState {
            page_id,
            zoom: 1.0,
            hi_res_render: card.thumb_render.clone(),
            hi_res_dims: dims,
            loading: true,
            generation: gen_id,
        });
        cx.notify();

        let entry = card.entry;
        let rot = card.rotation_deg;
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = bg
                .spawn(async move { render_entry_hi_res(&entry, rot, 1400) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(ref mut lb) = this.merger.lightbox
                    && lb.generation == gen_id
                {
                    lb.loading = false;
                    if let Ok(hi) = res {
                        lb.hi_res_dims = (hi.width() as f32, hi.height() as f32);
                        lb.hi_res_render = Some(rgba_to_render_image(&hi));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn step_lightbox(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cur_id) = self.merger.lightbox.as_ref().map(|lb| lb.page_id) else {
            return;
        };
        let Some(pos) = self.merger.items.iter().position(|it| it.id == cur_id) else {
            return;
        };
        let next = pos as isize + delta;
        if next >= 0 && (next as usize) < self.merger.items.len() {
            let next_id = self.merger.items[next as usize].id;
            self.merger.selected_id = Some(next_id);
            self.open_page_lightbox(next_id, window, cx);
        }
    }

    // ==================== Smart Signing on PDF Pages ====================

    /// Load a PDF from disk directly into `智能签名` mode, rendering page 1 for OCR smart locating.
    pub(crate) fn load_pdf_for_signing(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "document.pdf".to_string());
        let bg = cx.background_executor().clone();
        self.show_toast(format!("正在解析 PDF「{file_name}」..."), cx);

        cx.spawn_in(window, async move |this, cx| {
            let loaded = bg
                .spawn(async move {
                    let bytes = std::fs::read(&path)?;
                    let count = inspect_pdf_page_count(&bytes)?;
                    let shared = Arc::new(bytes);
                    let cjk = load_system_font_bytes();
                    let rendered = render_pdf_single_page(shared.clone(), 0, 1600, cjk)?;
                    anyhow::Ok((shared, count, rendered.thumbnail))
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| match loaded {
                Ok((shared, page_count, page_img)) => {
                    this.active_pdf_sign = Some(ActivePdfSignContext {
                        file_name: file_name.clone(),
                        bytes: shared,
                        page_count,
                        current_page: 0,
                        linked_merge_page_id: None,
                        is_image_from_merge: false,
                    });
                    this.mode = AppMode::Sign;
                    this.load_document_image(page_img, window, cx);
                    this.show_toast(
                        format!(
                            "已载入 PDF「{file_name}」第 1 / {page_count} 页，正在智能识别签名位"
                        ),
                        cx,
                    );
                }
                Err(e) => this.show_toast(format!("打开 PDF 失败: {e:#}"), cx),
            });
        })
        .detach();
    }

    /// Open a specific page from the `PDF 合并` queue directly in `智能签名` mode so the user can
    /// auto-locate + stamp their signature and write it right back to the merge queue!
    pub(crate) fn send_merge_page_to_sign(
        &mut self,
        page_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = self
            .merger
            .items
            .iter()
            .find(|it| it.id == page_id)
            .cloned()
        else {
            return;
        };
        self.merger.lightbox = None;
        let bg = cx.background_executor().clone();

        match card.entry.kind {
            MergeFileKind::Pdf => {
                let entry = card.entry.clone();
                let page_index = entry.page_index;
                let file_name = entry.file_name.clone();
                let total_pages = entry.total_source_pages;
                self.show_toast(
                    format!(
                        "正在打开「{}」第 {} 页进行智能签名...",
                        entry.file_stem,
                        page_index + 1
                    ),
                    cx,
                );
                cx.spawn_in(window, async move |this, cx| {
                    let loaded = bg
                        .spawn(async move {
                            let shared = if let Some(mem) = entry.memory_pdf_bytes {
                                mem
                            } else if let Some(ref p) = entry.path {
                                Arc::new(std::fs::read(p)?)
                            } else {
                                anyhow::bail!("PDF 来源不可用");
                            };
                            let cjk = load_system_font_bytes();
                            let rendered =
                                render_pdf_single_page(shared.clone(), page_index, 1600, cjk)?;
                            anyhow::Ok((shared, rendered.thumbnail))
                        })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| match loaded {
                        Ok((shared, page_img)) => {
                            this.active_pdf_sign = Some(ActivePdfSignContext {
                                file_name,
                                bytes: shared,
                                page_count: total_pages,
                                current_page: page_index,
                                linked_merge_page_id: Some(page_id),
                                is_image_from_merge: false,
                            });
                            this.mode = AppMode::Sign;
                            this.load_document_image(page_img, window, cx);
                        }
                        Err(e) => this.show_toast(format!("加载 PDF 页面失败: {e:#}"), cx),
                    });
                })
                .detach();
            }
            MergeFileKind::Image => {
                let entry = card.entry.clone();
                let rot = card.rotation_deg;
                let file_name = entry.file_name.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let res = bg
                        .spawn(async move { render_entry_hi_res(&entry, rot, 2400) })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| match res {
                        Ok(img) => {
                            this.active_pdf_sign = Some(ActivePdfSignContext {
                                file_name,
                                bytes: Arc::new(Vec::new()),
                                page_count: 1,
                                current_page: 0,
                                linked_merge_page_id: Some(page_id),
                                is_image_from_merge: true,
                            });
                            this.mode = AppMode::Sign;
                            this.load_document_image(img, window, cx);
                        }
                        Err(e) => this.show_toast(format!("加载图片失败: {e:#}"), cx),
                    });
                })
                .detach();
            }
        }
    }

    pub(crate) fn switch_sign_pdf_page(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ref mut ctx) = self.active_pdf_sign else {
            return;
        };
        if ctx.is_image_from_merge {
            return;
        }
        let next = ctx.current_page as isize + delta;
        if next < 0 || (next as usize) >= ctx.page_count {
            return;
        }
        ctx.current_page = next as usize;
        let page_index = ctx.current_page;
        let total = ctx.page_count;
        let bytes = ctx.bytes.clone();
        let bg = cx.background_executor().clone();

        cx.spawn_in(window, async move |this, cx| {
            let res = bg
                .spawn(async move {
                    let cjk = load_system_font_bytes();
                    render_pdf_single_page(bytes, page_index, 1600, cjk)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(rendered) => {
                    this.load_document_image(rendered.thumbnail, window, cx);
                    this.show_toast(
                        format!(
                            "已切换至第 {} / {total} 页，正在智能识别签名位",
                            page_index + 1
                        ),
                        cx,
                    );
                }
                Err(e) => this.show_toast(format!("切换 PDF 页面失败: {e:#}"), cx),
            });
        })
        .detach();
    }

    /// Stamp current signature & optional date onto the active PDF page in memory (keeping vector quality),
    /// then either write back to the linked merge queue item or refresh the active PDF preview!
    pub(crate) fn apply_signature_to_active_pdf(
        &mut self,
        write_back_and_return: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ctx) = self.active_pdf_sign.clone() else {
            return;
        };
        let sig = self.sig_raw.clone();
        let state = self.state.clone();
        let font = self.font_renderer.clone();
        let bg_img = self.bg_raw.clone();
        let bg = cx.background_executor().clone();

        if ctx.is_image_from_merge {
            let Some(bg_raw) = bg_img else {
                return;
            };
            let Some(linked_id) = ctx.linked_merge_page_id else {
                return;
            };
            cx.spawn_in(window, async move |this, cx| {
                let res = bg
                    .spawn(async move {
                        let composed =
                            compose_document(&bg_raw, sig.as_ref(), &state, font.as_ref());
                        let png_bytes = encode_png(&composed)?;
                        let thumb = image::DynamicImage::ImageRgba8(composed)
                            .resize(360, 360, FilterType::Triangle)
                            .to_rgba8();
                        anyhow::Ok((png_bytes, thumb))
                    })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| match res {
                    Ok((png_bytes, thumb)) => {
                        this.merger
                            .apply_signed_update(linked_id, None, Some(png_bytes), thumb);
                        this.active_pdf_sign = None;
                        this.mode = AppMode::MergePdf;
                        this.ensure_merge_anim_loop(window, cx);
                        this.show_toast("已完成图片签名并回写至合并队列", cx);
                        cx.notify();
                    }
                    Err(e) => this.show_toast(format!("回写签名图片失败: {e:#}"), cx),
                });
            })
            .detach();
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let res = bg
                .spawn(async move {
                    let stamped = stamp_signature_on_pdf(
                        &ctx.bytes,
                        ctx.current_page,
                        sig.as_ref(),
                        &state,
                        font.as_ref(),
                    )?;
                    let shared = Arc::new(stamped);
                    let cjk = load_system_font_bytes();
                    let thumb =
                        render_pdf_single_page(shared.clone(), ctx.current_page, 360, cjk.clone())?
                            .thumbnail;
                    let hi_res =
                        render_pdf_single_page(shared.clone(), ctx.current_page, 1600, cjk)?
                            .thumbnail;
                    anyhow::Ok((shared, thumb, hi_res))
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok((shared_pdf, thumb, hi_res)) => {
                    if let Some(ref mut active) = this.active_pdf_sign {
                        active.bytes = shared_pdf.clone();
                    }
                    if let Some(linked_id) = ctx.linked_merge_page_id {
                        this.merger
                            .apply_signed_update(linked_id, Some(shared_pdf), None, thumb);
                    }
                    if write_back_and_return && ctx.linked_merge_page_id.is_some() {
                        this.active_pdf_sign = None;
                        this.mode = AppMode::MergePdf;
                        this.ensure_merge_anim_loop(window, cx);
                        this.show_toast("已无损盖章签字到 PDF 页面并回写至合并队列", cx);
                        cx.notify();
                    } else {
                        this.load_document_image(hi_res, window, cx);
                        this.show_toast(
                            format!(
                                "已将签名无损盖印到第 {} 页（可继续翻页签其他页，或点击保存 PDF）",
                                ctx.current_page + 1
                            ),
                            cx,
                        );
                    }
                }
                Err(e) => this.show_toast(format!("PDF 盖章签字失败: {e:#}"), cx),
            });
        })
        .detach();
    }

    /// Save the active PDF document with the current page's signature losslessly stamped on top!
    pub(crate) fn save_signed_pdf_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ctx) = self.active_pdf_sign.clone() else {
            return;
        };
        if ctx.is_image_from_merge || self.dialog_open {
            return;
        }
        let stem = std::path::Path::new(&ctx.file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let default_name = format!("{stem}_已签名.pdf");
        let sig = self.sig_raw.clone();
        let state = self.state.clone();
        let font = self.font_renderer.clone();
        self.dialog_open = true;
        let bg = cx.background_executor().clone();

        cx.spawn_in(window, async move |this, cx| {
            let out_path = bg.spawn(async move { save_pdf_file(&default_name) }).await;
            let Some(path) = out_path else {
                let _ = this.update(cx, |this, _| {
                    this.dialog_open = false;
                });
                return;
            };
            let _ = this.update(cx, |this, _| {
                this.dialog_open = false;
            });
            let bg2 = cx.background_executor().clone();
            let path_clone = path.clone();
            let res = bg2
                .spawn(async move {
                    let stamped = stamp_signature_on_pdf(
                        &ctx.bytes,
                        ctx.current_page,
                        sig.as_ref(),
                        &state,
                        font.as_ref(),
                    )?;
                    std::fs::write(&path_clone, &stamped)?;
                    anyhow::Ok(stamped.len())
                })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(len) => this.show_toast(
                    format!(
                        "已无损保存签名 PDF（{}）至 {}",
                        format_file_size(len as u64),
                        path.display()
                    ),
                    cx,
                ),
                Err(e) => this.show_toast(format!("保存签名 PDF 失败: {e:#}"), cx),
            });
        })
        .detach();
    }

    /// Banner displayed above the Sign canvas whenever a PDF (or linked Merge page) is open.
    pub(crate) fn render_sign_pdf_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ctx = self.active_pdf_sign.as_ref()?;
        let is_linked = ctx.linked_merge_page_id.is_some();
        let page_num = ctx.current_page + 1;
        let page_total = ctx.page_count;

        Some(
            div()
                .w_full()
                .px_4()
                .py_2()
                .bg(rgb(0xeff6ff))
                .border_b_1()
                .border_color(rgb(0xbfdbfe))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(rgb(0x2563eb))
                                .text_color(rgb(0xffffff))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if ctx.is_image_from_merge {
                                    "合并队列图片签名"
                                } else {
                                    "PDF 无损智能签名"
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0x1e3a8a))
                                .child(ctx.file_name.clone()),
                        )
                        .when(!ctx.is_image_from_merge && page_total > 1, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .ml_2()
                                    .child(
                                        Button::new("sign-pdf-prev")
                                            .label("◀ 上一页")
                                            .disabled(ctx.current_page == 0)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.switch_sign_pdf_page(-1, window, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0x1d4ed8))
                                            .child(format!("第 {page_num} / {page_total} 页")),
                                    )
                                    .child(
                                        Button::new("sign-pdf-next")
                                            .label("下一页 ▶")
                                            .disabled(page_num >= page_total)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.switch_sign_pdf_page(1, window, cx);
                                            })),
                                    ),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(!ctx.is_image_from_merge && !is_linked, |el| {
                            el.child(
                                Button::new("sign-pdf-stamp-page")
                                    .label("盖印当前页")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_signature_to_active_pdf(false, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("sign-pdf-save")
                                    .primary()
                                    .label("导出已签名 PDF")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_signed_pdf_dialog(window, cx);
                                    })),
                            )
                        })
                        .when(is_linked, |el| {
                            el.child(
                                Button::new("sign-pdf-writeback")
                                    .primary()
                                    .label("✓ 完成签名并回写合并队列")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_signature_to_active_pdf(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("sign-pdf-cancel-back")
                                    .label("返回合并队列")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.active_pdf_sign = None;
                                        this.mode = AppMode::MergePdf;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    // ==================== Merge Workspace (Files/Pages + Grid/List + Lightbox) ====================

    pub(crate) fn render_merge_workspace(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let left_panel = if self.merger.items.is_empty() {
            self.render_merge_empty_state(cx)
        } else {
            let file_groups = self.merger.file_groups();
            let file_count = file_groups.len();
            let page_count = self.merger.total_pages();
            let is_files = self.merger.granularity == MergeGranularity::Files;
            let is_grid = self.merger.view_layout == MergeViewLayout::Grid;

            let body = match (self.merger.granularity, self.merger.view_layout) {
                (MergeGranularity::Files, MergeViewLayout::Grid) => {
                    self.render_files_grid(&file_groups, cx)
                }
                (MergeGranularity::Files, MergeViewLayout::List) => {
                    self.render_files_list(&file_groups, cx)
                }
                (MergeGranularity::Pages, MergeViewLayout::Grid) => self.render_pages_grid(cx),
                (MergeGranularity::Pages, MergeViewLayout::List) => self.render_pages_list(cx),
            };

            let sort_pill = |id: &'static str, label: &'static str, mode: MergeSortMode| {
                let active = self.merger.sort_mode == mode;
                div()
                    .id(id)
                    .cursor_pointer()
                    .text_xs()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if active { rgb(0x2563eb) } else { rgb(0xe2e8f0) })
                    .bg(if active { rgb(0xeff6ff) } else { rgb(0xffffff) })
                    .text_color(if active { rgb(0x1d4ed8) } else { rgb(0x475569) })
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.merger.apply_sort(mode);
                        this.ensure_merge_anim_loop(window, cx);
                        cx.notify();
                    }))
            };

            let tier_switcher = div()
                .flex()
                .items_center()
                .p_0p5()
                .rounded_lg()
                .bg(rgb(0xf1f5f9))
                .border_1()
                .border_color(rgb(0xe2e8f0))
                .child(
                    div()
                        .id("tier-files")
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .font_weight(if is_files {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .bg(if is_files {
                            rgb(0xffffff)
                        } else {
                            rgb(0xf1f5f9)
                        })
                        .text_color(if is_files {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x64748b)
                        })
                        .child(format!("文件清单 ({file_count})"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.merger.set_granularity(MergeGranularity::Files);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("tier-pages")
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .font_weight(if !is_files {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .bg(if !is_files {
                            rgb(0xffffff)
                        } else {
                            rgb(0xf1f5f9)
                        })
                        .text_color(if !is_files {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x64748b)
                        })
                        .child(format!("单页拆分 ({page_count})"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.merger.set_granularity(MergeGranularity::Pages);
                            cx.notify();
                        })),
                );

            let view_switcher = div()
                .flex()
                .items_center()
                .p_0p5()
                .rounded_lg()
                .bg(rgb(0xf1f5f9))
                .border_1()
                .border_color(rgb(0xe2e8f0))
                .child(
                    div()
                        .id("layout-grid")
                        .cursor_pointer()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .font_weight(if is_grid {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .bg(if is_grid {
                            rgb(0xffffff)
                        } else {
                            rgb(0xf1f5f9)
                        })
                        .text_color(if is_grid {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x64748b)
                        })
                        .child("缩略图")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.merger.set_view_layout(MergeViewLayout::Grid);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("layout-list")
                        .cursor_pointer()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .font_weight(if !is_grid {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .bg(if !is_grid {
                            rgb(0xffffff)
                        } else {
                            rgb(0xf1f5f9)
                        })
                        .text_color(if !is_grid {
                            rgb(0x1d4ed8)
                        } else {
                            rgb(0x64748b)
                        })
                        .child("列表")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.merger.set_view_layout(MergeViewLayout::List);
                            cx.notify();
                        })),
                );

            div()
                .flex_1()
                .h_full()
                .min_w_0()
                .flex()
                .flex_col()
                .bg(rgb(0xf3f5f8))
                .child(
                    div()
                        .w_full()
                        .px_4()
                        .py_2()
                        .bg(rgb(0xffffff))
                        .border_b_1()
                        .border_color(rgb(0xe2e8f0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(tier_switcher)
                                .child(view_switcher),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(sort_pill(
                                    "sort-name-asc",
                                    "文件名 ↑",
                                    MergeSortMode::NameAsc,
                                ))
                                .child(sort_pill(
                                    "sort-name-desc",
                                    "文件名 ↓",
                                    MergeSortMode::NameDesc,
                                ))
                                .child(sort_pill("sort-mtime", "时间", MergeSortMode::ModifiedAsc))
                                .child(sort_pill(
                                    "sort-pdf-first",
                                    "先PDF",
                                    MergeSortMode::PdfFirst,
                                ))
                                .when(is_grid, |el| {
                                    el.child(div().w(px(1.0)).h(px(18.0)).mx_1().bg(rgb(0xe2e8f0)))
                                        .child(Button::new("grid-zoom-out").label("−").on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.merger.zoom_cards(-24.0);
                                                this.ensure_merge_anim_loop(window, cx);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(Button::new("grid-zoom-in").label("+").on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.merger.zoom_cards(24.0);
                                                this.ensure_merge_anim_loop(window, cx);
                                                cx.notify();
                                            }),
                                        ))
                                }),
                        ),
                )
                .child(body)
                .into_any_element()
        };

        let right_sidebar = self.render_merge_sidebar(cx);

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row()
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.merger.update_pointer_move(ev.position) {
                    this.ensure_merge_anim_loop(window, cx);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.merger.finish_pointer_release() {
                        this.ensure_merge_anim_loop(window, cx);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.merger.finish_pointer_release() {
                        this.ensure_merge_anim_loop(window, cx);
                    }
                    cx.notify();
                }),
            )
            .child(left_panel)
            .child(right_sidebar)
    }

    fn render_merge_empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .p_8()
            .child(
                div()
                    .w(px(560.0))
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
                            .child("拖入文件夹，纳管多个 PDF 与图片并自由编排"),
                    )
                    .child(div().text_sm().text_color(rgb(0x64748b)).child(
                        "先按文件清单管理，一键拆分为单页网格；支持放大预览、单页签字与弹簧拖拽排序",
                    ))
                    .child(
                        div()
                            .mt_3()
                            .flex()
                            .gap_3()
                            .child(
                                Button::new("empty-merge-folder")
                                    .primary()
                                    .label(if self.merger.scanning {
                                        "扫描渲染中..."
                                    } else {
                                        "选择文件夹"
                                    })
                                    .disabled(self.merger.scanning)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_merge_folder_dialog(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("empty-merge-files")
                                    .label("添加 PDF / 图片")
                                    .disabled(self.merger.scanning)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_merge_files_dialog(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Files-level Thumbnail Grid (with Quiet.md 120fps spring drag-to-reorder entire files!)
    fn render_files_grid(
        &self,
        groups: &[crate::merger::FileGroupSummary],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.merger.layout();
        let active_drag_key = self.merger.active_drag_key();
        let elevated_key = self.merger.elevated_card_key();
        let selected_group = self.merger.selected_group_key.as_deref();

        let drop_placeholder = active_drag_key.and_then(|drag_key| {
            let idx = groups.iter().position(|g| g.group_id == drag_key)?;
            let (sx, sy) = layout.slot_pos(idx);
            Some(render_drop_slot(
                sx,
                sy,
                layout.card_w,
                layout.card_h,
                format!("文件位 {:02}", idx + 1),
            ))
        });

        let mut normal_cards = Vec::with_capacity(groups.len());
        let mut top_card = None;

        for (idx, grp) in groups.iter().enumerate() {
            let (slot_x, slot_y) = layout.slot_pos(idx);
            let sp = self
                .merger
                .springs
                .get(&grp.group_id)
                .copied()
                .unwrap_or_else(|| CardSpring::at(slot_x, slot_y));

            let is_selected = selected_group == Some(grp.group_key.as_str());
            let is_dragging = active_drag_key == Some(grp.group_id);
            let is_elevated = elevated_key == Some(grp.group_id);
            let gid = grp.group_id;
            let gkey = grp.group_key.clone();
            let first_pid = grp.first_page_id;

            let w = layout.card_w * sp.scale;
            let h = layout.card_h * sp.scale;
            let x = sp.x - (w - layout.card_w) * 0.5;
            let y = sp.y - (h - layout.card_h) * 0.5;
            let (paper_w, paper_h) =
                fit_paper_box(w - 18.0, layout.thumb_h * sp.scale - 14.0, grp.cover_dims);

            let badge_text = if grp.kind == MergeFileKind::Pdf {
                format!("PDF · {} 页", grp.page_count)
            } else {
                "图片 · 1 页".to_string()
            };
            let sub_line = format!("{badge_text} · {}", format_file_size(grp.size_bytes));

            let gkey_press = gkey.clone();
            let gkey_rot = gkey.clone();
            let gkey_del = gkey.clone();

            let card_el = div()
                .id(("file-grid-card", gid))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .rounded_xl()
                .overflow_hidden()
                .bg(if is_selected || is_dragging {
                    rgb(0xeff6ff)
                } else {
                    rgb(0xffffff)
                })
                .border_2()
                .border_color(if is_dragging {
                    rgb(0x2563eb)
                } else if is_selected {
                    rgb(0x3b82f6)
                } else {
                    rgb(0xe2e8f0)
                })
                .shadow(card_elevation_shadows(sp.lift))
                .cursor(if is_dragging {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
                .flex()
                .flex_col()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        if ev.click_count >= 2 {
                            this.open_page_lightbox(first_pid, window, cx);
                            return;
                        }
                        this.merger
                            .begin_card_press(gid, Some(gkey_press.clone()), ev.position);
                        this.ensure_merge_anim_loop(window, cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_2()
                        .child(render_paper_sheet(
                            paper_w,
                            paper_h,
                            grp.cover_thumb.clone(),
                            grp.error.clone(),
                        ))
                        .child(
                            div()
                                .absolute()
                                .top_1p5()
                                .left_1p5()
                                .px_1p5()
                                .py_0p5()
                                .rounded_md()
                                .bg(if is_selected || is_dragging {
                                    rgba(0x2563ebe6)
                                } else {
                                    rgba(0x0f172ab8)
                                })
                                .text_color(rgb(0xffffff))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{:02}", idx + 1)),
                        )
                        .when(grp.page_count > 1, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .bottom_1p5()
                                    .left_1p5()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(rgba(0x1e3a8ad9))
                                    .text_color(rgb(0xffffff))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("{} 页", grp.page_count)),
                            )
                        })
                        .when(!is_dragging, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .top_1p5()
                                    .right_1p5()
                                    .flex()
                                    .items_center()
                                    .gap_0p5()
                                    .p_0p5()
                                    .rounded_md()
                                    .bg(rgba(0xffffffeb))
                                    .border_1()
                                    .border_color(rgb(0xe2e8f0))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .child(card_icon_btn(
                                        ("fg-zoom", gid),
                                        "🔍",
                                        cx.listener(move |this, _, window, cx| {
                                            this.open_page_lightbox(first_pid, window, cx);
                                        }),
                                    ))
                                    .child(card_icon_btn(
                                        ("fg-sign", gid),
                                        "✍",
                                        cx.listener(move |this, _, window, cx| {
                                            this.send_merge_page_to_sign(first_pid, window, cx);
                                        }),
                                    ))
                                    .child(card_icon_btn(
                                        ("fg-rot", gid),
                                        "↷",
                                        cx.listener(move |this, _, _, cx| {
                                            this.merger.rotate_file_group(&gkey_rot, 90);
                                            cx.notify();
                                        }),
                                    ))
                                    .child(card_del_btn(
                                        ("fg-del", gid),
                                        cx.listener(move |this, _, window, cx| {
                                            this.merger.delete_file_group(&gkey_del);
                                            this.ensure_merge_anim_loop(window, cx);
                                            cx.notify();
                                        }),
                                    )),
                            )
                        }),
                )
                .child(render_card_caption(
                    &grp.file_stem,
                    &sub_line,
                    is_selected || is_dragging,
                ))
                .into_any_element();

            if is_elevated {
                top_card = Some(card_el);
            } else {
                normal_cards.push(card_el);
            }
        }

        self.wrap_spring_grid_canvas(layout.content_h, drop_placeholder, normal_cards, top_card)
    }

    /// Files-level List View
    fn render_files_list(
        &self,
        groups: &[crate::merger::FileGroupSummary],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.merger.layout();
        let total = groups.len();
        let active_drag_key = self.merger.active_drag_key();
        let elevated_key = self.merger.elevated_card_key();
        let selected_group = self.merger.selected_group_key.as_deref();

        let drop_placeholder = active_drag_key.and_then(|drag_key| {
            let idx = groups.iter().position(|g| g.group_id == drag_key)?;
            let (sx, sy) = layout.slot_pos(idx);
            Some(render_drop_slot(
                sx,
                sy,
                layout.card_w,
                layout.card_h,
                format!("放置于第 {:02} 位", idx + 1),
            ))
        });

        let mut normal_rows = Vec::with_capacity(groups.len());
        let mut top_row = None;

        for (idx, grp) in groups.iter().enumerate() {
            let (slot_x, slot_y) = layout.slot_pos(idx);
            let sp = self
                .merger
                .springs
                .get(&grp.group_id)
                .copied()
                .unwrap_or_else(|| CardSpring::at(slot_x, slot_y));

            let is_selected = selected_group == Some(grp.group_key.as_str());
            let is_dragging = active_drag_key == Some(grp.group_id);
            let is_elevated = elevated_key == Some(grp.group_id);

            let gid = grp.group_id;
            let gkey_press = grp.group_key.clone();
            let gkey_rot = grp.group_key.clone();
            let gkey_del = grp.group_key.clone();
            let first_pid = grp.first_page_id;
            let meta = format!(
                "{} · {} 页 · {}",
                if grp.kind == MergeFileKind::Pdf {
                    "PDF"
                } else {
                    "图片"
                },
                grp.page_count,
                format_file_size(grp.size_bytes)
            );

            let w = layout.card_w * sp.scale;
            let h = layout.card_h * sp.scale;
            let x = sp.x - (w - layout.card_w) * 0.5;
            let y = sp.y - (h - layout.card_h) * 0.5;

            let row_el = div()
                .id(("file-list-row", gid))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .px_3()
                .rounded_lg()
                .bg(if is_dragging {
                    rgb(0xeff6ff)
                } else if is_selected {
                    rgb(0xf8fafc)
                } else {
                    rgb(0xffffff)
                })
                .border_1()
                .border_color(if is_dragging {
                    rgb(0x2563eb)
                } else if is_selected {
                    rgb(0x93c5fd)
                } else {
                    rgb(0xe2e8f0)
                })
                .shadow(card_elevation_shadows(sp.lift))
                .cursor(if is_dragging {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        if ev.click_count >= 2 {
                            this.open_page_lightbox(first_pid, window, cx);
                            return;
                        }
                        this.merger
                            .begin_card_press(gid, Some(gkey_press.clone()), ev.position);
                        this.ensure_merge_anim_loop(window, cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(if is_dragging {
                                    rgb(0x2563eb)
                                } else {
                                    rgb(0x94a3b8)
                                })
                                .child("⋮⋮"),
                        )
                        .child(
                            div()
                                .w(px(22.0))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(if is_dragging {
                                    rgb(0x1d4ed8)
                                } else {
                                    rgb(0x94a3b8)
                                })
                                .child(format!("{:02}", idx + 1)),
                        )
                        .child(render_mini_thumb(grp.cover_thumb.clone(), grp.kind))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0x0f172a))
                                        .truncate()
                                        .child(grp.file_name.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div().text_xs().text_color(rgb(0x64748b)).child(meta),
                                        )
                                        .when(grp.any_signed, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(rgb(0xecfdf5))
                                                    .text_color(rgb(0x047857))
                                                    .child("已签名"),
                                            )
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(grp.page_count > 1, |el| {
                            el.child(Button::new(("fl-split", gid)).label("拆页").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.merger.set_granularity(MergeGranularity::Pages);
                                    cx.notify();
                                }),
                            ))
                        })
                        .child(
                            Button::new(("fl-zoom", gid))
                                .label("🔍")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_page_lightbox(first_pid, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("fl-sign", gid))
                                .label("✍")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.send_merge_page_to_sign(first_pid, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("fl-up", gid))
                                .label("↑")
                                .disabled(idx == 0)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.merger.move_file_group_indices(idx, idx - 1);
                                    this.ensure_merge_anim_loop(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("fl-down", gid))
                                .label("↓")
                                .disabled(idx + 1 >= total)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.merger.move_file_group_indices(idx, idx + 1);
                                    this.ensure_merge_anim_loop(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("fl-rot", gid))
                                .label("↷")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.merger.rotate_file_group(&gkey_rot, 90);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("fl-del", gid))
                                .label("✕")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.merger.delete_file_group(&gkey_del);
                                    this.ensure_merge_anim_loop(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element();

            if is_elevated {
                top_row = Some(row_el);
            } else {
                normal_rows.push(row_el);
            }
        }

        self.wrap_spring_grid_canvas(layout.content_h, drop_placeholder, normal_rows, top_row)
    }

    /// Pages-level Thumbnail Grid (PDF Arranger + Quiet.md 120fps spring drag + double-click zoom + per-page sign)
    fn render_pages_grid(&self, cx: &mut Context<Self>) -> AnyElement {
        let layout = self.merger.layout();
        let active_drag_key = self.merger.active_drag_key();
        let elevated_key = self.merger.elevated_card_key();
        let selected_id = self.merger.selected_id;

        let drop_placeholder = active_drag_key.and_then(|drag_id| {
            let idx = self.merger.items.iter().position(|it| it.id == drag_id)?;
            let (sx, sy) = layout.slot_pos(idx);
            Some(render_drop_slot(
                sx,
                sy,
                layout.card_w,
                layout.card_h,
                format!("放置于第 {} 页", idx + 1),
            ))
        });

        let mut normal_cards = Vec::with_capacity(self.merger.items.len());
        let mut top_card = None;

        for (idx, item) in self.merger.items.iter().enumerate() {
            let (slot_x, slot_y) = layout.slot_pos(idx);
            let sp = self
                .merger
                .springs
                .get(&item.id)
                .copied()
                .unwrap_or_else(|| CardSpring::at(slot_x, slot_y));

            let is_selected = selected_id == Some(item.id);
            let is_dragging = active_drag_key == Some(item.id);
            let is_elevated = elevated_key == Some(item.id);
            let item_id = item.id;

            let w = layout.card_w * sp.scale;
            let h = layout.card_h * sp.scale;
            let x = sp.x - (w - layout.card_w) * 0.5;
            let y = sp.y - (h - layout.card_h) * 0.5;
            let (paper_w, paper_h) = fit_paper_box(
                w - 18.0,
                layout.thumb_h * sp.scale - 14.0,
                item.effective_dims(),
            );

            let mut page_sub = if item.entry.total_source_pages > 1 {
                format!(
                    "页面 {} / {}",
                    item.entry.page_index + 1,
                    item.entry.total_source_pages
                )
            } else {
                format!("页面 {}", item.entry.page_index + 1)
            };
            if item.rotation_deg != 0 {
                page_sub.push_str(&format!(" · {}°", item.rotation_deg));
            }
            if item.signed {
                page_sub.push_str(" · 已签");
            }

            let card_el = div()
                .id(("merge-page-card", item_id))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .rounded_xl()
                .overflow_hidden()
                .bg(if is_selected || is_dragging {
                    rgb(0xeff6ff)
                } else {
                    rgb(0xffffff)
                })
                .border_2()
                .border_color(if is_dragging {
                    rgb(0x2563eb)
                } else if is_selected {
                    rgb(0x3b82f6)
                } else {
                    rgb(0xe2e8f0)
                })
                .shadow(card_elevation_shadows(sp.lift))
                .cursor(if is_dragging {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
                .flex()
                .flex_col()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        if ev.click_count >= 2 {
                            this.open_page_lightbox(item_id, window, cx);
                            return;
                        }
                        this.merger.begin_card_press(item_id, None, ev.position);
                        this.ensure_merge_anim_loop(window, cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_2()
                        .child(render_paper_sheet(
                            paper_w,
                            paper_h,
                            item.thumb_render.clone(),
                            item.entry.inspect_error.clone(),
                        ))
                        .child(
                            div()
                                .absolute()
                                .top_1p5()
                                .left_1p5()
                                .px_1p5()
                                .py_0p5()
                                .rounded_md()
                                .bg(if is_selected || is_dragging {
                                    rgba(0x2563ebe6)
                                } else {
                                    rgba(0x0f172ab8)
                                })
                                .text_color(rgb(0xffffff))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{:02}", idx + 1)),
                        )
                        .when(item.signed, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .bottom_1p5()
                                    .left_1p5()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(rgba(0x059669e6))
                                    .text_color(rgb(0xffffff))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("已签"),
                            )
                        })
                        .when(!is_dragging, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .top_1p5()
                                    .right_1p5()
                                    .flex()
                                    .items_center()
                                    .gap_0p5()
                                    .p_0p5()
                                    .rounded_md()
                                    .bg(rgba(0xffffffeb))
                                    .border_1()
                                    .border_color(rgb(0xe2e8f0))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .child(card_icon_btn(
                                        ("pg-zoom", item_id),
                                        "🔍",
                                        cx.listener(move |this, _, window, cx| {
                                            this.open_page_lightbox(item_id, window, cx);
                                        }),
                                    ))
                                    .child(card_icon_btn(
                                        ("pg-sign", item_id),
                                        "✍",
                                        cx.listener(move |this, _, window, cx| {
                                            this.send_merge_page_to_sign(item_id, window, cx);
                                        }),
                                    ))
                                    .child(card_icon_btn(
                                        ("pg-rot", item_id),
                                        "↷",
                                        cx.listener(move |this, _, _, cx| {
                                            this.merger.rotate_page_by_id(item_id, 90);
                                            cx.notify();
                                        }),
                                    ))
                                    .child(card_del_btn(
                                        ("pg-del", item_id),
                                        cx.listener(move |this, _, window, cx| {
                                            this.merger.delete_page_by_id(item_id);
                                            this.ensure_merge_anim_loop(window, cx);
                                            cx.notify();
                                        }),
                                    )),
                            )
                        }),
                )
                .child(render_card_caption(
                    &item.entry.file_stem,
                    &page_sub,
                    is_selected || is_dragging,
                ))
                .into_any_element();

            if is_elevated {
                top_card = Some(card_el);
            } else {
                normal_cards.push(card_el);
            }
        }

        self.wrap_spring_grid_canvas(layout.content_h, drop_placeholder, normal_cards, top_card)
    }

    /// Pages-level List View (with Quiet.md 120fps spring drag-to-reorder!)
    fn render_pages_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let layout = self.merger.layout();
        let total = self.merger.items.len();
        let active_drag_key = self.merger.active_drag_key();
        let elevated_key = self.merger.elevated_card_key();
        let selected_id = self.merger.selected_id;

        let drop_placeholder = active_drag_key.and_then(|drag_id| {
            let idx = self.merger.items.iter().position(|it| it.id == drag_id)?;
            let (sx, sy) = layout.slot_pos(idx);
            Some(render_drop_slot(
                sx,
                sy,
                layout.card_w,
                layout.card_h,
                format!("放置于第 {} 页", idx + 1),
            ))
        });

        let mut normal_rows = Vec::with_capacity(self.merger.items.len());
        let mut top_row = None;

        for (idx, item) in self.merger.items.iter().enumerate() {
            let (slot_x, slot_y) = layout.slot_pos(idx);
            let sp = self
                .merger
                .springs
                .get(&item.id)
                .copied()
                .unwrap_or_else(|| CardSpring::at(slot_x, slot_y));

            let is_selected = selected_id == Some(item.id);
            let is_dragging = active_drag_key == Some(item.id);
            let is_elevated = elevated_key == Some(item.id);

            let item_id = item.id;
            let meta = format!(
                "{} · 第 {} / {} 页 · {}",
                if item.entry.kind == MergeFileKind::Pdf {
                    "PDF"
                } else {
                    "图片"
                },
                item.entry.page_index + 1,
                item.entry.total_source_pages,
                format_file_size(item.entry.size_bytes)
            );

            let w = layout.card_w * sp.scale;
            let h = layout.card_h * sp.scale;
            let x = sp.x - (w - layout.card_w) * 0.5;
            let y = sp.y - (h - layout.card_h) * 0.5;

            let row_el = div()
                .id(("page-list-row", item_id))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .px_3()
                .rounded_lg()
                .bg(if is_dragging {
                    rgb(0xeff6ff)
                } else if is_selected {
                    rgb(0xf8fafc)
                } else {
                    rgb(0xffffff)
                })
                .border_1()
                .border_color(if is_dragging {
                    rgb(0x2563eb)
                } else if is_selected {
                    rgb(0x93c5fd)
                } else {
                    rgb(0xe2e8f0)
                })
                .shadow(card_elevation_shadows(sp.lift))
                .cursor(if is_dragging {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        if ev.click_count >= 2 {
                            this.open_page_lightbox(item_id, window, cx);
                            return;
                        }
                        this.merger.begin_card_press(item_id, None, ev.position);
                        this.ensure_merge_anim_loop(window, cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(if is_dragging {
                                    rgb(0x2563eb)
                                } else {
                                    rgb(0x94a3b8)
                                })
                                .child("⋮⋮"),
                        )
                        .child(
                            div()
                                .w(px(22.0))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(if is_dragging {
                                    rgb(0x1d4ed8)
                                } else {
                                    rgb(0x94a3b8)
                                })
                                .child(format!("{:02}", idx + 1)),
                        )
                        .child(render_mini_thumb(
                            item.thumb_render.clone(),
                            item.entry.kind,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0x0f172a))
                                        .truncate()
                                        .child(item.entry.file_name.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div().text_xs().text_color(rgb(0x64748b)).child(meta),
                                        )
                                        .when(item.rotation_deg != 0, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(rgb(0xfef3c7))
                                                    .text_color(rgb(0x92400e))
                                                    .child(format!("旋转 {}°", item.rotation_deg)),
                                            )
                                        })
                                        .when(item.signed, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(rgb(0xecfdf5))
                                                    .text_color(rgb(0x047857))
                                                    .child("已签名"),
                                            )
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(Button::new(("pl-zoom", item_id)).label("放大").on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.open_page_lightbox(item_id, window, cx);
                            }),
                        ))
                        .child(Button::new(("pl-sign", item_id)).label("签名").on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.send_merge_page_to_sign(item_id, window, cx);
                            }),
                        ))
                        .child(
                            Button::new(("pl-up", item_id))
                                .label("↑")
                                .disabled(idx == 0)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.merger.move_page_step(item_id, -1);
                                    this.ensure_merge_anim_loop(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("pl-down", item_id))
                                .label("↓")
                                .disabled(idx + 1 >= total)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.merger.move_page_step(item_id, 1);
                                    this.ensure_merge_anim_loop(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("pl-rot", item_id))
                                .label("↷")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.merger.rotate_page_by_id(item_id, 90);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("pl-del", item_id))
                                .label("✕")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.merger.delete_page_by_id(item_id);
                                    this.ensure_merge_anim_loop(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element();

            if is_elevated {
                top_row = Some(row_el);
            } else {
                normal_rows.push(row_el);
            }
        }

        self.wrap_spring_grid_canvas(layout.content_h, drop_placeholder, normal_rows, top_row)
    }

    fn wrap_spring_grid_canvas(
        &self,
        content_h: f32,
        drop_placeholder: Option<Div>,
        normal_cards: Vec<AnyElement>,
        top_card: Option<AnyElement>,
    ) -> AnyElement {
        let bounds_slot = self.merger.grid_bounds.clone();
        let bounds_measurer = canvas(
            move |bounds, _, _| {
                bounds_slot.set(Some(bounds));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        div()
            .id("merge-grid-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(content_h))
                    .child(bounds_measurer)
                    .children(drop_placeholder)
                    .children(normal_cards)
                    .children(top_card),
            )
            .into_any_element()
    }

    fn render_merge_sidebar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let page_size_btn = |id: &'static str, label: &'static str, mode: PdfPageSizeMode| {
            let active = self.merger.page_size == mode;
            div()
                .id(id)
                .cursor_pointer()
                .w_full()
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(if active { rgb(0x2563eb) } else { rgb(0xe2e8f0) })
                .bg(if active { rgb(0xeff6ff) } else { rgb(0xf8fafc) })
                .text_xs()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { rgb(0x1d4ed8) } else { rgb(0x334155) })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.merger.page_size = mode;
                    cx.notify();
                }))
        };

        let comp_btn = |id: &'static str, label: &'static str, mode: ImageCompression| {
            let active = self.merger.compression == mode;
            div()
                .id(id)
                .cursor_pointer()
                .w_full()
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(if active { rgb(0x2563eb) } else { rgb(0xe2e8f0) })
                .bg(if active { rgb(0xeff6ff) } else { rgb(0xf8fafc) })
                .text_xs()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { rgb(0x1d4ed8) } else { rgb(0x334155) })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.merger.compression = mode;
                    cx.notify();
                }))
        };

        let (pdf_src_count, img_src_count) = self.merger.unique_source_counts();
        let can_export = !self.merger.items.is_empty() && !self.merger.merging;

        div()
            .id("merge-sidebar-scroll")
            .w(px(300.0))
            .h_full()
            .bg(rgb(0xffffff))
            .border_l_1()
            .border_color(rgb(0xe2e8f0))
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(0xf1f5f9))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x0f172a))
                            .child("导入设置"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(0x475569)).child("扫描子文件夹"))
                            .child(
                                Switch::new("sw-merge-recursive")
                                    .checked(self.merger.recursive)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.merger.recursive = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("sb-merge-folder")
                                    .label("选择文件夹")
                                    .disabled(self.merger.scanning)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_merge_folder_dialog(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("sb-merge-files")
                                    .label("添加文件")
                                    .disabled(self.merger.scanning)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_merge_files_dialog(window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(0xf1f5f9))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x0f172a))
                            .child("图片页面尺寸"),
                    )
                    .child(page_size_btn("opt-size-a4", "A4 自动横竖版居中（推荐）", PdfPageSizeMode::FitA4Auto))
                    .child(page_size_btn("opt-size-orig", "按图片原图尺寸直接成页", PdfPageSizeMode::OriginalImage)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(0xf1f5f9))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x0f172a))
                            .child("画质与体积"),
                    )
                    .child(comp_btn("opt-comp-smart", "智能平衡（JPG 零损，大扫描优化）", ImageCompression::Smart))
                    .child(comp_btn("opt-comp-lossless", "完全无损（JPG 直出，PNG Flate）", ImageCompression::Lossless)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x0f172a))
                            .child("合并概览"),
                    )
                    .child(
                        div()
                            .p_3()
                            .rounded_lg()
                            .bg(rgb(0xf8fafc))
                            .border_1()
                            .border_color(rgb(0xe2e8f0))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_xs()
                            .text_color(rgb(0x475569))
                            .child(format!("纳管文件：{} 个（{} PDF + {} 图）", pdf_src_count + img_src_count, pdf_src_count, img_src_count))
                            .child(format!("合并总页数：{} 页", self.merger.total_pages())),
                    )
                    .child(
                        Button::new("sb-merge-export")
                            .primary()
                            .label(if self.merger.merging { "正在合并导出..." } else { "一键合并导出 PDF" })
                            .disabled(!can_export)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.export_merged_pdf(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .child("技巧：双击卡片或点 🔍 可放大预览；点 ✍ 可直接对 PDF 单页智能识别签字位并无损盖章。"),
                    ),
            )
    }

    /// Fullscreen Lightbox overlay when enlarging a single page.
    pub(crate) fn render_page_lightbox(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lb = self.merger.lightbox.as_ref()?;
        let pos = self
            .merger
            .items
            .iter()
            .position(|it| it.id == lb.page_id)?;
        let item = &self.merger.items[pos];
        let total = self.merger.items.len();
        let page_id = lb.page_id;

        let base_fit = 560.0f32;
        let (dw, dh) = lb.hi_res_dims;
        let longest = dw.max(dh).max(1.0);
        let view_w = (dw / longest * base_fit * lb.zoom).max(160.0);
        let view_h = (dh / longest * base_fit * lb.zoom).max(160.0);

        Some(
            div()
                .id("page-lightbox-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x0f172acc))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.merger.lightbox = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(920.0))
                        .max_w_full()
                        .h_full()
                        .max_h(px(720.0))
                        .rounded_xl()
                        .bg(rgb(0xffffff))
                        .border_1()
                        .border_color(rgb(0x334155))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .px_4()
                                .py_3()
                                .bg(rgb(0xf8fafc))
                                .border_b_1()
                                .border_color(rgb(0xe2e8f0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(0x0f172a))
                                                .truncate()
                                                .child(item.entry.file_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(rgb(0xeff6ff))
                                                .text_color(rgb(0x1d4ed8))
                                                .child(format!("第 {} / {total} 页", pos + 1)),
                                        )
                                        .when(lb.loading, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(0x64748b))
                                                    .child("高清渲染中..."),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(Button::new("lb-zoom-out").label("−").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                if let Some(ref mut l) = this.merger.lightbox {
                                                    l.zoom = (l.zoom - 0.25).clamp(0.5, 3.0);
                                                    cx.notify();
                                                }
                                            }),
                                        ))
                                        .child(
                                            div()
                                                .w(px(44.0))
                                                .text_center()
                                                .text_xs()
                                                .text_color(rgb(0x475569))
                                                .child(format!(
                                                    "{}%",
                                                    (lb.zoom * 100.0).round() as i32
                                                )),
                                        )
                                        .child(Button::new("lb-zoom-in").label("+").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                if let Some(ref mut l) = this.merger.lightbox {
                                                    l.zoom = (l.zoom + 0.25).clamp(0.5, 3.0);
                                                    cx.notify();
                                                }
                                            }),
                                        ))
                                        .child(Button::new("lb-rot").label("↷ 90°").on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.merger.rotate_page_by_id(page_id, 90);
                                                this.open_page_lightbox(page_id, window, cx);
                                            }),
                                        ))
                                        .child(
                                            Button::new("lb-sign")
                                                .primary()
                                                .label("✍ 签这一页")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.send_merge_page_to_sign(
                                                            page_id, window, cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(Button::new("lb-close").label("关闭").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.merger.lightbox = None;
                                                cx.notify();
                                            }),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .id("lb-body-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .bg(rgb(0xe2e8f0))
                                .overflow_scroll()
                                .flex()
                                .items_center()
                                .justify_center()
                                .p_6()
                                .child(
                                    div()
                                        .w(px(view_w))
                                        .h(px(view_h))
                                        .bg(rgb(0xffffff))
                                        .border_1()
                                        .border_color(rgb(0x94a3b8))
                                        .shadow(card_elevation_shadows(0.75))
                                        .when_some(lb.hi_res_render.clone(), |el, r| {
                                            el.child(img(r).size_full())
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .px_4()
                                .py_2p5()
                                .bg(rgb(0xf8fafc))
                                .border_t_1()
                                .border_color(rgb(0xe2e8f0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    Button::new("lb-prev")
                                        .label("◀ 上一页")
                                        .disabled(pos == 0)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.step_lightbox(-1, window, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x64748b))
                                        .child("点击空白遮罩关闭 · 支持高清缩放与直接跳转智能签名"),
                                )
                                .child(
                                    Button::new("lb-next")
                                        .label("下一页 ▶")
                                        .disabled(pos + 1 >= total)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.step_lightbox(1, window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn fit_paper_box(box_w: f32, box_h: f32, dims: (f32, f32)) -> (f32, f32) {
    let bw = box_w.max(40.0);
    let bh = box_h.max(40.0);
    let (ew, eh) = (dims.0.max(1.0), dims.1.max(1.0));
    let scale = (bw / ew).min(bh / eh);
    ((ew * scale).max(28.0), (eh * scale).max(28.0))
}

fn card_elevation_shadows(lift: f32) -> Vec<BoxShadow> {
    if lift > 0.02 {
        let l = lift.min(1.0);
        vec![
            BoxShadow {
                color: hsla(222.0 / 360.0, 0.47, 0.11, 0.24 * l),
                offset: point(px(0.0), px(16.0 * l)),
                blur_radius: px(32.0 * l),
                spread_radius: px(-4.0 * l),
                inset: false,
            },
            BoxShadow {
                color: hsla(221.0 / 360.0, 0.83, 0.53, 0.20 * l),
                offset: point(px(0.0), px(4.0 * l)),
                blur_radius: px(12.0 * l),
                spread_radius: px(0.0),
                inset: false,
            },
        ]
    } else {
        vec![BoxShadow {
            color: hsla(222.0 / 360.0, 0.47, 0.11, 0.06),
            offset: point(px(0.0), px(2.0)),
            blur_radius: px(6.0),
            spread_radius: px(0.0),
            inset: false,
        }]
    }
}

fn render_drop_slot(x: f32, y: f32, w: f32, h: f32, label: String) -> Div {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded_xl()
        .bg(rgba(0x2563eb14))
        .border_2()
        .border_dashed()
        .border_color(rgb(0x60a5fa))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .px_2p5()
                .py_1()
                .rounded_full()
                .bg(rgba(0x2563eb1e))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0x1d4ed8))
                .child(label),
        )
}

fn render_paper_sheet(
    paper_w: f32,
    paper_h: f32,
    thumb: Option<Arc<RenderImage>>,
    err: Option<String>,
) -> Div {
    let paper_shadow = vec![BoxShadow {
        color: hsla(222.0 / 360.0, 0.47, 0.11, 0.10),
        offset: point(px(0.0), px(1.0)),
        blur_radius: px(4.0),
        spread_radius: px(0.0),
        inset: false,
    }];
    let inner = if let Some(t) = thumb {
        img(t).size_full().into_any_element()
    } else {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .bg(rgb(0xfef2f2))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xdc2626))
                    .child("PDF"),
            )
            .when_some(err, |el, e| {
                el.child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(rgb(0xef4444))
                        .truncate()
                        .child(e),
                )
            })
            .into_any_element()
    };

    div()
        .w(px(paper_w))
        .h(px(paper_h))
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(rgb(0x94a3b8))
        .shadow(paper_shadow)
        .overflow_hidden()
        .child(inner)
}

fn render_card_caption(title: &str, sub: &str, active: bool) -> Div {
    div()
        .w_full()
        .h(px(44.0))
        .px_2()
        .py_1()
        .bg(if active { rgb(0x2563eb) } else { rgb(0xf8fafc) })
        .border_t_1()
        .border_color(if active { rgb(0x2563eb) } else { rgb(0xe2e8f0) })
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(
            div()
                .w_full()
                .text_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if active { rgb(0xffffff) } else { rgb(0x0f172a) })
                .truncate()
                .child(title.to_string()),
        )
        .child(
            div()
                .text_xs()
                .text_color(if active { rgb(0xdbeafe) } else { rgb(0x64748b) })
                .child(sub.to_string()),
        )
}

fn render_mini_thumb(thumb: Option<Arc<RenderImage>>, kind: MergeFileKind) -> AnyElement {
    if let Some(t) = thumb {
        div()
            .w(px(42.0))
            .h(px(42.0))
            .rounded_md()
            .bg(rgb(0xf8fafc))
            .border_1()
            .border_color(rgb(0xe2e8f0))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(img(t).max_w_full().max_h_full())
            .into_any_element()
    } else {
        div()
            .w(px(42.0))
            .h(px(42.0))
            .rounded_md()
            .bg(if kind == MergeFileKind::Pdf {
                rgb(0xfef2f2)
            } else {
                rgb(0xeff6ff)
            })
            .border_1()
            .border_color(if kind == MergeFileKind::Pdf {
                rgb(0xfecaca)
            } else {
                rgb(0xbfdbfe)
            })
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .font_weight(FontWeight::BOLD)
            .text_color(if kind == MergeFileKind::Pdf {
                rgb(0xdc2626)
            } else {
                rgb(0x1d4ed8)
            })
            .child(if kind == MergeFileKind::Pdf {
                "PDF"
            } else {
                "IMG"
            })
            .into_any_element()
    }
}

fn card_icon_btn(
    id: (&'static str, u64),
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px_1()
        .rounded_sm()
        .text_xs()
        .text_color(rgb(0x475569))
        .hover(|s| s.bg(rgb(0xeff6ff)).text_color(rgb(0x1d4ed8)))
        .child(label)
        .on_click(on_click)
}

fn card_del_btn(
    id: (&'static str, u64),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px_1()
        .rounded_sm()
        .text_xs()
        .text_color(rgb(0x94a3b8))
        .hover(|s| s.bg(rgb(0xfef2f2)).text_color(rgb(0xdc2626)))
        .child("✕")
        .on_click(on_click)
}
