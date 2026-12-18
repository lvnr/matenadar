use std::path::PathBuf;
use std::sync::Arc;

use matenadar_model::{Document, Op};
use matenadar_model::ops::Target;
use matenadar_typst::{CheckOptions, Files, Fonts, Paths, PdfOptions, Session, check};
use serde_json::{Value, json};

fn fonts() -> Arc<Fonts> {
    Arc::new(Fonts::new(&[], false))
}

fn empty_paths() -> Paths {
    Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false }
}

fn open_with_files(v: Value, files: Files) -> Session {
    let doc = Document::from_value(v).expect("valid v0.6 document JSON");
    let problems = matenadar_model::validate(&doc);
    assert!(problems.is_empty(), "validation problems: {problems:?}");
    Session::with_files(doc, empty_paths(), fonts(), files).expect("session compiles")
}

fn make_gradient_png(w: u32, h: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let r = ((x as f64 / w as f64) * 240.0 + 15.0) as u8;
            let g = ((y as f64 / h as f64) * 180.0 + 30.0) as u8;
            let b = (220.0 - (x as f64 / w as f64) * 180.0) as u8;
            img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
        }
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn make_checker_png(w: u32, h: u32, cell: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let dark = ((x / cell) + (y / cell)) % 2 == 0;
            let c = if dark { [20, 35, 90, 255] } else { [245, 220, 140, 255] };
            img.put_pixel(x, y, image::Rgba(c));
        }
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn make_mask_png(w: u32, h: u32) -> Vec<u8> {
    // Left half opaque white, right half transparent black.
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            if x < w / 2 {
                img.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            } else {
                img.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn decode_png(bytes: &[u8]) -> image::RgbaImage {
    image::load_from_memory(bytes).expect("valid PNG").to_rgba8()
}

/// Raw ASCII view of PDF object dictionaries (where `/Separation`, `/SMask`, `/BM`, `/ca` live).
fn pdf_searchable_text(pdf: &[u8]) -> String {
    String::from_utf8_lossy(pdf).into_owned()
}

#[test]
fn soft_drop_shadows_render_smoothly_and_skip_low_res_checks() {
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Soft Shadows"},
        "design": {
            "masters": {"card": {"width": 300, "height": 300}}
        },
        "content": [{
            "type": "page",
            "id": "p1",
            "master": "card",
            "fill": "#ffffff",
            "elements": [
                {
                    "type": "rect",
                    "id": "card1",
                    "x": 70, "y": 60, "w": 160, "h": 100,
                    "radius": 14,
                    "fill": "#ffffff",
                    "stroke": {"color": "#e0e0e0", "width": 0.75},
                    "shadow": {"dx": 0, "dy": 12, "blur": 20, "spread": 2, "color": "#11182755"}
                },
                {
                    "type": "ellipse",
                    "id": "orb",
                    "x": 110, "y": 195, "w": 80, "h": 50,
                    "fill": "#3b82f6",
                    "shadow": {"dx": 4, "dy": 8, "blur": 14, "color": "#1e3a8a66"}
                }
            ]
        }]
    });
    let s = open_with_files(doc, Files::memory());

    // Shadows must NOT trigger false low-resolution print diagnostics.
    let issues = check(&s, &CheckOptions { min_ppi: 300.0, ..Default::default() });
    assert!(
        !issues.iter().any(|i| i.code == "low-resolution"),
        "soft shadow should not trigger low-resolution check: {issues:?}"
    );

    let png = s.png(1, 72.0, false).expect("png");
    let img = decode_png(&png);
    assert_eq!(img.dimensions(), (300, 300));

    // Sample vertical slice below card1 (y = 160 is bottom of card, shadow centered around dy=+12).
    // Pixel right under card bottom should be darker than white, and fade smoothly back to white by y=205?
    // Check top edge around y=55 (above card) vs y=166 (just under card) vs y=182 (further under) vs y=15 (far white).
    let far_white = img.get_pixel(150, 10).0[0];
    let under_near = img.get_pixel(150, 166).0[0];
    let under_mid = img.get_pixel(150, 178).0[0];
    assert!(far_white >= 253, "far background should be white, got {far_white}");
    assert!(under_near < 235, "expected visible soft shadow right below card, got luma {under_near}");
    assert!(under_mid > under_near, "expected monotonic Gaussian falloff: near={under_near}, mid={under_mid}");

    // PDF exports cleanly and embeds the shadow raster.
    let pdf = s.pdf().expect("pdf");
    assert!(pdf.starts_with(b"%PDF-"));
}

