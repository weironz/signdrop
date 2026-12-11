use std::fs;
use std::path::Path;
use std::sync::Arc;

use signdrop_core::FontRenderer;

#[cfg(target_os = "windows")]
const SYSTEM_FONT_CANDIDATES: &[&str] = &[
    r"C:\Windows\Fonts\Deng.ttf",
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\simkai.ttf",
    r"C:\Windows\Fonts\segoeui.ttf",
    r"C:\Windows\Fonts\arial.ttf",
];

#[cfg(target_os = "macos")]
const SYSTEM_FONT_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/Library/Fonts/Arial Unicode.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf",
];

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
const SYSTEM_FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

/// Load raw bytes of the first available system CJK/Latin font (used as PDF fallback font).
pub fn load_system_font_bytes() -> Option<Arc<Vec<u8>>> {
    for path in SYSTEM_FONT_CANDIDATES {
        let p = Path::new(path);
        if p.exists()
            && let Ok(bytes) = fs::read(p)
        {
            return Some(Arc::new(bytes));
        }
    }
    None
}

/// Load a crisp system CJK/Latin `.ttf` font for burning date/remark text into exported PNGs.
pub fn load_system_font() -> Option<FontRenderer> {
    for path in SYSTEM_FONT_CANDIDATES {
        let p = Path::new(path);
        if p.exists()
            && let Ok(bytes) = fs::read(p)
            && let Ok(renderer) = FontRenderer::from_bytes(bytes)
        {
            return Some(renderer);
        }
    }

    None
}
