pub mod compositor;
pub mod extractor;
pub mod locator;
pub mod model;
pub mod pdf_merge;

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
pub use pdf_merge::{
    ImageCompression, MergeOptions, MergePageSpec, MergeReport, MergeSource, PdfPageSizeMode,
    RenderedPdfPage, inspect_pdf_page_boxes, inspect_pdf_page_count, merge_page_specs,
    merge_sources, natural_cmp, render_pdf_page_thumbnails, render_pdf_single_page,
    sort_by_natural_name, stamp_signature_on_pdf,
};