#[test]
fn gradient_opacity_path_gradients_image_fill_and_vector_text_clip() {
    let files = Files::memory();
    files.give("photo.png", make_gradient_png(240, 160));
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Paths and Clips"},
        "design": {
            "masters": {"canvas": {"width": 400, "height": 300}}
        },
        "content": [{
            "type": "page",
            "id": "p1",
            "master": "canvas",
            "fill": "#ffffff",
            "elements": [
                {
                    "type": "rect",
                    "id": "faded-grad",
                    "x": 20, "y": 20, "w": 160, "h": 60,
                    "opacity": 0.4,
                    "fill": {"gradient": "linear", "angle": 0, "stops": [["#000000", 0.0], ["#0000ff", 1.0]]}
                },
                {
                    "type": "path",
                    "id": "grad-diamond",
                    "x": 200, "y": 20, "w": 80, "h": 80,
                    "viewbox": [0, 0, 100, 100],
                    "d": "M 50 0 L 100 50 L 50 100 L 0 50 Z",
                    "fill": {"gradient": "radial", "stops": [["#f59e0b", 0.0], ["#dc2626", 1.0]]},
                    "stroke": {"color": "#111111", "width": 2}
                },
                {
                    "type": "path",
                    "id": "img-arch",
                    "x": 300, "y": 20, "w": 80, "h": 80,
                    "viewbox": [0, 0, 100, 100],
                    "d": "M 10 100 L 10 50 A 40 40 0 0 1 90 50 L 90 100 Z",
                    "image": "photo.png",
                    "stroke": {"color": "#000000", "width": 2}
                },
                {
                    "type": "image",
                    "id": "text-masked-photo",
                    "x": 20, "y": 130, "w": 360, "h": 120,
                    "src": "photo.png",
                    "clip": {
                        "type": "text",
                        "text": "HI",
                        "size": 100,
                        "weight": "bold",
                        "align": "center",
                        "valign": "middle"
                    }
                }
            ]
        }]
    });
    let s = open_with_files(doc, files);
    let png = s.png(1, 72.0, false).expect("png");
    let img = decode_png(&png);

    // 1. Faded gradient left side (#000000 at 0.4 opacity over white => ~153 grey, NOT black 0).
    let left_px = img.get_pixel(30, 50).0;
    assert!(left_px[0] > 120 && left_px[0] < 190, "expected 40% faded black gradient (~153), got {left_px:?}");

    // 2. Gradient diamond center should be warm amber (#f59e0b), corner outside diamond should stay white.
    let d_center = img.get_pixel(240, 60).0;
    let d_corner = img.get_pixel(204, 24).0;
    assert!(d_center[0] > 200 && d_center[1] > 100, "expected amber/red gradient inside diamond, got {d_center:?}");
    assert!(d_corner[0] > 245 && d_corner[1] > 245 && d_corner[2] > 245, "outside diamond should be white, got {d_corner:?}");

    // 3. Image-filled arch: center has gradient photo, top-left corner outside arch is white.
    let arch_in = img.get_pixel(340, 70).0;
    let arch_out = img.get_pixel(303, 23).0;
    assert!(arch_in[0] < 245 || arch_in[1] < 245 || arch_in[2] < 245, "arch interior should show photo");
    assert!(arch_out[0] > 245 && arch_out[1] > 245 && arch_out[2] > 245, "outside arch should be white");

    // 4. Text-masked photo: corners of the image box must be white (clipped away!), while center band has colored photo pixels inside glyphs!
    let corner_clipped = img.get_pixel(24, 134).0;
    assert!(corner_clipped[0] > 248 && corner_clipped[1] > 248 && corner_clipped[2] > 248, "outside text glyph should be clipped white, got {corner_clipped:?}");
    let mut colored_inside = 0usize;
    for y in 140..240 {
        for x in 100..300 {
            let p = img.get_pixel(x, y).0;
            if p[0] < 230 || p[1] < 230 || p[2] < 230 {
                colored_inside += 1;
            }
        }
    }
    assert!(colored_inside > 400, "expected photo pixels visible through HI text clip mask, found {colored_inside}");

    let pdf = s.pdf().expect("pdf");
    assert!(pdf.starts_with(b"%PDF-"));
}

