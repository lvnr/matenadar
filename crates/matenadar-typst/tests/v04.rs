use std::path::PathBuf;
use std::sync::Arc;

use matenadar_model::{Document, walk};
use matenadar_typst::{Files, Fonts, Paths, PdfOptions, Session};
use serde_json::{Value, json};

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn gradient_rgba_png(width: u32, height: u32, transparent_pixel: bool) -> Vec<u8> {
    let mut img = image::RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255) / width.max(1)) as u8;
            let g = ((y * 255) / height.max(1)) as u8;
            let b = (((x ^ y) * 3) & 0xff) as u8;
            let a = if transparent_pixel && x == 10 && y == 10 { 80 } else { 255 };
            img.put_pixel(x, y, image::Rgba([r, g, b, a]));
        }
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode png");
    out
}

fn base_doc(content: Value) -> Document {
    Document::from_value(json!({
        "matenadar": "1",
        "meta": {"title": "v0.4 test"},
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
    .expect("valid v0.4 doc")
}

#[test]
fn opaque_rgba_png_converts_to_dct_jpeg_without_smask() {
    let opaque_png = gradient_rgba_png(300, 300, false);
    let transparent_png = gradient_rgba_png(300, 300, true);

    let files = Files::memory();
    files.give("images/opaque.png", opaque_png.clone());
    files.give("images/alpha.png", transparent_png);

    let fonts = Arc::new(Fonts::new(&[], false));
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };

    let doc_opaque = base_doc(json!([{
        "type": "page", "id": "p1", "master": "page",
        "elements": [{
            "type": "image", "id": "img1", "src": "images/opaque.png",
            "x": "0.5in", "y": "0.5in", "w": "3in", "h": "3in", "fit": "stretch"
        }]
    }]));
    let s1 = Session::with_files(doc_opaque, paths.clone(), fonts.clone(), files.clone()).expect("open opaque");
    let pdf_lossless = s1.pdf_with_options(&PdfOptions { tagged: Some(false), ..Default::default() }).expect("pdf lossless");
    let pdf_jpeg = s1
        .pdf_with_options(&PdfOptions {
            tagged: Some(false),
            max_ppi: Some(300.0),
            jpeg_quality: Some(90),
            timestamp: Some("2026-01-01T00:00:00Z".into()),
            ..Default::default()
        })
        .expect("pdf jpeg");

    assert!(contains_bytes(&pdf_jpeg, b"/DCTDecode"), "opaque RGBA PNG should re-encode as DCT JPEG");
    assert!(!contains_bytes(&pdf_jpeg, b"/SMask"), "opaque RGBA PNG must not emit PDF SMask");
    assert!(
        pdf_jpeg.len() < pdf_lossless.len(),
        "JPEG PDF ({} B) should be smaller than lossless PNG PDF ({} B)",
        pdf_jpeg.len(),
        pdf_lossless.len()
    );

    // Real transparency must stay lossless PNG with SMask preserved.
    let doc_alpha = base_doc(json!([{
        "type": "page", "id": "p1", "master": "page",
        "elements": [{
            "type": "image", "id": "img1", "src": "images/alpha.png",
            "x": "0.5in", "y": "0.5in", "w": "3in", "h": "3in", "fit": "stretch"
        }]
    }]));
    let s2 = Session::with_files(doc_alpha, paths, fonts, files).expect("open alpha");
    let pdf_alpha = s2
        .pdf_with_options(&PdfOptions {
            tagged: Some(false),
            max_ppi: Some(300.0),
            jpeg_quality: Some(90),
            ..Default::default()
        })
        .expect("pdf alpha");
    assert!(contains_bytes(&pdf_alpha, b"/SMask"), "genuinely transparent PNG must retain its SMask");
}

#[test]
fn jpeg_render_blank_pages_and_mapped_files_work() {
    let dir = std::env::temp_dir().join(format!("matenadar-v04-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let disk_img = dir.join("disk-gradient.png");
    std::fs::write(&disk_img, gradient_rgba_png(128, 128, false)).expect("write img");

    let files = Files::memory();
    files.give_path("images/mapped.png", &disk_img);
    assert!(files.exists("images/mapped.png"));
    assert!(files.version("images/mapped.png").is_some());

    let doc = base_doc(json!([
        {
            "type": "section", "id": "s1", "master": "page",
            "flow": [
                {"type": "h", "id": "h1", "level": 1, "text": "Chapter One"},
                {"type": "p", "id": "p1", "text": "A paragraph with plenty of words so this page has visible ink and is clearly not blank."}
            ]
        },
        {
            "type": "page", "id": "blank", "master": "page",
            "elements": []
        },
        {
            "type": "page", "id": "art", "master": "page",
            "elements": [{
                "type": "image", "id": "img1", "src": "images/mapped.png",
                "x": "1in", "y": "1in", "w": "2in", "h": "2in"
            }]
        }
    ]));
    let fonts = Arc::new(Fonts::new(&[], false));
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    let s = Session::with_files(doc, paths, fonts, files).expect("open session");

    assert_eq!(s.page_count(), 3);
    let blanks = s.blank_pages(24.0, 0.0004);
    assert_eq!(blanks, vec![2], "only page 2 should be detected as blank");

    let (w, h, jpg) = s.jpeg(1, 72.0, false, 82, false).expect("render jpeg");
    assert_eq!((w, h), (432, 648));
    assert_eq!(&jpg[0..2], &[0xff, 0xd8], "JPEG magic bytes");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ast_walkers_detect_tracking_and_bleed_plates_without_serialization() {
    let plain = base_doc(json!([{
        "type": "section", "id": "s1", "master": "page",
        "flow": [{"type": "p", "id": "p1", "text": "Plain text"}]
    }]));
    assert!(!walk::has_tracking(&plain));
    assert!(!walk::has_bleed_plates(&plain));

    let tracked = base_doc(json!([{
        "type": "section", "id": "s1", "master": "page",
        "flow": [{
            "type": "p", "id": "p1",
            "content": [{"text": "Tracked", "tracking": "0.05em"}]
        }]
    }]));
    assert!(walk::has_tracking(&tracked));

    let plated = base_doc(json!([{
        "type": "section", "id": "s1", "master": "page",
        "flow": [{"type": "figure", "id": "f1", "src": "images/x.png", "plate": "bleed"}]
    }]));
    assert!(walk::has_bleed_plates(&plated));
}
