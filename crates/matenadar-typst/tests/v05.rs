use std::path::PathBuf;
use std::sync::Arc;

use matenadar_model::{Document, Op};
use matenadar_typst::{CheckOptions, Editor, Files, Fonts, Paths, Session};
use serde_json::{Value, json};

fn tiny_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x & 255) as u8, (y & 255) as u8, 128, 255]);
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode png");
    out
}

fn tiny_jpeg(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(width, height, |x, y| image::Rgb([(x & 255) as u8, (y & 255) as u8, 90]));
    let mut out = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
    img.write_with_encoder(enc).expect("encode jpeg");
    out
}

fn base_doc(content: Value) -> Document {
    Document::from_value(json!({
        "matenadar": "1",
        "meta": {"title": "v0.5 test"},
        "design": {
            "base": {"font": "Libertinus Serif", "size": 11, "line_height": 1.35},
            "masters": {
                "page": {
                    "width": "6in",
                    "height": "9in",
                    "margins": {"top": "0.5in", "bottom": "0.5in", "inside": "0.5in", "outside": "0.5in"}
                }
            }
        },
        "content": content
    }))
    .expect("valid v0.5 doc")
}

#[test]
fn header_info_parses_png_and_jpeg_without_full_decode() {
    let png = tiny_png(123, 77);
    let jpg = tiny_jpeg(210, 140);
    let files = Files::memory();
    files.give("a.png", png);
    files.give("b.jpg", jpg);

    let pi = files.header_info("a.png").expect("png info");
    assert_eq!((pi.width, pi.height), (123, 77));

    let ji = files.header_info("b.jpg").expect("jpeg info");
    assert_eq!((ji.width, ji.height), (210, 140));
}

#[test]
fn meta_only_images_lay_out_and_materialize_when_bytes_arrive() {
    let files = Files::memory();
    files.give_meta("art/hero.png", 600, 400, Some(300.0), 1);
    assert!(files.exists("art/hero.png"));
    assert_eq!(files.header_info("art/hero.png").map(|i| (i.width, i.height)), Some((600, 400)));

    let doc = base_doc(json!([{
        "type": "page", "id": "p1", "master": "page",
        "elements": [{
            "type": "image", "id": "hero", "src": "art/hero.png",
            "x": "0.5in", "y": "0.5in", "w": "3in", "h": "2in"
        }]
    }]));

    let fonts = Arc::new(Fonts::new(&[], false));
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    let session = Session::with_files(doc, paths, fonts, files.clone()).expect("open with meta-only image");
    assert_eq!(session.page_count(), 1);
    assert!(session.problems().is_empty(), "meta-only image should not report missing file: {:?}", session.problems());

    // Low-resolution check reads meta dimensions accurately (600px / 3in = 200 ppi < 300 ppi).
    let diags = matenadar_typst::check::check(&session, &CheckOptions { min_ppi: 300.0, ..Default::default() });
    assert!(diags.iter().any(|d| d.code == "low-resolution"), "expected low-resolution diagnostic from meta dims");

    // Once real bytes arrive, rendering materializes the raster image on demand.
    files.give("art/hero.png", tiny_png(600, 400));
    let (_, _, rgba) = session.rgba(1, 1.0, false).expect("render rgba");
    assert!(rgba.chunks_exact(4).any(|px| px[2] == 128 && px[3] == 255), "rendered page should contain materialized pixels");
}

#[test]
fn deferred_editor_matches_eager_diagnostics() {
    let files = Files::memory();
    files.give("art/small.png", tiny_png(120, 120));
    let doc = base_doc(json!([{
        "type": "page", "id": "p1", "master": "page",
        "elements": [{
            "type": "image", "id": "img", "src": "art/small.png",
            "x": "0.5in", "y": "0.5in", "w": "3in", "h": "3in"
        }]
    }]));
    let fonts = Arc::new(Fonts::new(&[], false));
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    let opts = CheckOptions { min_ppi: 300.0, ..Default::default() };

    let s1 = Session::with_files(doc.clone(), paths.clone(), fonts.clone(), files.clone()).expect("open eager");
    let s2 = Session::with_files(doc, paths, fonts, files).expect("open deferred");
    let eager = Editor::new(s1, opts.clone());
    let mut deferred = Editor::new_deferred(s2, opts);
    assert_eq!(deferred.diagnostics().len(), eager.diagnostics().len());
    let after = deferred.ensure_checked();
    assert_eq!(after.len(), eager.diagnostics().len());
    assert_eq!(after[0].code, eager.diagnostics()[0].code);
}

