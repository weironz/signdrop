use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::font::FontQuery;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, GenericImageView, RgbaImage};
use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId, Stream, dictionary};
use serde::{Deserialize, Serialize};

use crate::compositor::{FontRenderer, tint_and_rotate_signature};
use crate::model::DocumentState;

const A4_WIDTH_PT: f32 = 595.28;
const A4_HEIGHT_PT: f32 = 841.89;
const A4_MARGIN_PT: f32 = 14.0;

/// Page sizing policy for images converted into PDF pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PdfPageSizeMode {
    /// Fit image onto A4 (portrait or landscape chosen automatically to match aspect ratio).
    #[default]
    FitA4Auto,
    /// Create page matching the image's natural aspect ratio and physical DPI size.
    OriginalImage,
}

/// Compression strategy for non-JPEG images (PNG/WebP/BMP) embedded into PDF.
/// JPEG files always pass through losslessly via `/DCTDecode` without re-encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ImageCompression {
    /// Keep JPEG lossless; encode very large scans (> 1.5 MP PNG) as Q92 JPEG for compact PDF size,
    /// and smaller screenshots with lossless FlateDecode.
    #[default]
    Smart,
    /// Always use lossless FlateDecode for non-JPEG images.
    Lossless,
}

/// Options controlling PDF + image merging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MergeOptions {
    pub page_size: PdfPageSizeMode,
    pub compression: ImageCompression,
}

/// A single input file to include in the merged PDF.
#[derive(Debug, Clone)]
pub enum MergeSource {
    Pdf {
        name: String,
        bytes: Vec<u8>,
        rotation_deg: u16,
    },
    Image {
        name: String,
        bytes: Vec<u8>,
        rotation_deg: u16,
    },
}

/// A single page entry in a per-page arbitrary-order PDF merge.
#[derive(Debug, Clone)]
pub enum MergePageSpec {
    /// Select a single 0-based page from `pdf_docs[doc_index]`.
    PdfPage {
        doc_index: usize,
        page_index: usize,
        rotation_deg: u16,
    },
    /// Embed an image as a single PDF page.
    Image {
        name: String,
        bytes: Vec<u8>,
        rotation_deg: u16,
    },
}

/// Rendered thumbnail + physical point size for a single PDF page.
#[derive(Debug, Clone)]
pub struct RenderedPdfPage {
    pub page_index: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub thumbnail: RgbaImage,
}

/// Result of merging PDFs and images into a single PDF byte stream.
#[derive(Debug, Clone)]
pub struct MergeReport {
    pub pdf_bytes: Vec<u8>,
    pub total_pages: usize,
    pub input_count: usize,
}

