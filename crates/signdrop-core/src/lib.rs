pub mod compositor;
pub mod extractor;
pub mod locator;
pub mod model;

pub use compositor::{FontRenderer, compose_document, encode_png, tint_and_rotate_signature};
pub use extractor::{ExtractOptions, extract_signature};
pub use locator::{
    CandidateKind, CandidateSlot, LocateOptions, LocateResult, OcrEngine, TextBox,
    compute_template_fingerprint, detect_table_grid, locate_signature,
};
pub use model::{
    AppConfig, BoxRect, DocumentState, DragMode, HitResult, InkPreset, LayerTarget, SignatureMeta,
    TemplateMemory, parse_hex_rgb, rgb_to_hex,
};