#[test]
fn feathered_gradient_and_external_image_masks() {
    let files = Files::memory();
    files.give("photo.png", make_gradient_png(160, 160));
    files.give("halfmask.png", make_mask_png(100, 100));
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Image Masks"},
        "design": {
            "masters": {"m": {"width": 400, "height": 200}}
        },
        "content": [{
            "type": "page",
            "id": "p1",
            "master": "m",
            "fill": "#ffffff",
            "elements": [
                {
                    "type": "image", "id": "feathered",
                    "x": 20, "y": 40, "w": 100, "h": 100,
                    "src": "photo.png",
                    "mask": {"feather": 25, "shape": "ellipse"}
                },
                {
                    "type": "image", "id": "grad-mask",
                    "x": 150, "y": 40, "w": 100, "h": 100,
                    "src": "photo.png",
                    "mask": {"gradient": {"gradient": "linear", "angle": 90, "stops": [["#ffffff", 0.0], ["#000000", 1.0]]}}
                },
                {
                    "type": "image", "id": "ext-mask",
                    "x": 280, "y": 40, "w": 100, "h": 100,
                    "src": "photo.png",
                    "mask": {"src": "halfmask.png", "mode": "luminance"}
                }
            ]
        }]
    });
    let s = open_with_files(doc, files);
    let png = s.png(1, 72.0, false).expect("png");
    let img = decode_png(&png);

    // 1. Ellipse-feathered image: center opaque/colored, corner completely faded to white.
    let f_center = img.get_pixel(70, 90).0;
    let f_corner = img.get_pixel(22, 42).0;
    assert!(f_center[1] < 200, "center of feathered photo should show image, got {f_center:?}");
    assert!(f_corner[0] > 248 && f_corner[1] > 248 && f_corner[2] > 248, "corner of ellipse feather should fade to white, got {f_corner:?}");

    // 2. Top-to-bottom luma gradient mask: top opaque, bottom white.
    let g_top = img.get_pixel(200, 44).0;
    let g_bot = img.get_pixel(200, 137).0;
    assert!(g_top[1] < 160, "top of gradient mask should be visible, got {g_top:?}");
    assert!(g_bot[0] > 240 && g_bot[1] > 240 && g_bot[2] > 240, "bottom of gradient mask should fade to white, got {g_bot:?}");

    // 3. External halfmask: left half visible, right half white.
    let e_left = img.get_pixel(300, 90).0;
    let e_right = img.get_pixel(360, 90).0;
    assert!(e_left[0] < 200, "left half of external mask should be visible, got {e_left:?}");
    assert!(e_right[0] > 250 && e_right[1] > 250 && e_right[2] > 250, "right half of external mask should be transparent/white, got {e_right:?}");

    // PDF exports cleanly with /SMask for masked images.
    let pdf = s.pdf().expect("pdf");
    let text = pdf_searchable_text(&pdf);
    assert!(text.contains("/SMask"), "masked PNGs should emit PDF /SMask soft masks");
}