/// Natural filename comparator: compares numeric runs by numerical value (so `2` < `10`,
/// `01_a` < `02_b`) and non-numeric runs case-insensitively, with exact tie-breaking
/// to guarantee a strict total order.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();

    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut a_digits = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        a_digits.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut b_digits = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        b_digits.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }

                let a_trim = a_digits.trim_start_matches('0');
                let b_trim = b_digits.trim_start_matches('0');
                let num_ord = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim));
                if num_ord != Ordering::Equal {
                    return num_ord;
                }
                // Same numerical value: prefer fewer leading zeros as a mild secondary tie-break
                // only if the rest of the strings are identical (handled by fallback a.cmp(b)).
            }
            (Some(ac), Some(bc)) => {
                ai.next();
                bi.next();
                let ord = ac.to_lowercase().cmp(bc.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Inspect the page count of a PDF file from memory (also handles empty-password owner-restricted PDFs).
pub fn inspect_pdf_page_count(bytes: &[u8]) -> Result<usize> {
    let doc = load_pdf_unlocked("PDF", bytes)?;
    Ok(doc.get_pages().len())
}

/// Render a single 0-based page of a PDF at higher resolution (for Lightbox zoom preview or
/// smart signature locating/preview inside `智能签名` mode).
pub fn render_pdf_single_page(
    pdf_bytes: Arc<Vec<u8>>,
    page_index: usize,
    max_px: u32,
    fallback_cjk_font: Option<Arc<Vec<u8>>>,
) -> Result<RenderedPdfPage> {
    let pdf = Pdf::new(pdf_bytes).map_err(|e| anyhow!("PDF 渲染解析失败: {e:?}"))?;
    let page = pdf
        .pages()
        .get(page_index)
        .ok_or_else(|| anyhow!("PDF 页码越界: 第 {} 页", page_index + 1))?;

    let cache = RenderCache::new();
    let interp = build_interpreter_settings(fallback_cjk_font);
    let render_settings = RenderSettings::default();

    let (w_pt, h_pt) = page.render_dimensions();
    let longest = w_pt.max(h_pt).max(1.0);
    let scale = (max_px.max(128) as f32 / longest).clamp(0.25, 4.0);
    let pixmap = hayro::render(
        page,
        &cache,
        &interp,
        &render_settings,
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    let pw = u32::from(pixmap.width());
    let ph = u32::from(pixmap.height());
    let thumbnail = RgbaImage::from_raw(pw, ph, pixmap.data_as_u8_slice().to_vec())
        .ok_or_else(|| anyhow!("构造第 {} 页高清预览缓冲失败", page_index + 1))?;

    Ok(RenderedPdfPage {
        page_index,
        width_pt: w_pt,
        height_pt: h_pt,
        thumbnail,
    })
}

fn build_interpreter_settings(fallback_cjk_font: Option<Arc<Vec<u8>>>) -> InterpreterSettings {
    let mut interp = InterpreterSettings::default();
    if let Some(cjk) = fallback_cjk_font {
        interp.font_resolver = Arc::new(move |query| match query {
            FontQuery::Standard(s) => Some(s.get_font_data()),
            FontQuery::Fallback(f) => {
                let is_cjk = [&f.post_script_name, &f.font_name, &f.font_family]
                    .into_iter()
                    .flatten()
                    .any(|s| looks_like_cjk_font_name(s));
                if is_cjk {
                    Some((cjk.clone(), 0))
                } else {
                    Some(f.pick_standard_font().get_font_data())
                }
            }
        });
    }
    interp
}

/// Losslessly stamp a transparent handwritten signature (and optional date text) onto a single
/// 0-based page of an existing PDF, preserving all original vector text, fonts, and stamps.
pub fn stamp_signature_on_pdf(
    pdf_bytes: &[u8],
    page_index: usize,
    sig_rgba: Option<&RgbaImage>,
    state: &DocumentState,
    font_renderer: Option<&FontRenderer>,
) -> Result<Vec<u8>> {
    let mut doc = load_pdf_unlocked("PDF", pdf_bytes)?;
    flatten_inherited_page_attrs(&mut doc);

    let ordered_pages: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    let page_id = *ordered_pages
        .get(page_index)
        .ok_or_else(|| anyhow!("PDF 页码越界: 第 {} 页", page_index + 1))?;

    // Resolve CropBox (falling back to MediaBox) and /Rotate to map visual coordinates cleanly.
    let (bx0, by0, bx1, by1, page_rot) = resolve_page_box_and_rot(&doc, page_id)?;
    let bw = (bx1 - bx0).abs().max(1.0);
    let bh = (by1 - by0).abs().max(1.0);
    let rot = page_rot.rem_euclid(360);
    let (vis_w, vis_h) = if rot == 90 || rot == 270 {
        (bh, bw)
    } else {
        (bw, bh)
    };

    let mut overlay_cmds = String::new();
    let mut added_xobjects: Vec<(String, ObjectId)> = Vec::new();

    // Base transform mapping visual [0..vis_w] x [0..vis_h] (bottom-left origin) into page coordinates.
    let base_cm = match rot {
        90 => format!("0 1 -1 0 {:.4} {:.4} cm\n", bx1, by0),
        180 => format!("-1 0 0 -1 {:.4} {:.4} cm\n", bx1, by1),
        270 => format!("0 -1 1 0 {:.4} {:.4} cm\n", bx0, by1),
        _ => format!("1 0 0 1 {:.4} {:.4} cm\n", bx0, by0),
    };

    overlay_cmds.push_str("Q\nq\n");
    overlay_cmds.push_str(&base_cm);

    // 1. Stamp handwritten signature with true anti-aliased /SMask alpha transparency.
    if let Some(sig) = sig_rgba {
        let rotated =
            tint_and_rotate_signature(sig, state.ink_rgb, state.sig_rotate_deg, state.sig_opacity);
        let base_w_pt = vis_w * (state.sig_scale_pct / 100.0);
        let base_h_pt = base_w_pt * state.sig_aspect();
        let draw_w_pt = base_w_pt * (rotated.width() as f32 / sig.width().max(1) as f32);
        let draw_h_pt = base_h_pt * (rotated.height() as f32 / sig.height().max(1) as f32);

        let cx_pt = vis_w * state.sig_x_ratio;
        let cy_pt = vis_h * (1.0 - state.sig_y_ratio);
        let x_pt = cx_pt - draw_w_pt * 0.5;
        let y_pt = cy_pt - draw_h_pt * 0.5;

        let xobj_id = insert_rgba_xobject(&mut doc, &rotated, 1.0)?;
        let res_name = format!("SigDropS{}", page_index + 1);
        added_xobjects.push((res_name.clone(), xobj_id));
        overlay_cmds.push_str(&format!(
            "q\n{:.4} 0 0 {:.4} {:.4} {:.4} cm\n/{res_name} Do\nQ\n",
            draw_w_pt, draw_h_pt, x_pt, y_pt
        ));
    }

    // 2. Stamp optional date text (4x supersampled transparent RGBA strip for 100% crisp CJK).
    if state.show_date
        && !state.date_text.trim().is_empty()
        && let Some(font) = font_renderer
    {
        let oversample = 4.0f32;
        let font_pt = (vis_w * (state.date_size_pct / 100.0)).max(6.0);
        let font_px = font_pt * oversample;
        let (tw, th) = font.measure_text(&state.date_text, font_px);
        let pad = (font_px * 0.35).ceil();
        let img_w = (tw + pad * 2.0).ceil().max(16.0) as u32;
        let img_h = (th + pad * 2.0).ceil().max(16.0) as u32;
        let mut date_img = RgbaImage::new(img_w, img_h);
        font.draw_text_centered(
            &mut date_img,
            &state.date_text,
            (img_w as f32 * 0.5, img_h as f32 * 0.5),
            font_px,
            state.ink_rgb,
            state.sig_opacity,
        );

        let draw_w_pt = img_w as f32 / oversample;
        let draw_h_pt = img_h as f32 / oversample;
        let cx_pt = vis_w * state.date_x_ratio;
        let cy_pt = vis_h * (1.0 - state.date_y_ratio);
        let x_pt = cx_pt - draw_w_pt * 0.5;
        let y_pt = cy_pt - draw_h_pt * 0.5;

        let date_id = insert_rgba_xobject(&mut doc, &date_img, 1.0)?;
        let res_name = format!("SigDropD{}", page_index + 1);
        added_xobjects.push((res_name.clone(), date_id));
        overlay_cmds.push_str(&format!(
            "q\n{:.4} 0 0 {:.4} {:.4} {:.4} cm\n/{res_name} Do\nQ\n",
            draw_w_pt, draw_h_pt, x_pt, y_pt
        ));
    }

    overlay_cmds.push_str("Q\n");

    if added_xobjects.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }

    // Wrap existing page contents in `q` ... `Q` so any unclosed transforms in the source PDF
    // cannot distort our signature overlay.
    let prefix_id = doc.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()));
    let suffix_id = doc.add_object(Stream::new(Dictionary::new(), overlay_cmds.into_bytes()));

    // Merge new XObject references into the page's /Resources /XObject dictionary safely.
    attach_xobjects_to_page(&mut doc, page_id, &added_xobjects)?;
    wrap_page_contents(&mut doc, page_id, prefix_id, suffix_id)?;

    let mut out = Vec::new();
    doc.save_to(&mut out).context("写入已签名 PDF 失败")?;
    Ok(out)
}

