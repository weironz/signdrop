use std::path::PathBuf;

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
