use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn serve_full_protocol_cache_files_and_exports() {
    let bin = env!("CARGO_BIN_EXE_matenadar");
    let mut child = Command::new(bin)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn matenadar serve");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut call = |id: u64, method: &str, params: Value| -> Value {
        let req = json!({"id": id, "method": method, "params": params});
        writeln!(stdin, "{req}").expect("write request");
        stdin.flush().expect("flush");
        let mut line = String::new();
        stdout.read_line(&mut line).expect("read reply");
        let v: Value = serde_json::from_str(&line).expect("json reply");
        assert!(v.get("error").is_none(), "method {method} failed: {v}");
        v["result"].clone()
    };

    let tmp = std::env::temp_dir().join(format!("matenadar-serve-test-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("mkdir");
    let img_path = tmp.join("sample.png");
    let black_png = include_bytes!("../../matenadar-typst/tests/black.png");
    std::fs::write(&img_path, black_png).expect("write png");

    // 1. ping
    let ping = call(1, "ping", json!({}));
    assert_eq!(ping["ok"], json!(true));

    // 2. add_files maps virtual path to disk path without base64 copying
    let added = call(2, "add_files", json!({"paths": {"images/sample.png": img_path.to_str().unwrap()}}));
    assert_eq!(added["added"], json!(1));

    let doc = json!({
        "matenadar": "1",
        "meta": {"title": "Serve Test"},
        "design": {
            "base": {"font": "Libertinus Serif", "size": 11, "line_height": 1.35},
            "masters": {
                "page": {
                    "width": "5in",
                    "height": "8in",
                    "margins": {"top": 54, "bottom": 54, "inside": 54, "outside": 54}
                }
            }
        },
        "content": [
            {
                "type": "section", "id": "s1", "master": "page",
                "flow": [
                    {"type": "h", "id": "h1", "level": 1, "text": "Hello Serve"},
                    {"type": "p", "id": "p1", "text": "Laid out natively via JSON-lines daemon."}
                ]
            },
            {
                "type": "page", "id": "art", "master": "page",
                "elements": [
                    {"type": "image", "id": "im1", "src": "images/sample.png", "x": 72, "y": 72, "w": 72, "h": 72}
                ]
            }
        ]
    });

    // 3. assets
    let assets = call(3, "assets", json!({"doc": doc}));
    assert_eq!(assets["files"], json!(["images/sample.png"]));

    // 4. open with cache_key (miss)
    let o1 = call(4, "open", json!({"doc": doc, "system_fonts": false, "embedded_fonts": true, "cache_key": "k1"}));
    assert_eq!(o1["pages"], json!(2));
    assert_eq!(o1["cache_hit"], json!(false));

    // 5. open with same cache_key (hit)
    let o2 = call(5, "open", json!({"doc": doc, "system_fonts": false, "embedded_fonts": true, "cache_key": "k1"}));
    assert_eq!(o2["pages"], json!(2));
    assert_eq!(o2["cache_hit"], json!(true));

    // 6. fingerprint, pages, spreads, blank_pages
    let fps = call(6, "fingerprint", json!({}));
    assert_eq!(fps.as_array().unwrap().len(), 2);
    let blanks = call(7, "blank_pages", json!({"dpi": 24}));
    assert_eq!(blanks, json!([]));

    // 7. render_batch to disk
    let batch_dir = tmp.join("batch");
    let batch = call(8, "render_batch", json!({"pages": [1, 2], "format": "jpeg", "dpi": 72, "quality": 82, "out_dir": batch_dir.to_str().unwrap()}));
    assert_eq!(batch["pages"].as_array().unwrap().len(), 2);
    assert!(batch_dir.join("p-0001.jpg").is_file());
    assert!(batch_dir.join("p-0002.jpg").is_file());

    // 8. pdf directly to disk with timestamp & tagged: false
    let pdf_path = tmp.join("out.pdf");
    let pdf = call(9, "pdf", json!({"out": pdf_path.to_str().unwrap(), "tagged": false, "timestamp": "2026-01-01T00:00:00Z"}));
    assert_eq!(pdf["pages"], json!(2));
    let pdf_bytes = std::fs::read(&pdf_path).expect("read pdf");
    assert_eq!(&pdf_bytes[..5], b"%PDF-");

    // 9. epub directly to disk
    let epub_path = tmp.join("out.epub");
    let epub = call(10, "epub", json!({"out": epub_path.to_str().unwrap(), "layout": "reflowable", "modified": "2026-01-01T00:00:00Z"}));
    assert!(epub["bytes"].as_u64().unwrap() > 500);
    let epub_bytes = std::fs::read(&epub_path).expect("read epub");
    assert_eq!(&epub_bytes[..2], b"PK");

    // 10. apply mutates & detaches from LRU cache cleanly
    let edited = call(11, "apply", json!({"ops": [{"op": "insert-text", "id": "p1", "offset": 0, "text": "Updated: "}]}));
    assert_eq!(edited["changed_pages"], json!([1]));
    let o3 = call(12, "open", json!({"doc": doc, "system_fonts": false, "embedded_fonts": true, "cache_key": "k1"}));
    assert_eq!(o3["cache_hit"], json!(false), "mutation should have evicted k1 from LRU cache");

    // 11. quit cleanly
    let q = call(13, "quit", json!({}));
    assert_eq!(q, json!(true));
    let status = child.wait().expect("wait child");
    assert!(status.success());

    let _ = std::fs::remove_dir_all(&tmp);
}