fn resolve_page_box_and_rot(
    doc: &Document,
    page_id: ObjectId,
) -> Result<(f32, f32, f32, f32, i64)> {
    let dict = doc
        .get_object(page_id)
        .context("读取 PDF 页面字典失败")?
        .as_dict()
        .context("PDF 页面不是字典对象")?;

    let box_obj = dict
        .get(b"CropBox")
        .ok()
        .or_else(|| dict.get(b"MediaBox").ok())
        .ok_or_else(|| anyhow!("PDF 页面缺少 MediaBox"))?;
    let box_resolved = match box_obj {
        Object::Reference(r) => doc.get_object(*r).context("解析 MediaBox 引用失败")?,
        other => other,
    };
    let arr = box_resolved.as_array().context("MediaBox 格式无效")?;
    if arr.len() != 4 {
        bail!("MediaBox 长度不为 4");
    }
    let to_f32 = |o: &Object| -> f32 {
        match o {
            Object::Real(v) => *v as f32,
            Object::Integer(v) => *v as f32,
            _ => 0.0,
        }
    };
    let rot = dict
        .get(b"Rotate")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .unwrap_or(0);
    Ok((
        to_f32(&arr[0]),
        to_f32(&arr[1]),
        to_f32(&arr[2]),
        to_f32(&arr[3]),
        rot,
    ))
}

fn insert_rgba_xobject(doc: &mut Document, rgba: &RgbaImage, opacity: f32) -> Result<ObjectId> {
    let w = rgba.width();
    let h = rgba.height();
    let op = opacity.clamp(0.0, 1.0);
    let mut rgb_bytes = Vec::with_capacity((w * h * 3) as usize);
    let mut alpha_bytes = Vec::with_capacity((w * h) as usize);

    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        rgb_bytes.push(r);
        rgb_bytes.push(g);
        rgb_bytes.push(b);
        alpha_bytes.push(((f32::from(a) * op).round()).clamp(0.0, 255.0) as u8);
    }

    let smask_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => w as i64,
        "Height" => h as i64,
        "ColorSpace" => "DeviceGray",
        "BitsPerComponent" => 8,
    };
    let mut smask_stream = Stream::new(smask_dict, alpha_bytes);
    smask_stream.compress().context("压缩签名 Alpha 通道失败")?;
    let smask_len = smask_stream.content.len() as i64;
    smask_stream.dict.set("Length", Object::Integer(smask_len));
    let smask_id = doc.add_object(smask_stream);

    let img_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => w as i64,
        "Height" => h as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8,
        "SMask" => smask_id,
    };
    let mut img_stream = Stream::new(img_dict, rgb_bytes);
    img_stream.compress().context("压缩签名图像流失败")?;
    let img_len = img_stream.content.len() as i64;
    img_stream.dict.set("Length", Object::Integer(img_len));
    Ok(doc.add_object(img_stream))
}

fn attach_xobjects_to_page(
    doc: &mut Document,
    page_id: ObjectId,
    xobjects: &[(String, ObjectId)],
) -> Result<()> {
    // Dereference /Resources if indirect so we clone/mutate safely without corrupting shared dicts.
    let mut res_dict = {
        let page_dict = doc.get_object(page_id)?.as_dict()?;
        match page_dict.get(b"Resources") {
            Ok(Object::Reference(r)) => doc
                .get_object(*r)
                .ok()
                .and_then(|o| o.as_dict().ok())
                .cloned()
                .unwrap_or_default(),
            Ok(Object::Dictionary(d)) => d.clone(),
            _ => Dictionary::new(),
        }
    };

    let mut xobj_dict = match res_dict.get(b"XObject") {
        Ok(Object::Reference(r)) => doc
            .get_object(*r)
            .ok()
            .and_then(|o| o.as_dict().ok())
            .cloned()
            .unwrap_or_default(),
        Ok(Object::Dictionary(d)) => d.clone(),
        _ => Dictionary::new(),
    };

    for (name, id) in xobjects {
        xobj_dict.set(name.as_bytes(), Object::Reference(*id));
    }
    res_dict.set("XObject", Object::Dictionary(xobj_dict));

    if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
        page_dict.set("Resources", Object::Dictionary(res_dict));
    }
    Ok(())
}

fn wrap_page_contents(
    doc: &mut Document,
    page_id: ObjectId,
    prefix_id: ObjectId,
    suffix_id: ObjectId,
) -> Result<()> {
    let existing = {
        let page_dict = doc.get_object(page_id)?.as_dict()?;
        page_dict.get(b"Contents").ok().cloned()
    };

    let mut list: Vec<Object> = vec![Object::Reference(prefix_id)];
    match existing {
        Some(Object::Reference(r)) => list.push(Object::Reference(r)),
        Some(Object::Array(arr)) => list.extend(arr),
        _ => {}
    }
    list.push(Object::Reference(suffix_id));

    if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
        page_dict.set("Contents", Object::Array(list));
    }
    Ok(())
}