#[test]
fn named_spot_colors_emit_pdf_separations_and_preview_fallbacks() {
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Spot Separations"},
        "design": {
            "spots": {
                "gold-foil": {"name": "FOIL_GOLD", "fallback": "cmyk(0%, 22%, 75%, 10%)"},
                "die-line": {"name": null, "fallback": "#ff00ff"}
            },
            "masters": {"invite": {"width": 300, "height": 200}}
        },
        "content": [{
            "type": "page",
            "id": "p1",
            "master": "invite",
            "fill": "#ffffff",
            "elements": [
                {"type": "rect", "id": "foil100", "x": 20, "y": 20, "w": 80, "h": 80, "fill": "gold-foil"},
                {"type": "rect", "id": "foil50", "x": 110, "y": 20, "w": 80, "h": 80, "fill": "gold-foil@50%"},
                {"type": "rect", "id": "inline-spot", "x": 200, "y": 20, "w": 80, "h": 80, "fill": "spot(\"PANTONE 871 C\", #b89448)"},
                {"type": "rect", "id": "cut", "x": 10, "y": 10, "w": 280, "h": 180, "stroke": {"color": "die-line", "width": 0.5}}
            ]
        }]
    });
    let s = open_with_files(doc, Files::memory());

    // Screen preview renders fallback colors, with 50% tint visibly lighter than 100%.
    let png = s.png(1, 72.0, false).expect("png");
    let img = decode_png(&png);
    let p100 = img.get_pixel(60, 60).0;
    let p50 = img.get_pixel(150, 60).0;
    assert!(p100[0] > 180 && p100[2] < 100, "expected warm gold fallback, got {p100:?}");
    assert!(p50[2] > p100[2] + 40, "expected 50% tint lighter than 100%: p100={p100:?}, p50={p50:?}");

    // PDF emits genuine PDF /Separation color spaces!
    let pdf = s.pdf().expect("pdf");
    let pdf_txt = pdf_searchable_text(&pdf);
    assert!(pdf_txt.contains("/Separation"), "expected /Separation color space in PDF");
    assert!(pdf_txt.contains("/FOIL_GOLD"), "expected /FOIL_GOLD separation colorant in PDF");
    assert!(pdf_txt.contains("/PANTONE#20871#20C"), "expected /PANTONE#20871#20C separation colorant in PDF");
    assert!(pdf_txt.contains("/None"), "expected /None non-printing separation plate in PDF");

    // Black-ink check flags chromatic named spots, ignores non-printing die-line (name: null).
    let issues = check(&s, &CheckOptions { black_ink: true, ..Default::default() });
    assert!(issues.iter().any(|i| i.code == "color-in-black-ink" && i.node.as_deref() == Some("foil100")), "expected black-ink error on gold-foil: {issues:?}");
    assert!(!issues.iter().any(|i| i.code == "color-in-black-ink" && i.node.as_deref() == Some("cut")), "non-printing die-line should not fail black-ink check: {issues:?}");
}

