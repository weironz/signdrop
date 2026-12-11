pub mod clipboard;
pub mod dialogs;
pub mod font;
pub mod storage;

pub use clipboard::{read_clipboard_image, write_clipboard_image};
pub use dialogs::{pick_image_file, save_png_file};
pub use font::load_system_font;
pub use storage::LocalStorage;

/// Return today's local date formatted as `YYYY-MM-DD`.
pub fn today_date_string() -> String {
    let fmt = time::macros::format_description!("[year]-[month]-[day]");
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    now.format(&fmt)
        .unwrap_or_else(|_| "2026-01-01".to_string())
}