/// Render visual thumbnails for every page in a PDF using pure-Rust `hayro`.
/// `max_thumb_px` bounds the longest pixel edge of each rendered thumbnail.
pub fn render_pdf_page_thumbnails(
    pdf_bytes: Arc<Vec<u8>>,
    max_thumb_px: u32,
    fallback_cjk_font: Option<Arc<Vec<u8>>>,
) -> Result<Vec<RenderedPdfPage>> {
    let pdf = Pdf::new(pdf_bytes).map_err(|e| anyhow!("PDF 渲染解析失败: {e:?}"))?;
    let cache = RenderCache::new();
    let interp = build_interpreter_settings(fallback_cjk_font);

    let render_settings = RenderSettings::default();
    let max_px = max_thumb_px.max(64) as f32;
    let mut out = Vec::with_capacity(pdf.pages().len());

    for (idx, page) in pdf.pages().iter().enumerate() {
        let (w_pt, h_pt) = page.render_dimensions();
        let longest = w_pt.max(h_pt).max(1.0);
        let scale = (max_px / longest).clamp(0.15, 2.5);
        let pixmap = hayro::render(
            page,
            &cache,
            &interp,
            &render_settings,
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let pw = u32::from(pixmap.width());
        let ph = u32::from(pixmap.height());
        let thumb = RgbaImage::from_raw(pw, ph, pixmap.data_as_u8_slice().to_vec())
            .ok_or_else(|| anyhow!("构造第 {} 页缩略图缓冲失败", idx + 1))?;
        out.push(RenderedPdfPage {
            page_index: idx,
            width_pt: w_pt,
            height_pt: h_pt,
            thumbnail: thumb,
        });
    }

    Ok(out)
}

fn looks_like_cjk_font_name(name: &str) -> bool {
    if !name.is_ascii() {
        return true;
    }
    let low = name.to_ascii_lowercase();
    [
        "song",
        "hei",
        "kai",
        "fang",
        "sim",
        "yahei",
        "msyh",
        "deng",
        "ming",
        "gothic",
        "cjk",
        "gb",
        "zh",
        "hans",
        "hant",
        "pingfang",
        "stsong",
        "stheiti",
        "stkaiti",
        "stfangsong",
        "nsimsun",
        "kaiti",
        "fangsong",
        "sourcehan",
        "notosanssc",
        "notoserifsc",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

/// Merge an arbitrary ordered list of individual PDF pages and images into a single PDF.
/// Each referenced PDF in `pdf_docs` is parsed, flattened, and renumbered only once, preserving
/// vector text and allowing arbitrary page-level reordering, deletion, and rotation.
pub fn merge_page_specs(
    pdf_docs: &[(String, Vec<u8>)],
    pages: &[MergePageSpec],
    options: MergeOptions,
) -> Result<MergeReport> {
    if pages.is_empty() {
        bail!("合并队列为空，请先添加 PDF 或图片文件");
    }

    let catalog_id: ObjectId = (1, 0);
    let pages_root_id: ObjectId = (2, 0);
    let mut next_id: u32 = 3;

    let mut merged = Document::with_version("1.5");
    let mut merged_page_ids: Vec<ObjectId> = Vec::new();
    let mut max_version = (1u32, 5u32);

    // Cache loaded & renumbered source PDFs -> ordered Vec<ObjectId> of their pages.
    let mut loaded_docs: HashMap<usize, Vec<ObjectId>> = HashMap::new();

    for spec in pages {
        match spec {
            MergePageSpec::PdfPage {
                doc_index,
                page_index,
                rotation_deg,
            } => {
                if !loaded_docs.contains_key(doc_index) {
                    let (name, bytes) = pdf_docs
                        .get(*doc_index)
                        .ok_or_else(|| anyhow!("无效的 PDF 文档索引: {doc_index}"))?;
                    let mut doc = load_pdf_unlocked(name, bytes)?;
                    let ver = parse_pdf_version(&doc.version);
                    if ver > max_version {
                        max_version = ver;
                    }
                    flatten_inherited_page_attrs(&mut doc);
                    doc.renumber_objects_with(next_id);
                    let doc_max = doc.objects.keys().map(|id| id.0).max().unwrap_or(next_id);
                    next_id = doc_max.max(next_id) + 1;

                    let ordered_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
                    for (obj_id, obj) in doc.objects {
                        merged.objects.insert(obj_id, obj);
                    }
                    loaded_docs.insert(*doc_index, ordered_ids);
                }

                let page_ids = &loaded_docs[doc_index];
                let Some(&orig_page_id) = page_ids.get(*page_index) else {
                    continue;
                };

                // If the same page is referenced multiple times, clone the page dict to avoid collisions.
                let page_id = if merged_page_ids.contains(&orig_page_id) {
                    let cloned_id = alloc_id(&mut next_id);
                    if let Ok(obj) = merged.get_object(orig_page_id).cloned() {
                        merged.objects.insert(cloned_id, obj);
                    }
                    cloned_id
                } else {
                    orig_page_id
                };

                let extra_rot = normalize_rotation(*rotation_deg);
                if let Ok(Object::Dictionary(page_dict)) = merged.get_object_mut(page_id) {
                    page_dict.set("Parent", Object::Reference(pages_root_id));
                    if extra_rot != 0 {
                        let cur_rot = page_dict
                            .get(b"Rotate")
                            .ok()
                            .and_then(|o| o.as_i64().ok())
                            .unwrap_or(0);
                        let new_rot = (cur_rot + i64::from(extra_rot)).rem_euclid(360);
                        page_dict.set("Rotate", Object::Integer(new_rot));
                    }
                }
                merged_page_ids.push(page_id);
            }
            MergePageSpec::Image {
                name,
                bytes,
                rotation_deg,
            } => {
                let page_id = append_image_page(
                    &mut merged,
                    &mut next_id,
                    pages_root_id,
                    name,
                    bytes,
                    normalize_rotation(*rotation_deg),
                    options,
                )?;
                merged_page_ids.push(page_id);
            }
        }
    }

    if merged_page_ids.is_empty() {
        bail!("未检测到可合并的有效页面");
    }

    let total_pages = merged_page_ids.len();
    let kids: Vec<Object> = merged_page_ids
        .iter()
        .map(|&id| Object::Reference(id))
        .collect();

    merged.objects.insert(
        pages_root_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => total_pages as i64,
        }),
    );

    merged.objects.insert(
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_root_id,
        }),
    );

    merged.version = format!("{}.{}", max_version.0, max_version.1);
    merged.trailer.set("Root", Object::Reference(catalog_id));
    merged.max_id = next_id.saturating_sub(1);
    merged.prune_objects();

    let mut pdf_bytes = Vec::new();
    merged
        .save_to(&mut pdf_bytes)
        .context("写入合并后的 PDF 数据失败")?;

    Ok(MergeReport {
        pdf_bytes,
        total_pages,
        input_count: pages.len(),
    })
}