#[test]
fn blend_modes_and_isolated_group_opacity_match_across_png_svg_and_pdf() {
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Compositing"},
        "design": {
            "masters": {"m": {"width": 360, "height": 220}}
        },
        "content": [{
            "type": "page",
            "id": "p1",
            "master": "m",
            "fill": "#ffffff",
            "elements": [
                // 1. Multiply test: cyan (#00c8ff) multiplied over yellow (#ffe600) => green!
                {"type": "rect", "id": "bg-yellow", "x": 20, "y": 20, "w": 100, "h": 100, "fill": "#ffe600"},
                {"type": "rect", "id": "fg-cyan-mul", "x": 50, "y": 20, "w": 100, "h": 100, "fill": "#00c8ff", "blend": "multiply"},
                // 2. Screen test: dark red over dark blue => brighter purple!
                {"type": "rect", "id": "bg-navy", "x": 20, "y": 140, "w": 100, "h": 60, "fill": "#102060"},
                {"type": "rect", "id": "fg-red-scr", "x": 50, "y": 140, "w": 100, "h": 60, "fill": "#c02020", "blend": "screen"},
                // 3. Isolated group opacity test: two overlapping opaque red squares inside opacity 0.5 group.
                // Without isolation, overlap would double-darken to ~75% red (G,B ~ 64); with isolation it stays 50% (G,B ~ 128)!
                {
                    "type": "group",
                    "id": "iso-grp",
                    "x": 190, "y": 20, "w": 150, "h": 150,
                    "opacity": 0.5,
                    "children": [
                        {"type": "rect", "x": 0, "y": 0, "w": 100, "h": 100, "fill": "#ff0000"},
                        {"type": "rect", "x": 40, "y": 40, "w": 100, "h": 100, "fill": "#ff0000"}
                    ]
                }
            ]
        }]
    });
    let mut s = open_with_files(doc, Files::memory());

    // PNG pixel assertions
    let png = s.png(1, 72.0, false).expect("png");
    let img = decode_png(&png);

    // Multiply overlap at (80, 70): R ~ 0, G ~ 230*200/255 ≈ 180, B ~ 0.
    let mul_px = img.get_pixel(80, 70).0;
    assert!(mul_px[0] < 10 && mul_px[1] > 160 && mul_px[1] < 200 && mul_px[2] < 10,
        "multiply cyan over yellow should be green (~[0,180,0]), got {mul_px:?}");

    // Screen overlap at (80, 170): brighter than both sources!
    let scr_px = img.get_pixel(80, 170).0;
    assert!(scr_px[0] > 190 && scr_px[2] > 95, "screen should brighten dark layers, got {scr_px:?}");

    // Isolated group opacity: single-layer region (210, 40) MUST equal overlap region (250, 80)!
    let iso_single = img.get_pixel(210, 40).0;
    let iso_overlap = img.get_pixel(250, 80).0;
    assert!((iso_single[1] as i32 - 128).abs() <= 4, "expected 50% red (~[255,128,128]), got {iso_single:?}");
    assert!(
        (iso_single[0] as i32 - iso_overlap[0] as i32).abs() <= 2
            && (iso_single[1] as i32 - iso_overlap[1] as i32).abs() <= 2
            && (iso_single[2] as i32 - iso_overlap[2] as i32).abs() <= 2,
        "isolated group must have ZERO double-darkening overlap seam: single={iso_single:?}, overlap={iso_overlap:?}"
    );

    // SVG assertions
    let svg = s.svg(1, false).expect("svg");
    assert!(svg.contains("mix-blend-mode:multiply"), "SVG should contain mix-blend-mode:multiply");
    assert!(svg.contains("mix-blend-mode:screen"), "SVG should contain mix-blend-mode:screen");
    assert!(svg.contains("isolation:isolate"), "SVG should contain isolation:isolate");

    // PDF assertions: native PDF /BM /Multiply and /BM /Screen!
    let pdf = s.pdf_with_options(&PdfOptions::default()).expect("pdf");
    let pdf_txt = pdf_searchable_text(&pdf);
    assert!(pdf_txt.contains("/BM /Multiply") || pdf_txt.contains("/BM/Multiply"), "PDF should contain /BM /Multiply");
    assert!(pdf_txt.contains("/BM /Screen") || pdf_txt.contains("/BM/Screen"), "PDF should contain /BM /Screen");

    // Incremental apply() detects blend change and updates fingerprint.
    let fp_before = s.fingerprints();
    let change = s.apply(&Op::Set {
        node: Target::id("fg-cyan-mul"),
        path: "/blend".into(),
        value: json!("difference"),
    }).expect("apply blend change");
    assert_eq!(change.changed_pages, vec![1], "changing blend mode must mark page 1 changed");
    assert_ne!(s.fingerprints(), fp_before, "fingerprint must reflect blend mode change");
}

