use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use image::imageops::{rotate90, rotate180, rotate270};
use image::{RgbaImage, imageops::FilterType};
use signdrop_core::{
    MergeOptions, MergePageSpec, MergeReport, inspect_pdf_page_count, merge_page_specs,
    natural_cmp, render_pdf_page_thumbnails, render_pdf_single_page,
};

use crate::font::load_system_font_bytes;

const THUMB_MAX_PX: u32 = 360;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeFileKind {
    Pdf,
    Image,
}

/// A single visual page card in the PDF Arranger-style merge grid.
/// A multi-page PDF expands into one `MergePageEntry` per page so users can visually inspect,
/// drag-reorder, rotate, or delete individual pages freely.
#[derive(Debug, Clone)]
pub struct MergePageEntry {
    pub path: Option<PathBuf>,
    pub memory_bytes: Option<Vec<u8>>,
    /// Optional in-memory signed PDF bytes overriding `path` when this page was signed in SignDrop.
    pub memory_pdf_bytes: Option<Arc<Vec<u8>>>,
    /// Stable file grouping key (identical for all pages originating from the same source file).
    pub source_group_key: String,
    /// Display file name (with extension).
    pub file_name: String,
    /// Display stem (without extension) shown cleanly beneath thumbnails.
    pub file_stem: String,
    pub kind: MergeFileKind,
    /// 0-based page index inside the source PDF (always 0 for images).
    pub page_index: usize,
    /// Total pages in the source document (1 for images).
    pub total_source_pages: usize,
    pub size_bytes: u64,
    pub modified_unix_secs: i64,
    /// Aspect ratio (width / height) of the unrotated page.
    pub page_width: f32,
    pub page_height: f32,
    pub thumbnail_rgba: Option<RgbaImage>,
    pub inspect_error: Option<String>,
}

/// Per-page export payload passed from UI to the background PDF merger.
#[derive(Debug, Clone)]
pub enum MergePagePayload {
    DiskPdfPage {
        path: PathBuf,
        name: String,
        page_index: usize,
        rotation_deg: u16,
    },
    MemoryPdfPage {
        name: String,
        bytes: Arc<Vec<u8>>,
        page_index: usize,
        rotation_deg: u16,
    },
    DiskImage {
        path: PathBuf,
        name: String,
        rotation_deg: u16,
    },
    MemoryImage {
        name: String,
        bytes: Vec<u8>,
        rotation_deg: u16,
    },
}

pub fn classify_merge_path(path: &Path) -> Option<MergeFileKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => Some(MergeFileKind::Pdf),
        "png" | "jpg" | "jpeg" | "bmp" | "webp" => Some(MergeFileKind::Image),
        _ => None,
    }
}

/// Expand any mix of files and folders into per-page visual entries with rendered thumbnails,
/// initially ordered by natural filename + source page index.
pub fn scan_paths_for_merge_pages(paths: &[PathBuf], recursive: bool) -> Vec<MergePageEntry> {
    let mut raw_files = Vec::new();
    let mut seen = HashSet::new();

    for p in paths {
        collect_supported_files(p, recursive, &mut seen, &mut raw_files);
    }

    // Sort source files naturally first before expanding pages.
    raw_files.sort_by(|a, b| {
        let an = a.0.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let bn = b.0.file_name().and_then(|s| s.to_str()).unwrap_or("");
        natural_cmp(an, bn)
    });

    let cjk_font = load_system_font_bytes();
    let mut entries = Vec::new();
    for (path, kind) in raw_files {
        expand_disk_file(path, kind, cjk_font.as_ref(), &mut entries);
    }
    entries
}