/// Merge an ordered sequence of PDF and image sources into a single PDF document.
pub fn merge_sources(sources: &[MergeSource], options: MergeOptions) -> Result<MergeReport> {
    if sources.is_empty() {
        bail!("合并队列为空，请先添加 PDF 或图片文件");
    }

    let catalog_id: ObjectId = (1, 0);
    let pages_root_id: ObjectId = (2, 0);
    let mut next_id: u32 = 3;

    let mut merged = Document::with_version("1.5");
    let mut merged_page_ids: Vec<ObjectId> = Vec::new();
    let mut max_version = (1u32, 5u32);

    for source in sources {
        match source {
            MergeSource::Pdf {
                name,
                bytes,
                rotation_deg,
            } => {
                let mut doc = load_pdf_unlocked(name, bytes)?;
                let ver = parse_pdf_version(&doc.version);
                if ver > max_version {
                    max_version = ver;
                }

                // Propagate inherited page attributes (/MediaBox, /CropBox, /Resources, /Rotate)
                // before flattening pages into the merged /Pages tree.
                flatten_inherited_page_attrs(&mut doc);

                // Renumber all objects so there are zero ID collisions across source PDFs.
                doc.renumber_objects_with(next_id);
                let doc_max = doc.objects.keys().map(|id| id.0).max().unwrap_or(next_id);
                next_id = doc_max.max(next_id) + 1;

                let pages = doc.get_pages();
                if pages.is_empty() {
                    continue;
                }

                let extra_rot = normalize_rotation(*rotation_deg);

                // Insert all objects from this source PDF.
                for (obj_id, obj) in doc.objects {
                    merged.objects.insert(obj_id, obj);
                }

                // Reparent each leaf page to our unified root /Pages node and apply optional rotation.
                for (_page_num, page_id) in pages {
                    if let Ok(Object::Dictionary(page_dict)) = merged.get_object_mut(page_id) {
                        page_dict.set("Parent", Object::Reference(pages_root_id));
                        if extra_rot != 0 {
                            let cur_rot = page_dict
                                .get(b"Rotate")
                                .ok()
                                .and_then(|o| o.as_i64().ok())
                                .unwrap_or(0);
                            let new_rot = (cur_rot + i64::from(extra_rot)).rem_euclid(360);
                            page_dict.set("Rotate", Object::Integer(new_rot));
                        }
                    }
                    merged_page_ids.push(page_id);
                }
            }
            MergeSource::Image {
                name,
                bytes,
                rotation_deg,
            } => {
                let page_id = append_image_page(
                    &mut merged,
                    &mut next_id,
                    pages_root_id,
                    name,
                    bytes,
                    normalize_rotation(*rotation_deg),
                    options,
                )?;
                merged_page_ids.push(page_id);
            }
        }
    }

    if merged_page_ids.is_empty() {
        bail!("未检测到可合并的有效页面");
    }

    let total_pages = merged_page_ids.len();
    let kids: Vec<Object> = merged_page_ids
        .iter()
        .map(|&id| Object::Reference(id))
        .collect();

    merged.objects.insert(
        pages_root_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => total_pages as i64,
        }),
    );

    merged.objects.insert(
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_root_id,
        }),
    );

    merged.version = format!("{}.{}", max_version.0, max_version.1);
    merged.trailer.set("Root", Object::Reference(catalog_id));
    merged.max_id = next_id.saturating_sub(1);
    merged.prune_objects();

    let mut pdf_bytes = Vec::new();
    merged
        .save_to(&mut pdf_bytes)
        .context("写入合并后的 PDF 数据失败")?;

    Ok(MergeReport {
        pdf_bytes,
        total_pages,
        input_count: sources.len(),
    })
}

fn load_pdf_unlocked(name: &str, bytes: &[u8]) -> Result<Document> {
    let mut doc = match Document::load_mem(bytes) {
        Ok(d) => d,
        Err(first_err) => {
            match Document::load_mem_with_options(bytes, LoadOptions::with_password("")) {
                Ok(d) => d,
                Err(_) => {
                    let msg = first_err.to_string();
                    if msg.to_lowercase().contains("decrypt")
                        || msg.to_lowercase().contains("password")
                    {
                        return Err(anyhow!(
                            "文件「{name}」已设置打开密码，请先解除密码后再合并"
                        ));
                    }
                    return Err(anyhow!("无法解析 PDF「{name}」: {first_err}"));
                }
            }
        }
    };

    if doc.is_encrypted() && doc.decrypt("").is_err() {
        return Err(anyhow!(
            "文件「{name}」已设置打开密码，请先解除密码后再合并"
        ));
    }

    Ok(doc)
}

fn flatten_inherited_page_attrs(doc: &mut Document) {
    let inheritable: [&[u8]; 4] = [b"MediaBox", b"CropBox", b"Resources", b"Rotate"];
    let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();

    for page_id in page_ids {
        let mut missing: Vec<(&[u8], Object)> = Vec::new();
        for key in inheritable {
            let has_on_page = doc
                .get_object(page_id)
                .ok()
                .and_then(|o| o.as_dict().ok())
                .is_some_and(|d| d.has(key));
            if has_on_page {
                continue;
            }
            if let Some(inherited) = find_inherited_attr(doc, page_id, key) {
                missing.push((key, inherited));
            }
        }
        if !missing.is_empty()
            && let Ok(Object::Dictionary(dict)) = doc.get_object_mut(page_id)
        {
            for (key, val) in missing {
                dict.set(key, val);
            }
        }
    }
}