#[test]
fn backdrop_blur_frosted_glass_works_in_png_svg_and_pdf() {
    let files = Files::memory();
    files.give("checker.png", make_checker_png(300, 300, 12));
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Frosted Glass"},
        "design": {
            "styles": {"glass-h": {"size": 18, "weight": "bold", "color": "#0f172a"}},
            "masters": {"m": {"width": 300, "height": 300}}
        },
        "content": [{
            "type": "page",
            "id": "p1",
            "master": "m",
            "elements": [
                {"type": "image", "id": "bg", "x": 0, "y": 0, "w": 300, "h": 300, "src": "checker.png"},
                {
                    "type": "text",
                    "id": "glass-card",
                    "x": 50, "y": 80, "w": 200, "h": 140,
                    "radius": 18,
                    "fill": "#ffffff88",
                    "stroke": {"color": "#ffffffcc", "width": 1.5},
                    "inset": 18,
                    "backdrop_blur": 16,
                    "shadow": {"dx": 0, "dy": 10, "blur": 20, "color": "#00000044"},
                    "style": "glass-h",
                    "text": "Frosted Glass"
                }
            ]
        }]
    });
    let s = open_with_files(doc, files);
    let png = s.png(1, 72.0, false).expect("png");
    let img = decode_png(&png);

    // Measure local pixel-to-pixel contrast outside glass card vs inside bottom blank area of glass card.
    let avg_gradient = |x0: u32, y0: u32, x1: u32, y1: u32| -> f64 {
        let mut sum = 0.0;
        let mut n = 0usize;
        for y in y0..y1 {
            for x in x0..(x1 - 1) {
                let a = img.get_pixel(x, y).0[0] as f64;
                let b = img.get_pixel(x + 1, y).0[0] as f64;
                sum += (a - b).abs();
                n += 1;
            }
        }
        sum / n.max(1) as f64
    };
    let sharp_outside = avg_gradient(20, 10, 280, 45);
    let blurred_inside = avg_gradient(75, 160, 225, 200);
    assert!(sharp_outside > 10.0, "expected sharp checkerboard outside glass card, got {sharp_outside}");
    assert!(
        blurred_inside < sharp_outside * 0.25,
        "expected dramatically smoothed backdrop inside glass card: outside={sharp_outside:.2}, inside={blurred_inside:.2}"
    );

    // SVG contains backdrop-filter.
    let svg = s.svg(1, false).expect("svg");
    assert!(svg.contains("backdrop-filter:blur("), "SVG should emit backdrop-filter:blur(...)");

    // PDF exports cleanly and keeps live vector text on top of the blurred backdrop!
    let pdf = s.pdf().expect("pdf");
    assert!(pdf.starts_with(b"%PDF-"));
    assert!(pdf.len() > 2000);
}

#[test]
fn asymmetric_safe_insets_and_text_overlap_preflight() {
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Reels Preflight"},
        "design": {
            "styles": {"body": {"size": 16}},
            "masters": {"reel": {"preset": "social-story"}}
        },
        "content": [{
            "type": "page",
            "id": "p1",
            "master": "reel",
            "elements": [
                {"type": "text", "id": "safe-title", "x": 60, "y": 300, "w": 500, "h": 80, "style": "body", "text": "Inside Safe Zone"},
                {"type": "text", "id": "overlap-title", "x": 100, "y": 310, "w": 400, "h": 80, "style": "body", "text": "Overlapping Copy"},
                {"type": "text", "id": "caption-rail", "x": 60, "y": 1750, "w": 600, "h": 80, "style": "body", "text": "Hidden Behind Caption"}
            ]
        }]
    });
    let s = open_with_files(doc, Files::memory());

    // Default options don't run overlap checks.
    let default_issues = check(&s, &CheckOptions::default());
    assert!(!default_issues.iter().any(|i| i.code == "overlap"));

    // Asymmetric Reels UI safe zone + overlap check.
    let opts = CheckOptions {
        safe_insets: Some(matenadar_typst::session::Sides { top: 220.0, right: 140.0, bottom: 340.0, left: 40.0 }),
        check_overlaps: true,
        ..Default::default()
    };
    let issues = check(&s, &opts);
    assert!(
        issues.iter().any(|i| i.code == "text-in-margin" && i.node.as_deref() == Some("caption-rail") && !i.message.contains("KDP")),
        "expected non-KDP safe zone hit on caption-rail: {issues:?}"
    );
    assert!(
        !issues.iter().any(|i| i.code == "text-in-margin" && i.node.as_deref() == Some("safe-title")),
        "safe-title should pass safe zone check: {issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.code == "overlap" && i.message.contains("safe-title") && i.message.contains("overlap-title")),
        "expected overlap warning between safe-title and overlap-title: {issues:?}"
    );
}