/// Build an inspected in-memory image page entry (e.g. directly from SignDrop's signed document).
pub fn entry_from_memory_png(name: String, png_bytes: Vec<u8>) -> Result<MergePageEntry> {
    let img = image::load_from_memory(&png_bytes).context("无法解码待加入合并队列的签名图")?;
    let (w, h) = (img.width() as f32, img.height() as f32);
    let thumb = make_thumbnail(&img);
    let size_bytes = png_bytes.len() as u64;
    let now_secs = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let file_stem = Path::new(&name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.clone());

    Ok(MergePageEntry {
        path: None,
        memory_bytes: Some(png_bytes),
        memory_pdf_bytes: None,
        source_group_key: format!("mem:{}", uuid::Uuid::new_v4()),
        file_name: name,
        file_stem,
        kind: MergeFileKind::Image,
        page_index: 0,
        total_source_pages: 1,
        size_bytes,
        modified_unix_secs: now_secs,
        page_width: w,
        page_height: h,
        thumbnail_rgba: Some(thumb),
        inspect_error: None,
    })
}

/// Merge an arbitrary ordered list of individual pages & images into a single PDF file.
/// Source PDF files referenced by multiple pages are read and parsed only once.
pub fn merge_page_queue_to_file(
    items: &[MergePagePayload],
    options: MergeOptions,
    output_path: &Path,
) -> Result<MergeReport> {
    let mut pdf_docs: Vec<(String, Vec<u8>)> = Vec::new();
    let mut pdf_index_by_path: HashMap<PathBuf, usize> = HashMap::new();
    let mut specs: Vec<MergePageSpec> = Vec::with_capacity(items.len());

    for item in items {
        match item {
            MergePagePayload::DiskPdfPage {
                path,
                name,
                page_index,
                rotation_deg,
            } => {
                let doc_index = if let Some(&idx) = pdf_index_by_path.get(path) {
                    idx
                } else {
                    let bytes = fs::read(path)
                        .with_context(|| format!("读取 PDF 失败: {}", path.display()))?;
                    let idx = pdf_docs.len();
                    pdf_docs.push((name.clone(), bytes));
                    pdf_index_by_path.insert(path.clone(), idx);
                    idx
                };
                specs.push(MergePageSpec::PdfPage {
                    doc_index,
                    page_index: *page_index,
                    rotation_deg: *rotation_deg,
                });
            }
            MergePagePayload::MemoryPdfPage {
                name,
                bytes,
                page_index,
                rotation_deg,
            } => {
                let doc_index = pdf_docs.len();
                pdf_docs.push((name.clone(), bytes.as_ref().clone()));
                specs.push(MergePageSpec::PdfPage {
                    doc_index,
                    page_index: *page_index,
                    rotation_deg: *rotation_deg,
                });
            }
            MergePagePayload::DiskImage {
                path,
                name,
                rotation_deg,
            } => {
                let bytes =
                    fs::read(path).with_context(|| format!("读取图片失败: {}", path.display()))?;
                specs.push(MergePageSpec::Image {
                    name: name.clone(),
                    bytes,
                    rotation_deg: *rotation_deg,
                });
            }
            MergePagePayload::MemoryImage {
                name,
                bytes,
                rotation_deg,
            } => {
                specs.push(MergePageSpec::Image {
                    name: name.clone(),
                    bytes: bytes.clone(),
                    rotation_deg: *rotation_deg,
                });
            }
        }
    }

    let report = merge_page_specs(&pdf_docs, &specs, options)?;
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent).ok();
    }
    fs::write(output_path, &report.pdf_bytes)
        .with_context(|| format!("写入 PDF 失败: {}", output_path.display()))?;
    Ok(report)
}

fn collect_supported_files(
    path: &Path,
    recursive: bool,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<(PathBuf, MergeFileKind)>,
) {
    if path.is_file() {
        if let Some(kind) = classify_merge_path(path) {
            let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if seen.insert(key) {
                out.push((path.to_path_buf(), kind));
            }
        }
        return;
    }

    if path.is_dir()
        && let Ok(read_dir) = fs::read_dir(path)
    {
        let mut children: Vec<PathBuf> = read_dir
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .collect();
        children.sort();
        for child in children {
            if child.is_file() {
                collect_supported_files(&child, false, seen, out);
            } else if recursive && child.is_dir() {
                collect_supported_files(&child, true, seen, out);
            }
        }
    }
}