fn find_inherited_attr(doc: &Document, start_id: ObjectId, key: &[u8]) -> Option<Object> {
    let mut current = start_id;
    for _ in 0..32 {
        let dict = doc.get_object(current).ok()?.as_dict().ok()?;
        let parent_id = dict.get(b"Parent").ok()?.as_reference().ok()?;
        let parent_dict = doc.get_object(parent_id).ok()?.as_dict().ok()?;
        if let Ok(val) = parent_dict.get(key) {
            return Some(val.clone());
        }
        current = parent_id;
    }
    None
}

fn append_image_page(
    merged: &mut Document,
    next_id: &mut u32,
    pages_root_id: ObjectId,
    name: &str,
    bytes: &[u8],
    user_rotation_deg: u16,
    options: MergeOptions,
) -> Result<ObjectId> {
    let prepared = prepare_pdf_image(name, bytes, user_rotation_deg, options.compression)?;

    // Determine effective display dimensions after any remaining rotation applied via `cm`.
    let (eff_w, eff_h) = if prepared.cm_rotation_deg % 180 == 90 {
        (prepared.pixel_h as f32, prepared.pixel_w as f32)
    } else {
        (prepared.pixel_w as f32, prepared.pixel_h as f32)
    };

    let (page_w, page_h, draw_w, draw_h, draw_x, draw_y) =
        compute_image_page_layout(eff_w, eff_h, options.page_size);

    let img_id = alloc_id(next_id);
    let content_id = alloc_id(next_id);
    let page_id = alloc_id(next_id);

    let color_space = if prepared.is_grayscale {
        "DeviceGray"
    } else {
        "DeviceRGB"
    };

    let mut img_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => prepared.pixel_w as i64,
        "Height" => prepared.pixel_h as i64,
        "ColorSpace" => color_space,
        "BitsPerComponent" => 8,
    };

    let mut img_stream = if prepared.is_jpeg {
        img_dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));
        Stream::new(img_dict, prepared.data)
    } else {
        let mut s = Stream::new(img_dict, prepared.data);
        s.compress().context("压缩图片 PDF 流失败")?;
        s
    };
    img_stream
        .dict
        .set("Length", Object::Integer(img_stream.content.len() as i64));

    let cm_cmd = build_image_cm(draw_x, draw_y, draw_w, draw_h, prepared.cm_rotation_deg);
    let content_bytes = format!("q\n{cm_cmd}\n/Im0 Do\nQ\n").into_bytes();
    let mut content_stream = Stream::new(Dictionary::new(), content_bytes);
    content_stream.dict.set(
        "Length",
        Object::Integer(content_stream.content.len() as i64),
    );

    let resources = dictionary! {
        "ProcSet" => vec![
            Object::Name(b"PDF".to_vec()),
            Object::Name(b"ImageB".to_vec()),
            Object::Name(b"ImageC".to_vec()),
            Object::Name(b"ImageI".to_vec()),
        ],
        "XObject" => dictionary! {
            "Im0" => img_id,
        },
    };

    let page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_root_id,
        "MediaBox" => vec![
            Object::Real(0.0),
            Object::Real(0.0),
            Object::Real(f64::from(page_w)),
            Object::Real(f64::from(page_h)),
        ],
        "Resources" => resources,
        "Contents" => content_id,
    };

    merged.objects.insert(img_id, Object::Stream(img_stream));
    merged
        .objects
        .insert(content_id, Object::Stream(content_stream));
    merged
        .objects
        .insert(page_id, Object::Dictionary(page_dict));

    Ok(page_id)
}

struct PreparedPdfImage {
    pixel_w: u32,
    pixel_h: u32,
    is_jpeg: bool,
    is_grayscale: bool,
    /// Additional clockwise rotation (0, 90, 180, 270) applied via PDF `cm` matrix.
    cm_rotation_deg: u16,
    data: Vec<u8>,
}

fn prepare_pdf_image(
    name: &str,
    bytes: &[u8],
    user_rotation_deg: u16,
    compression: ImageCompression,
) -> Result<PreparedPdfImage> {
    // Fast path: lossless JPEG raw passthrough via /DCTDecode (when standard 1 or 3 component
    // JPEG and EXIF orientation is non-mirrored 1/3/6/8).
    if let Some(info) = inspect_jpeg(bytes)
        && (info.components == 1 || info.components == 3)
        && let Some(exif_rot) = exif_orientation_to_cw_deg(info.exif_orientation)
    {
        let total_rot = (exif_rot + user_rotation_deg) % 360;
        return Ok(PreparedPdfImage {
            pixel_w: info.width,
            pixel_h: info.height,
            is_jpeg: true,
            is_grayscale: info.components == 1,
            cm_rotation_deg: total_rot,
            data: bytes.to_vec(),
        });
    }

    // General path: decode PNG/WebP/BMP (or mirrored/CMYK JPEG), composite alpha onto white.
    let mut img =
        image::load_from_memory(bytes).with_context(|| format!("无法解码图片「{name}」"))?;

    img = apply_rotation(img, user_rotation_deg);
    let (w, h) = img.dimensions();
    let rgb = flatten_rgba_to_white_rgb(&img);

    let pixel_count = u64::from(w) * u64::from(h);
    if compression == ImageCompression::Smart && pixel_count > 1_500_000 {
        let mut jpeg_buf = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(Cursor::new(&mut jpeg_buf), 92);
        enc.encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .with_context(|| format!("JPEG 压缩图片「{name}」失败"))?;
        return Ok(PreparedPdfImage {
            pixel_w: w,
            pixel_h: h,
            is_jpeg: true,
            is_grayscale: false,
            cm_rotation_deg: 0,
            data: jpeg_buf,
        });
    }

    Ok(PreparedPdfImage {
        pixel_w: w,
        pixel_h: h,
        is_jpeg: false,
        is_grayscale: false,
        cm_rotation_deg: 0,
        data: rgb,
    })
}