#[test]
fn rust_balanced_paragraphs_with_runs_and_decorative_outlines_keep_line_counts() {
    let doc = base_doc(json!([{
        "type": "page", "id": "p1", "master": "page",
        "elements": [
            {
                "type": "text", "id": "knockout", "x": 60, "y": 80, "w": 240, "h": 260, "decorative": true,
                "blocks": [{
                    "type": "p", "id": "p-k",
                    "set": {"balance": true, "align": "center", "wrap": "pretty", "italic": true, "outline": {"width": 6, "color": "#ffffff"}},
                    "content": [
                        {"text": "In January 1818, it was published as "},
                        {"text": "Frankenstein", "italic": false},
                        {"text": ", a work that still endures."}
                    ]
                }]
            },
            {
                "type": "text", "id": "words", "x": 60, "y": 80, "w": 240, "h": 260,
                "blocks": [{
                    "type": "p", "id": "p-w",
                    "set": {"balance": true, "align": "center", "wrap": "pretty", "italic": true},
                    "content": [
                        {"text": "In January 1818, it was published as "},
                        {"text": "Frankenstein", "italic": false},
                        {"text": ", a work that still endures."}
                    ]
                }]
            }
        ]
    }]));

    let fonts = Arc::new(Fonts::new(&[], false));
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    let session = Session::with_files(doc, paths, fonts, Files::memory()).expect("open");
    let report = matenadar_typst::inspect::report(&session);
    assert_eq!(report.len(), 1);
    let pw = report[0].nodes.iter().find(|n| n.id == "p-w").expect("p-w node");
    let pk = report[0].nodes.iter().find(|n| n.id == "p-k").expect("p-k node");
    // Foreground and decorative outline should sit at matching vertical bounds (outline adds ~3pt half-stroke).
    assert!((pw.rect.y0 - pk.rect.y0).abs() < 6.0, "outline and foreground misaligned vertically: {pw:?} vs {pk:?}");
    assert!((pw.rect.y1 - pk.rect.y1).abs() < 6.0, "outline and foreground height mismatch: {pw:?} vs {pk:?}");
    assert!(pw.rect.x1 - pw.rect.x0 < 235.0, "balanced paragraph should narrow below frame width: {pw:?}");
}

#[test]
fn multi_file_incremental_edits_report_only_touched_pages() {
    let pages: Vec<Value> = (1..=6)
        .map(|i| {
            json!({
                "type": "page", "id": format!("pg-{i}"), "master": "page",
                "elements": [{
                    "type": "text", "id": format!("t-{i}"), "x": 50, "y": 50, "w": 260,
                    "blocks": [{"type": "p", "id": format!("p-{i}"), "text": format!("Page {i} original text")}]
                }]
            })
        })
        .collect();
    let doc = base_doc(Value::Array(pages));
    let fonts = Arc::new(Fonts::new(&[], false));
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    let mut session = Session::with_files(doc, paths, fonts, Files::memory()).expect("open");
    assert_eq!(session.page_count(), 6);

    let ops: Vec<Op> = serde_json::from_value(json!([
        {"op": "set", "id": "p-1", "path": "/text", "value": "Page 1 edited"},
        {"op": "set", "id": "p-6", "path": "/text", "value": "Page 6 edited"}
    ]))
    .expect("valid ops");
    let changes = session.apply_all(&ops).expect("apply wide edit");
    assert_eq!(changes.changed_pages, vec![1, 6]);
}