fn expand_disk_file(
    path: PathBuf,
    kind: MergeFileKind,
    cjk_font: Option<&Arc<Vec<u8>>>,
    out: &mut Vec<MergePageEntry>,
) {
    let Ok(meta) = fs::metadata(&path) else {
        return;
    };
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    let file_stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| file_name.clone());
    let size_bytes = meta.len();
    let modified_unix_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let source_group_key = path.to_string_lossy().to_string();

    match kind {
        MergeFileKind::Pdf => {
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    out.push(MergePageEntry {
                        path: Some(path),
                        memory_bytes: None,
                        memory_pdf_bytes: None,
                        source_group_key,
                        file_name,
                        file_stem,
                        kind,
                        page_index: 0,
                        total_source_pages: 1,
                        size_bytes,
                        modified_unix_secs,
                        page_width: 595.0,
                        page_height: 842.0,
                        thumbnail_rgba: None,
                        inspect_error: Some(format!("读取失败: {e}")),
                    });
                    return;
                }
            };

            let shared_bytes = Arc::new(bytes);
            match render_pdf_page_thumbnails(shared_bytes.clone(), THUMB_MAX_PX, cjk_font.cloned())
            {
                Ok(pages) if !pages.is_empty() => {
                    let total = pages.len();
                    for p in pages {
                        out.push(MergePageEntry {
                            path: Some(path.clone()),
                            memory_bytes: None,
                            memory_pdf_bytes: None,
                            source_group_key: source_group_key.clone(),
                            file_name: file_name.clone(),
                            file_stem: file_stem.clone(),
                            kind,
                            page_index: p.page_index,
                            total_source_pages: total,
                            size_bytes,
                            modified_unix_secs,
                            page_width: p.width_pt,
                            page_height: p.height_pt,
                            thumbnail_rgba: Some(p.thumbnail),
                            inspect_error: None,
                        });
                    }
                }
                Err(render_err) => {
                    // Fallback: still inspect page count with lopdf so valid PDFs without
                    // renderable thumbnails can still be merged cleanly.
                    match inspect_pdf_page_count(&shared_bytes) {
                        Ok(n) if n > 0 => {
                            for idx in 0..n {
                                out.push(MergePageEntry {
                                    path: Some(path.clone()),
                                    memory_bytes: None,
                                    memory_pdf_bytes: None,
                                    source_group_key: source_group_key.clone(),
                                    file_name: file_name.clone(),
                                    file_stem: file_stem.clone(),
                                    kind,
                                    page_index: idx,
                                    total_source_pages: n,
                                    size_bytes,
                                    modified_unix_secs,
                                    page_width: 595.0,
                                    page_height: 842.0,
                                    thumbnail_rgba: None,
                                    inspect_error: None,
                                });
                            }
                        }
                        Err(e) => {
                            out.push(MergePageEntry {
                                path: Some(path),
                                memory_bytes: None,
                                memory_pdf_bytes: None,
                                source_group_key,
                                file_name,
                                file_stem,
                                kind,
                                page_index: 0,
                                total_source_pages: 1,
                                size_bytes,
                                modified_unix_secs,
                                page_width: 595.0,
                                page_height: 842.0,
                                thumbnail_rgba: None,
                                inspect_error: Some(format!("{e} ({render_err})")),
                            });
                        }
                        _ => {}
                    }
                }
                Ok(_) => {}
            }
        }
        MergeFileKind::Image => {
            let (dims, thumb, err) = match image::open(&path) {
                Ok(img) => {
                    let d = (img.width() as f32, img.height() as f32);
                    let t = make_thumbnail(&img);
                    (d, Some(t), None)
                }
                Err(e) => ((595.0, 842.0), None, Some(format!("图片解析失败: {e}"))),
            };
            out.push(MergePageEntry {
                path: Some(path),
                memory_bytes: None,
                memory_pdf_bytes: None,
                source_group_key,
                file_name,
                file_stem,
                kind,
                page_index: 0,
                total_source_pages: 1,
                size_bytes,
                modified_unix_secs,
                page_width: dims.0,
                page_height: dims.1,
                thumbnail_rgba: thumb,
                inspect_error: err,
            });
        }
    }
}

