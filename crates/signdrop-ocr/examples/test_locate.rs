use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use signdrop_core::{
    AppConfig, DocumentState, LocateOptions, OcrEngine, compose_document, locate_signature,
};
use signdrop_ocr::RustoOcrEngine;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("Usage: test_locate <doc_image> <sig_png> <output_png>");
        std::process::exit(1);
    }
    let doc_path = PathBuf::from(&args[1]);
    let sig_path = PathBuf::from(&args[2]);
    let out_path = PathBuf::from(&args[3]);

    let t0 = Instant::now();
    let engine = RustoOcrEngine::initialize(None, true)?;
    println!("OCR Engine init: {} ms", t0.elapsed().as_millis());

    let bg = image::open(&doc_path)?.to_rgba8();
    let sig = image::open(&sig_path)?.to_rgba8();

    let t1 = Instant::now();
    let boxes = engine.recognize(&bg)?;
    let ocr_ms = t1.elapsed().as_millis();
    println!(
        "OCR recognize ({}x{}): {} ms, {} text boxes",
        bg.width(),
        bg.height(),
        ocr_ms,
        boxes.len()
    );
    for b in &boxes {
        println!(
            "  [{:.0},{:.0} {:.0}x{:.0}] ({:.2}) {}",
            b.x, b.y, b.w, b.h, b.score, b.text
        );
    }

    let t2 = Instant::now();
    let loc = locate_signature(
        &bg,
        &boxes,
        &[],
        &LocateOptions {
            sig_aspect: sig.height() as f32 / sig.width().max(1) as f32,
            user_name: None,
        },
    );
    println!("Geometric locate: {} us", t2.elapsed().as_micros());
    println!("Fingerprint: {}", loc.fingerprint);
    println!("Date pos: {:?}", loc.date_pos);
    for (i, c) in loc.candidates.iter().enumerate() {
        println!(
            "  Candidate #{i}: label='{}' kind={:?} conf={:.2} rect=({:.0},{:.0},{:.0}x{:.0}) scale={:.1}% center=({:.3},{:.3})",
            c.label,
            c.kind,
            c.confidence,
            c.rect.x,
            c.rect.y,
            c.rect.w,
            c.rect.h,
            c.suggested_scale_pct,
            c.center_x_ratio,
            c.center_y_ratio
        );
    }

    let mut state = DocumentState::from_config(&AppConfig::default(), "2026-12-11".into());
    state.bg_width = bg.width();
    state.bg_height = bg.height();
    state.sig_width = sig.width();
    state.sig_height = sig.height();
    if let Some(best) = loc.candidates.first() {
        state.sig_x_ratio = best.center_x_ratio;
        state.sig_y_ratio = best.center_y_ratio;
        state.sig_scale_pct = best.suggested_scale_pct;
    }
    if let Some((dx, dy)) = loc.date_pos {
        state.date_x_ratio = dx;
        state.date_y_ratio = dy;
    }

    let font = std::fs::read(r"C:\Windows\Fonts\Deng.ttf")
        .ok()
        .and_then(|b| signdrop_core::FontRenderer::from_bytes(b).ok());
    let composed = compose_document(&bg, Some(&sig), &state, font.as_ref());
    composed.save(&out_path)?;
    println!("Saved composed output to {}", out_path.display());
    Ok(())
}
