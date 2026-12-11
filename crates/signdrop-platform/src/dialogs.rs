use std::path::PathBuf;

/// Open a native OS file picker for image or PDF documents (for smart signing).
pub fn pick_sign_document_file(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter(
            "图片与 PDF 文档",
            &["png", "jpg", "jpeg", "bmp", "webp", "pdf"],
        )
        .add_filter("图片文件", &["png", "jpg", "jpeg", "bmp", "webp"])
        .add_filter("PDF 文档", &["pdf"])
        .pick_file()
}

/// Open a native OS file picker for image files.
pub fn pick_image_file(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("图片文件", &["png", "jpg", "jpeg", "bmp", "webp"])
        .pick_file()
}

/// Open a native OS save dialog for exporting a signed PNG.
pub fn save_png_file(default_filename: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("保存签名后的图片")
        .set_file_name(default_filename)
        .add_filter("PNG 图片", &["png"])
        .save_file()
}

/// Open a native OS folder picker for batch PDF + image merging.
pub fn pick_folder(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}

/// Open a native OS multi-file picker for PDF and image files.
pub fn pick_merge_files(title: &str) -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("PDF 与图片", &["pdf", "png", "jpg", "jpeg", "bmp", "webp"])
        .add_filter("PDF 文档", &["pdf"])
        .add_filter("图片文件", &["png", "jpg", "jpeg", "bmp", "webp"])
        .pick_files()
        .unwrap_or_default()
}

/// Open a native OS save dialog for exporting a merged PDF.
pub fn save_pdf_file(default_filename: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("导出合并后的 PDF")
        .set_file_name(default_filename)
        .add_filter("PDF 文档", &["pdf"])
        .save_file()
}