fn make_thumbnail(img: &image::DynamicImage) -> RgbaImage {
    let thumb = img.resize(THUMB_MAX_PX, THUMB_MAX_PX, FilterType::Triangle);
    thumb.to_rgba8()
}

/// Render a high-resolution RGBA image of a single page entry (for Lightbox zoom preview
/// or opening a PDF/image page directly in `智能签名` mode).
pub fn render_entry_hi_res(
    entry: &MergePageEntry,
    rotation_deg: u16,
    max_px: u32,
) -> Result<RgbaImage> {
    let base = match entry.kind {
        MergeFileKind::Pdf => {
            let pdf_bytes = if let Some(ref mem) = entry.memory_pdf_bytes {
                mem.clone()
            } else if let Some(ref p) = entry.path {
                Arc::new(fs::read(p).with_context(|| format!("读取 PDF 失败: {}", p.display()))?)
            } else {
                anyhow::bail!("PDF 来源数据不可用");
            };
            let cjk = load_system_font_bytes();
            let rendered = render_pdf_single_page(pdf_bytes, entry.page_index, max_px, cjk)?;
            rendered.thumbnail
        }
        MergeFileKind::Image => {
            let img = if let Some(ref mem) = entry.memory_bytes {
                image::load_from_memory(mem).context("解码内存图片失败")?
            } else if let Some(ref p) = entry.path {
                image::open(p).with_context(|| format!("打开图片失败: {}", p.display()))?
            } else {
                anyhow::bail!("图片来源数据不可用");
            };
            let resized = if img.width().max(img.height()) > max_px {
                img.resize(max_px, max_px, FilterType::CatmullRom)
            } else {
                img
            };
            resized.to_rgba8()
        }
    };

    let rotated = match rotation_deg % 360 {
        90 => rotate90(&base),
        180 => rotate180(&base),
        270 => rotate270(&base),
        _ => base,
    };
    Ok(rotated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use signdrop_core::inspect_pdf_page_count;

    #[test]
    fn env_folder_per_page_merge_and_thumbnail_test() {
        let Ok(src_dir) = std::env::var("SIGNDROP_TEST_MERGE_DIR") else {
            return;
        };
        let entries = scan_paths_for_merge_pages(&[PathBuf::from(&src_dir)], false);
        assert!(!entries.is_empty());
        let rendered_count = entries
            .iter()
            .filter(|e| e.thumbnail_rgba.is_some())
            .count();
        println!(
            "Expanded {} pages ({} with rendered thumbnails)",
            entries.len(),
            rendered_count
        );

        // Optionally dump first 4 thumbnails for visual verification if SIGNDROP_TEST_THUMB_DIR is set
        if let Ok(thumb_dir) = std::env::var("SIGNDROP_TEST_THUMB_DIR") {
            let _ = fs::create_dir_all(&thumb_dir);
            for (i, e) in entries.iter().take(5).enumerate() {
                if let Some(ref thumb) = e.thumbnail_rgba {
                    let out = Path::new(&thumb_dir).join(format!("thumb_{:02}.png", i + 1));
                    let _ = thumb.save(out);
                }
            }
        }

        if let Ok(out_pdf) = std::env::var("SIGNDROP_TEST_MERGE_OUT") {
            let payloads: Vec<MergePagePayload> = entries
                .iter()
                .filter_map(|e| {
                    let p = e.path.clone()?;
                    match e.kind {
                        MergeFileKind::Pdf => Some(MergePagePayload::DiskPdfPage {
                            path: p,
                            name: e.file_name.clone(),
                            page_index: e.page_index,
                            rotation_deg: 0,
                        }),
                        MergeFileKind::Image => Some(MergePagePayload::DiskImage {
                            path: p,
                            name: e.file_name.clone(),
                            rotation_deg: 0,
                        }),
                    }
                })
                .collect();
            let report =
                merge_page_queue_to_file(&payloads, MergeOptions::default(), Path::new(&out_pdf))
                    .unwrap();
            assert_eq!(
                inspect_pdf_page_count(&report.pdf_bytes).unwrap(),
                entries.len()
            );
        }
    }
}
