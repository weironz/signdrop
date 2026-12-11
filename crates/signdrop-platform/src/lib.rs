pub mod clipboard;
pub mod dialogs;
pub mod font;
pub mod instance;
pub mod merge_io;
pub mod storage;
pub mod updater;

pub use clipboard::{read_clipboard_image, write_clipboard_image};
pub use dialogs::{
    pick_folder, pick_image_file, pick_merge_files, pick_sign_document_file, save_pdf_file,
    save_png_file,
};
pub use font::{load_system_font, load_system_font_bytes};
pub use instance::terminate_other_instances;
pub use merge_io::{
    MergeFileKind, MergePageEntry, MergePagePayload, classify_merge_path, entry_from_memory_png,
    merge_page_queue_to_file, render_entry_hi_res, scan_paths_for_merge_pages,
};
pub use storage::LocalStorage;
pub use updater::{
    ReleaseInfo, UpdateCheckResult, check_for_update, download_and_apply_update, is_newer_version,
};

/// Return today's local date formatted as `YYYY-MM-DD`.
pub fn today_date_string() -> String {
    let fmt = time::macros::format_description!("[year]-[month]-[day]");
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    now.format(&fmt)
        .unwrap_or_else(|_| "2026-01-01".to_string())
}