fn flatten_rgba_to_white_rgb(img: &DynamicImage) -> Vec<u8> {
    let rgba = img.to_rgba8();
    let mut out = Vec::with_capacity((rgba.width() * rgba.height() * 3) as usize);
    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        if a == 255 {
            out.push(r);
            out.push(g);
            out.push(b);
        } else {
            let alpha = u16::from(a);
            let inv = 255 - alpha;
            out.push(((u16::from(r) * alpha + 255 * inv) / 255) as u8);
            out.push(((u16::from(g) * alpha + 255 * inv) / 255) as u8);
            out.push(((u16::from(b) * alpha + 255 * inv) / 255) as u8);
        }
    }
    out
}

fn apply_rotation(img: DynamicImage, deg: u16) -> DynamicImage {
    match normalize_rotation(deg) {
        90 => img.rotate90(),
        180 => img.rotate180(),
        270 => img.rotate270(),
        _ => img,
    }
}

fn compute_image_page_layout(
    img_w: f32,
    img_h: f32,
    mode: PdfPageSizeMode,
) -> (f32, f32, f32, f32, f32, f32) {
    let w = img_w.max(1.0);
    let h = img_h.max(1.0);

    match mode {
        PdfPageSizeMode::FitA4Auto => {
            let (page_w, page_h) = if w > h {
                (A4_HEIGHT_PT, A4_WIDTH_PT)
            } else {
                (A4_WIDTH_PT, A4_HEIGHT_PT)
            };
            let max_w = page_w - 2.0 * A4_MARGIN_PT;
            let max_h = page_h - 2.0 * A4_MARGIN_PT;
            let scale = (max_w / w).min(max_h / h);
            let draw_w = w * scale;
            let draw_h = h * scale;
            let x = (page_w - draw_w) * 0.5;
            let y = (page_h - draw_h) * 0.5;
            (page_w, page_h, draw_w, draw_h, x, y)
        }
        PdfPageSizeMode::OriginalImage => {
            let max_dim = w.max(h);
            let dpi = if max_dim >= 2000.0 {
                300.0
            } else if max_dim >= 1200.0 {
                150.0
            } else {
                96.0
            };
            let pt_per_px = 72.0 / dpi;
            let page_w = w * pt_per_px;
            let page_h = h * pt_per_px;
            (page_w, page_h, page_w, page_h, 0.0, 0.0)
        }
    }
}

fn build_image_cm(x: f32, y: f32, draw_w: f32, draw_h: f32, cw_deg: u16) -> String {
    match normalize_rotation(cw_deg) {
        90 => format!(
            "0 {:.4} {:.4} 0 {:.4} {:.4} cm",
            -draw_h,
            draw_w,
            x,
            y + draw_h
        ),
        180 => format!(
            "{:.4} 0 0 {:.4} {:.4} {:.4} cm",
            -draw_w,
            -draw_h,
            x + draw_w,
            y + draw_h
        ),
        270 => format!(
            "0 {:.4} {:.4} 0 {:.4} {:.4} cm",
            draw_h,
            -draw_w,
            x + draw_w,
            y
        ),
        _ => format!("{:.4} 0 0 {:.4} {:.4} {:.4} cm", draw_w, draw_h, x, y),
    }
}

struct JpegInfo {
    width: u32,
    height: u32,
    components: u8,
    exif_orientation: u16,
}

fn inspect_jpeg(bytes: &[u8]) -> Option<JpegInfo> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    let mut exif_orientation = 1u16;

    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;

        // Standalone markers without length
        if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xDA {
            // Start of Scan: stop header scan
            break;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[i + 2..i + seg_len];

        if marker == 0xE1
            && let Some(orient) = parse_exif_orientation(payload)
        {
            exif_orientation = orient;
        }

        let is_sof = matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        );
        if is_sof && payload.len() >= 6 {
            let height = u16::from_be_bytes([payload[1], payload[2]]) as u32;
            let width = u16::from_be_bytes([payload[3], payload[4]]) as u32;
            let components = payload[5];
            if width > 0 && height > 0 {
                return Some(JpegInfo {
                    width,
                    height,
                    components,
                    exif_orientation,
                });
            }
        }

        i += seg_len;
    }

    None
}

fn parse_exif_orientation(app1: &[u8]) -> Option<u16> {
    if app1.len() < 14 || &app1[0..6] != b"Exif\0\0" {
        return None;
    }
    let tiff = &app1[6..];
    let little_endian = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if little_endian {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if little_endian {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };

    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0 = read_u32(4)? as usize;
    let entries = read_u16(ifd0)? as usize;
    for idx in 0..entries {
        let entry_off = ifd0 + 2 + idx * 12;
        if read_u16(entry_off)? == 0x0112 {
            return read_u16(entry_off + 8);
        }
    }
    None
}

fn exif_orientation_to_cw_deg(orient: u16) -> Option<u16> {
    match orient {
        1 => Some(0),
        3 => Some(180),
        6 => Some(90),
        8 => Some(270),
        _ => None, // Mirrored orientations fall back to decoded pixel transform
    }
}

fn normalize_rotation(deg: u16) -> u16 {
    let snapped = ((deg + 45) / 90) * 90;
    snapped % 360
}

fn alloc_id(next_id: &mut u32) -> ObjectId {
    let id = (*next_id, 0);
    *next_id += 1;
    id
}

fn parse_pdf_version(ver: &str) -> (u32, u32) {
    let mut parts = ver.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(4);
    (major, minor)
}

/// Convenience helper: sort any slice in-place by natural filename order.
pub fn sort_by_natural_name<T, F: Fn(&T) -> &str>(items: &mut [T], key: F, descending: bool) {
    items.sort_by(|a, b| {
        let ord = natural_cmp(key(a), key(b));
        if descending { ord.reverse() } else { ord }
    });
}

/// Inspect basic summary of merged PDF pages (page count & MediaBox dimensions) for diagnostics.
pub fn inspect_pdf_page_boxes(bytes: &[u8]) -> Result<BTreeMap<u32, (f32, f32)>> {
    let doc = load_pdf_unlocked("PDF", bytes)?;
    let mut out = BTreeMap::new();
    for (num, id) in doc.get_pages() {
        let mut dims = (0.0f32, 0.0f32);
        if let Ok(Object::Dictionary(dict)) = doc.get_object(id)
            && let Some(Object::Array(arr)) = dict
                .get(b"MediaBox")
                .ok()
                .cloned()
                .or_else(|| find_inherited_attr(&doc, id, b"MediaBox"))
            && arr.len() == 4
        {
            let f = |o: &Object| -> f32 {
                match o {
                    Object::Real(v) => *v as f32,
                    Object::Integer(v) => *v as f32,
                    _ => 0.0,
                }
            };
            dims = (
                (f(&arr[2]) - f(&arr[0])).abs(),
                (f(&arr[3]) - f(&arr[1])).abs(),
            );
        }
        out.insert(num, dims);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn make_synthetic_pdf(page_count: usize) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::new();
        for _ in 0..page_count {
            let content_id = doc.add_object(Stream::new(Dictionary::new(), b"".to_vec()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Contents" => content_id,
            });
            kids.push(Object::Reference(page_id));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_count as i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    fn make_test_image(w: u32, h: u32, fmt: ImageFormat) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, Rgba([37, 99, 235, 255]));
        let mut buf = Cursor::new(Vec::new());
        if fmt == ImageFormat::Jpeg {
            DynamicImage::ImageRgba8(img)
                .to_rgb8()
                .write_to(&mut buf, fmt)
                .unwrap();
        } else {
            img.write_to(&mut buf, fmt).unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn natural_sort_handles_numbers_and_chinese() {
        let mut names = vec![
            "10_grab.pdf",
            "02_20261103_1_滴滴电子发票.pdf",
            "01_20261209_出差申请单.png",
            "2_receipt.jpg",
            "11_差旅费报销单.jpg",
        ];
        sort_by_natural_name(&mut names, |s| s, false);
        assert_eq!(
            names,
            vec![
                "01_20261209_出差申请单.png",
                "02_20261103_1_滴滴电子发票.pdf",
                "2_receipt.jpg",
                "10_grab.pdf",
                "11_差旅费报销单.jpg",
            ]
        );
    }

    #[test]
    fn merges_mixed_pdfs_and_images_preserving_pages_and_orientation() {
        let png_landscape = make_test_image(400, 200, ImageFormat::Png);
        let pdf_2p = make_synthetic_pdf(2);
        let jpg_portrait = make_test_image(200, 400, ImageFormat::Jpeg);

        let report = merge_sources(
            &[
                MergeSource::Image {
                    name: "01.png".into(),
                    bytes: png_landscape,
                    rotation_deg: 0,
                },
                MergeSource::Pdf {
                    name: "02.pdf".into(),
                    bytes: pdf_2p,
                    rotation_deg: 0,
                },
                MergeSource::Image {
                    name: "03.jpg".into(),
                    bytes: jpg_portrait,
                    rotation_deg: 90,
                },
            ],
            MergeOptions::default(),
        )
        .unwrap();

        assert_eq!(report.total_pages, 4);
        assert_eq!(inspect_pdf_page_count(&report.pdf_bytes).unwrap(), 4);

        let boxes = inspect_pdf_page_boxes(&report.pdf_bytes).unwrap();
        // Page 1: landscape PNG -> A4 landscape
        assert!(boxes[&1].0 > boxes[&1].1);
        // Page 4: portrait JPG rotated 90 deg -> A4 landscape
        assert!(boxes[&4].0 > boxes[&4].1);
    }

    #[test]
    fn stamps_transparent_signature_onto_pdf_and_renders_cleanly() {
        let base_pdf = make_synthetic_pdf(1);
        let sig = RgbaImage::from_pixel(80, 40, Rgba([0, 0, 0, 255]));
        let mut state =
            DocumentState::from_config(&crate::AppConfig::default(), "2026-12-11".into());
        state.bg_width = 595;
        state.bg_height = 842;
        state.sig_width = 80;
        state.sig_height = 40;
        state.sig_x_ratio = 0.5;
        state.sig_y_ratio = 0.5;
        state.sig_scale_pct = 30.0;
        state.ink_rgb = [37, 99, 235];
        state.show_date = false;

        let signed_pdf = stamp_signature_on_pdf(&base_pdf, 0, Some(&sig), &state, None).unwrap();
        let rendered = render_pdf_single_page(Arc::new(signed_pdf), 0, 400, None).unwrap();
        let cx = rendered.thumbnail.width() / 2;
        let cy = rendered.thumbnail.height() / 2;
        let center_px = rendered.thumbnail.get_pixel(cx, cy).0;
        // Center pixel should now reflect the cobalt-blue stamped signature ink (not pure white)
        assert!(
            center_px[2] > 180 && center_px[0] < 100,
            "center_px={center_px:?}"
        );
        // Top-left corner should remain clean white paper
        let corner_px = rendered.thumbnail.get_pixel(4, 4).0;
        assert_eq!(corner_px, [255, 255, 255, 255]);
    }
}
