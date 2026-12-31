//! One edit after another. Whatever a session keeps from the layout before,
//! it says what one just opened on the same document says.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use matenadar_model::block::{Block, Heading, Para, plain_text};
use matenadar_model::walk::{Node, walk};
use matenadar_model::{Document, Op};
use matenadar_typst::caret::text_lines;
use matenadar_typst::{Files, Fonts, Paths, PdfAttachmentData, PdfOptions, Session, inspect};
use serde_json::{Value, json};

fn fonts() -> Arc<Fonts> {
    static FONTS: OnceLock<Arc<Fonts>> = OnceLock::new();
    FONTS.get_or_init(|| Arc::new(Fonts::new(&[], false))).clone()
}

fn open(doc: &Document, files: &Files) -> Session {
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    Session::with_files(doc.clone(), paths, fonts(), files.clone()).expect("layout")
}

fn picture(shade: u8) -> Vec<u8> {
    let mut png = Vec::new();
    let img = image::RgbImage::from_fn(40, 20, |x, _| image::Rgb([if x < 20 { shade } else { 255 }; 3]));
    image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    png
}

fn files() -> Files {
    let files = Files::memory();
    files.give("half.png", picture(0));
    files
}

const WORDS: [&str; 20] = [
    "the", "night", "shift", "kept", "its", "own", "hours", "and", "river", "below", "ran", "black", "under", "lamps", "while", "somebody", "counted",
    "crates", "by", "hand",
];

fn words(seed: usize, n: usize) -> String {
    let mut out: Vec<&str> = (0..n).map(|i| WORDS[(seed * 7 + i * 5 + i * i) % WORDS.len()]).collect();
    out.push("end.");
    out.join(" ")
}

fn document(v: &Value) -> Document {
    Document::from_json(&v.to_string()).expect("document")
}

fn book() -> Document {
    document(&book_json())
}

/// A book of two chapters with a list of figures, notes, boxes and drop caps.
fn book_json() -> Value {
    let paragraphs = |from: usize, n: usize| (from..from + n).map(|i| json!({"type": "p", "id": format!("p{i}"), "text": words(i, 30 + i * 7 % 60)}));
    let mut one: Vec<Value> = vec![json!({"type": "h", "level": 1, "id": "h1", "text": "The river"})];
    one.extend(paragraphs(1, 12));
    one.insert(4, json!({"type": "box", "id": "box", "fill": "#eeeeee", "blocks": [
        {"type": "p", "id": "in1", "text": words(40, 12)}, {"type": "p", "id": "in2", "text": words(41, 30)}
    ]}));
    one.insert(6, json!({"type": "figure", "id": "fig", "src": "half.png", "h": "1in", "caption": "A half"}));
    one.insert(9, json!({"type": "p", "id": "asks", "content": ["See page ", {"ref": "p20"}, " and mind the note", {"note": ["Below."]}, " there."]}));
    let mut two: Vec<Value> = vec![json!({"type": "h", "level": 1, "id": "h2", "text": "The lamps"})];
    two.extend(paragraphs(20, 10));
    two.insert(1, json!({"type": "p", "id": "drop", "text": words(50, 60), "set": {"drop_cap": {"lines": 2}}}));
    json!({
        "matenadar": "1",
        "meta": {"title": "Steps"},
        "design": {
            "base": {"font": "Libertinus Serif", "size": 10, "line_height": "14pt"},
            "figures": {}, "styles": {"body": {"align": "justify", "indent": "1em"}},
            "masters": {"body": {"width": "5in", "height": "7in", "margins": {"top": 54, "bottom": 54, "inside": 54, "outside": 45},
                "foreground": [{"type": "text", "id": "folio", "x": 170, "y": 470, "w": 20, "content": [{"field": "page"}]}]}}
        },
        "content": [
            {"type": "section", "id": "front", "master": "body", "flow": [{"type": "toc", "id": "toc"}, {"type": "lof", "id": "lof"}]},
            {"type": "section", "id": "s1", "master": "body", "flow": one},
            {"type": "section", "id": "s2", "master": "body", "flow": two}
        ]
    })
}

fn op(v: Value) -> Op {
    serde_json::from_value(v).expect("an operation")
}

/// Gives a paragraph other words, as runs (plain words come before them).
fn worded(s: &Session, id: &str, content: Value) -> Vec<Op> {
    let mut ops = vec![op(json!({"op": "set", "id": id, "path": "/content", "value": content}))];
    walk(s.document(), &mut |_, node| {
        if let Node::Block(Block::P(Para { text: Some(_), id: Some(own), .. }) | Block::H(Heading { text: Some(_), id: Some(own), .. })) = node
            && own == id
        {
            ops.push(op(json!({"op": "unset", "id": id, "path": "/text"})));
        }
    });
    ops
}

fn typed(id: &str, at: usize, text: &str) -> Op {
    op(json!({"op": "insert-text", "id": id, "offset": at, "text": text}))
}

/// The words of a paragraph or heading.
fn text_of(s: &Session, id: &str) -> String {
    let mut text = String::new();
    walk(s.document(), &mut |_, node| {
        if let Node::Block(b @ (Block::P(_) | Block::H(_))) = node
            && b.id() == Some(id)
        {
            let (words, content) = match b {
                Block::P(p) => (&p.text, &p.content),
                Block::H(h) => (&h.text, &h.content),
                _ => unreachable!(),
            };
            text = words.clone().unwrap_or_else(|| plain_text(content));
        }
    });
    text
}

/// Every id in the document, in order.
fn ids(s: &Session) -> Vec<String> {
    fn collect(v: &Value, ids: &mut Vec<String>) {
        match v {
            Value::Array(a) => a.iter().for_each(|v| collect(v, ids)),
            Value::Object(o) => {
                ids.extend(o.get("id").and_then(Value::as_str).map(str::to_string));
                o.values().for_each(|v| collect(v, ids));
            }
            _ => {}
        }
    }
    let mut ids = Vec::new();
    collect(s.json(), &mut ids);
    ids
}

/// Everything a session says of its layout.
fn said(s: &Session) -> Vec<(&'static str, String)> {
    let ids = ids(s);
    let points = [(80.0, 90.0), (150.0, 200.0), (210.5, 333.0), (120.0, 440.0)];
    let hits: Vec<_> = (1..=s.page_count()).flat_map(|p| points.map(|(x, y)| s.locate(p, x, y))).collect();
    let js = |v: Value| v.to_string();
    vec![
        ("the pages", js(json!(s.pages()))),
        ("the prints", js(json!(s.fingerprints()))),
        ("the problems", js(json!(s.problems()))),
        ("the warnings", js(json!(s.warnings()))),
        ("the places", format!("{:?}", ids.iter().map(|id| s.position(id)).collect::<Vec<_>>())),
        ("the report", js(json!(inspect::report(s)))),
        ("the hits", format!("{hits:?}")),
        ("the fonts", js(json!(s.fonts_used()))),
    ]
}

/// Checks a session against one opened on the document it has now.
fn assert_fresh(s: &Session, files: &Files, after: &str) {
    assert_eq!(s.stale(), None, "after {after}");
    let fresh = open(s.document(), files);
    for ((what, kept), (_, new)) in said(s).into_iter().zip(said(&fresh)) {
        assert_eq!(kept, new, "{what} after {after}");
    }
    assert!(s.pdf() == fresh.pdf(), "the PDF after {after}");
}

/// Applies operations one at a time, each checked; gives how many of them
/// laid out alone what they change.
fn steps(s: &mut Session, files: &Files, ops: impl IntoIterator<Item = Op>) -> usize {
    ops.into_iter().filter(|op| step(s, files, std::slice::from_ref(op))).count()
}

/// Applies operations together, checked; gives whether that laid out alone
/// what they change.
fn step(s: &mut Session, files: &Files, ops: &[Op]) -> bool {
    let after = serde_json::to_string(ops).unwrap();
    let (looks, patches) = (s.fingerprints(), s.patches());
    let change = s.apply_all(ops).unwrap_or_else(|e| panic!("{after}: {e}"));
    let now = s.fingerprints();
    let changed: Vec<usize> = (0..now.len()).filter(|&i| looks.get(i) != now.get(i)).map(|i| i + 1).collect();
    assert_eq!(change.changed_pages, changed, "the pages said to have changed after {after}");
    assert_fresh(s, files, &after);
    s.patches() > patches
}

#[test]
fn typing_lays_out_the_paragraph_alone() {
    let files = files();
    let mut s = open(&book(), &files);
    // Room to spare on the last line.
    let start = text_of(&s, "p2").find(' ').unwrap();
    let ops = ["q", "i", "t", " "].iter().enumerate().map(|(i, c)| typed("p2", start + i, c));
    let mut alone = steps(&mut s, &files, ops);
    // Taken back a letter at a time, and in other paragraphs.
    alone += steps(&mut s, &files, (0..4).rev().map(|i| op(json!({"op": "delete-text", "id": "p2", "start": start + i, "end": start + i + 1}))));
    alone += steps(&mut s, &files, [typed("p24", 3, "x"), typed("in1", 3, "y"), typed("p2", 0, "z")]);
    assert_eq!(alone, 11);
}

/// Types in the first, a middle and the last line of each paragraph that runs
/// over the end of a page or a column. Gives how many letters there were, and
/// how many of them laid out the paragraph alone.
fn type_over_breaks(doc: &Value) -> (usize, usize) {
    let files = files();
    let mut s = open(&document(doc), &files);
    let (mut letters, mut alone) = (0, 0);
    for id in ids(&s).iter().filter(|id| id.starts_with('p')) {
        let lines = text_lines(&s, id);
        if !lines.windows(2).any(|w| w[0].page != w[1].page || w[1].rect.y0 < w[0].rect.y0) {
            continue;
        }
        let text = text_of(&s, id);
        let at = [0, lines.len() / 2, lines.len() - 1].map(|n| lines[n].start + text[lines[n].start..].find(' ').unwrap_or(0));
        for at in at.into_iter().rev() {
            letters += 1;
            alone += steps(&mut s, &files, [typed(id, at, "i")]);
        }
    }
    (letters, alone)
}

#[test]
fn a_paragraph_that_runs_over_a_page_is_laid_out_alone_too() {
    let mut doc = book_json();
    // Enough of them for some to run over.
    let more = |from: usize| (from..from + 30).map(|i| json!({"type": "p", "id": format!("p{i}"), "text": words(i, 60 + i * 11 % 50)}));
    doc["content"][1]["flow"].as_array_mut().unwrap().extend(more(100));
    let (letters, alone) = type_over_breaks(&doc);
    assert!(letters >= 15 && alone * 10 >= letters * 6, "{alone} of {letters}");

    // Over the end of a column, and with notes at the foot of the pages.
    doc["design"]["masters"]["body"]["columns"] = json!(2);
    let (letters, alone) = type_over_breaks(&doc);
    assert!(letters >= 15 && alone * 10 >= letters * 6, "{alone} of {letters} in columns");
    doc["design"]["masters"]["body"]["columns"] = json!(1);
    for (n, p) in doc["content"][1]["flow"].as_array_mut().unwrap().iter_mut().enumerate() {
        if n % 4 == 3 && p["type"] == "p" {
            let id = format!("n{n}");
            *p = json!({"type": "p", "id": id, "content": [words(n, 25), {"note": [words(n, 12)]}, " and so on."]});
        }
    }
    // Where a note takes some of the room, the whole is laid out.
    let (letters, alone) = type_over_breaks(&doc);
    assert!(letters >= 12 && alone > 0, "{alone} of {letters} with notes");
}

#[test]
fn a_box_and_a_page_that_grows_are_no_exception() {
    let mut doc = book_json();
    let boxes = (0..14).map(|b| {
        let blocks: Vec<Value> = (0..3).map(|i| json!({"type": "p", "id": format!("p{b}x{i}"), "text": words(b * 3 + i, 40)})).collect();
        json!({"type": "box", "id": format!("b{b}"), "fill": "#eeeeee", "padding": 8, "blocks": blocks})
    });
    doc["content"][1]["flow"].as_array_mut().unwrap().extend(boxes);
    let (letters, alone) = type_over_breaks(&doc);
    assert!(letters >= 6 && alone * 10 >= letters * 6, "{alone} of {letters} in boxes");

    let mut doc = book_json();
    doc["design"]["masters"]["body"]["grow"] = json!(true);
    let files = files();
    let mut s = open(&document(&doc), &files);
    assert_eq!(steps(&mut s, &files, [typed("p2", 3, "x"), typed("p24", 3, "x"), typed("in1", 3, "y")]), 3);
}

#[test]
fn a_paragraph_with_a_drop_cap_is_laid_out_alone_too() {
    let mut doc = book_json();
    let drops = (0..16).map(|i| {
        let words = words(i, [3, 14, 30, 50, 75][i % 5]);
        json!({"type": "p", "id": format!("d{i}"), "text": words, "set": {"drop_cap": {"lines": 2 + i % 3}, "indent": 0}})
    });
    doc["content"][1]["flow"].as_array_mut().unwrap().extend(drops);
    // Once more with pages that hold a whole number of lines, for some of
    // them to end where a page does.
    for bottom in [54, 58] {
        doc["design"]["masters"]["body"]["margins"]["bottom"] = json!(bottom);
        let files = files();
        let mut s = open(&document(&doc), &files);
        let (mut letters, mut alone) = (0, 0);
        for i in 0..16 {
            let id = format!("d{i}");
            // Below the cap, beside it, and the cap itself.
            let len = text_of(&s, &id).len();
            for at in [len - 1, len / 2, 6, 0] {
                letters += 1;
                alone += steps(&mut s, &files, [typed(&id, at, "i")]);
            }
        }
        assert!(alone * 10 >= letters * 7, "{alone} of {letters}");
        // With no words left, and with a line more.
        let set = |text: String| op(json!({"op": "set", "id": "d2", "path": "/text", "value": text}));
        assert_eq!(steps(&mut s, &files, [set(String::new()), set(words(7, 30)), set(words(7, 60))]), 0);
        assert_eq!(steps(&mut s, &files, [typed("d2", 40, "i")]), 1);
        // An opening quote goes with the cap.
        steps(&mut s, &files, [typed("d2", 0, "“"), typed("d2", 9, "i")]);
    }
}

#[test]
fn undone_edits_give_back_the_first_pages() {
    let files = files();
    let mut s = open(&book(), &files);
    let first = said(&s);
    let mut undo = Vec::new();
    // More of them than are taken before everything is laid out again.
    for i in 0..40 {
        undo.push(s.apply(&typed("p3", 5 + i % 7, ["m", "n", " "][i % 3])).unwrap().inverse);
    }
    assert!(s.patches() < 40);
    assert_fresh(&s, &files, "forty letters");
    for op in undo.iter().rev() {
        s.apply(op).unwrap();
    }
    assert_eq!(said(&s), first);
}

#[test]
fn a_letter_can_give_way_to_one_that_ends_in_the_same_byte() {
    let files = files();
    let mut s = open(&book(), &files);
    let set = |text: &str| op(json!({"op": "set", "id": "p2", "path": "/text", "value": text}));
    let words = ["café on the river", "cafĩ on the river", "caf© on the river", "über the river", "ļber the river", "xБy", "xёy", "a—b", "a└b", "", "é", "ĩ"];
    steps(&mut s, &files, words.map(set));
}

#[test]
fn what_moves_the_rest_of_the_page_lays_it_all_out() {
    let files = files();
    let mut s = open(&book(), &files);
    let set = |path: &str, value: Value| op(json!({"op": "set", "id": "p3", "path": path, "value": value}));
    let settings = [
        set("/set/space_before", json!("9pt")),
        set("/set/space_after", json!("5pt")),
        set("/set/keep_with_next", json!(true)),
        set("/set/keep_together", json!(true)),
        set("/set/page_break_before", json!(true)),
        typed("p3", 4, " and a good many more words than there were in the line before"),
    ];
    for setting in settings {
        // The paragraph has been laid out alone just before.
        assert_eq!(steps(&mut s, &files, [typed("p3", 4, "b")]), 1);
        assert_eq!(steps(&mut s, &files, [setting]), 0);
    }
}

#[test]
fn words_that_ask_or_count_or_warn_lay_everything_out() {
    let files = files();
    let mut s = open(&book(), &files);
    let words = |s: &Session, inline: Value| worded(s, "p4", json!(["Some words, ", inline, " and more."]));
    let inlines = [
        json!({"note": ["At the foot."]}),
        json!({"ref": "p22"}),
        json!({"ref": "h2", "show": "title"}),
        json!({"ref": "fig", "show": "label"}),
        json!({"field": "page"}),
        json!({"field": "pages"}),
        json!({"field": "section.title"}),
    ];
    for inline in inlines {
        let plain = words(&s, json!("plain words"));
        step(&mut s, &files, &plain);
        assert_eq!(steps(&mut s, &files, [typed("p4", 2, "x")]), 1);
        let asking = words(&s, inline);
        assert!(!step(&mut s, &files, &asking));
        assert_eq!(steps(&mut s, &files, [typed("p4", 2, "x")]), 0);
    }
    // A warning that comes or goes. While it stays, it says the same.
    let plain = words(&s, json!("plain words"));
    step(&mut s, &files, &plain);
    let warning = words(&s, json!({"text": "in a face there isn't", "font": "No Such Face"}));
    assert!(!step(&mut s, &files, &warning));
    assert!(!s.warnings().is_empty());
    assert_eq!(steps(&mut s, &files, [typed("p4", 2, "x"), typed("p5", 2, "x")]), 2);
    let plain = words(&s, json!("plain words"));
    assert!(!step(&mut s, &files, &plain));
    assert!(s.warnings().is_empty());
    // A paragraph others point to, one that points to it, and others that
    // can't be laid out alone.
    steps(&mut s, &files, [typed("p20", 2, "x"), typed("asks", 2, "x"), typed("h2", 2, "x"), typed("drop", 2, "x")]);
}

#[test]
fn what_a_section_says_of_itself_lays_everything_out() {
    let mut doc = book_json();
    // Running heads show it, on pages the edit is nowhere near.
    let head = json!({"type": "text", "x": 54, "y": 20, "w": 200, "content": [{"field": "section.title"}, " ", {"field": "section.part"}]});
    doc["design"]["masters"]["body"]["foreground"].as_array_mut().unwrap().push(head);
    doc["content"][1]["title"] = json!("By the river");
    doc["content"][1]["vars"] = json!({"part": "One"});
    let files = files();
    let mut s = open(&document(&doc), &files);
    let set = |path: &str, value: Value| op(json!({"op": "set", "id": "s1", "path": path, "value": value}));
    let changes = [
        set("/title", json!("Under the river")),
        set("/vars/part", json!("Two")),
        set("/numbering", json!("i")),
        set("/page_from", json!(7)),
        set("/page_from", json!(9)),
        op(json!({"op": "unset", "id": "s1", "path": "/title"})),
    ];
    for change in changes {
        assert_eq!(steps(&mut s, &files, [typed("p3", 4, "b")]), 1);
        assert_eq!(steps(&mut s, &files, [change]), 0);
    }
}

#[test]
fn links_still_lead_into_a_block_laid_out_alone() {
    let files = files();
    let mut s = open(&book(), &files);
    let crop = |x: f64| op(json!({"op": "set", "id": "fig", "path": "/crop", "value": {"x": x, "y": 0, "w": 0.5, "h": 1}}));
    steps(&mut s, &files, [crop(0.1)]);
    // The list of figures links to the figure's marker.
    assert_eq!(steps(&mut s, &files, [crop(0.2), crop(0.3)]), 2);
    steps(&mut s, &files, [op(json!({"op": "set", "id": "fig", "path": "/caption", "value": "Another half"}))]);
}

#[test]
fn a_drawing_in_the_flow_keeps_its_effects() {
    let mut doc = book_json();
    let drawing = json!({"type": "canvas", "id": "canvas", "w": 200, "h": 80, "elements": [
        {"type": "rect", "id": "veil", "x": 10, "y": 10, "w": 100, "h": 40, "fill": "#336699", "opacity": 0.4},
        {"type": "text", "id": "label", "x": 20, "y": 20, "w": 120, "text": "On the water", "opacity": 0.6}
    ]});
    doc["content"][1]["flow"].as_array_mut().unwrap().insert(5, drawing);
    let files = files();
    let mut s = open(&document(&doc), &files);
    let changes = [set("veil", "/x", json!(30)), set("veil", "/opacity", json!(0.7)), set("label", "/text", json!("Under water"))];
    assert_eq!(steps(&mut s, &files, changes), 3);
}

#[test]
fn a_file_attached_on_export_makes_the_pdf_a_new_session_makes() {
    let files = files();
    let mut s = open(&book(), &files);
    let options = PdfOptions {
        standards: vec!["a-3b".into()],
        attachments: vec![PdfAttachmentData {
            name: "data.xml".into(),
            data: b"<data/>".to_vec(),
            mime: Some("text/xml".into()),
            description: Some("The figures".into()),
            relationship: Some("data".into()),
        }],
        ..Default::default()
    };
    // With the first pages, then after edits on either path.
    let edits = [vec![], vec![typed("p3", 4, "x"), typed("p9", 0, "Y ")], vec![op(json!({"op": "set", "id": "h1", "path": "/text", "value": "The canal"}))]];
    for ops in edits {
        for op in ops {
            s.apply_all(&[op]).expect("an edit");
        }
        let before = s.fingerprints();
        let fresh = open(s.document(), &files);
        let pdf = s.pdf_with_options(&options).expect("a PDF");
        assert!(pdf == fresh.pdf_with_options(&options).expect("a PDF"));
        assert!(pdf.len() > s.pdf().expect("a PDF").len(), "with the file in it");
        // The session's own pages are as they were.
        assert_eq!(s.fingerprints(), before);
        assert_fresh(&s, &files, "an export");
    }
}

#[test]
fn a_picture_changed_under_the_session_shows_at_the_next_edit() {
    let files = files();
    let mut s = open(&book(), &files);
    assert_eq!(steps(&mut s, &files, [typed("p2", 4, "a")]), 1);
    files.give("half.png", picture(120));
    let change = s.apply(&typed("p2", 5, "b")).unwrap();
    assert_eq!(change.changed_pages.len(), 2, "the paragraph's page and the picture's");
    assert_fresh(&s, &files, "another picture");
    assert_eq!(steps(&mut s, &files, [typed("p2", 5, "c")]), 1);
}

#[test]
fn an_edit_that_cannot_be_laid_out_leaves_things_as_they_were() {
    let files = files();
    let mut s = open(&book(), &files);
    assert_eq!(steps(&mut s, &files, [typed("p2", 4, "a")]), 1);
    let before = said(&s);
    // A picture that is not one, then the same edit again.
    let broken = op(json!({"op": "insert", "after": "p6", "value": {"type": "figure", "id": "bad", "src": "bad.png"}}));
    files.give("bad.png", b"no picture at all".to_vec());
    for _ in 0..2 {
        assert!(s.apply(&broken).is_err());
        assert_eq!(said(&s), before);
        assert_eq!(s.stale(), None);
    }
    assert_eq!(steps(&mut s, &files, [typed("p2", 4, "b")]), 1);
    // What was read for the layout in hand still counts.
    files.give("half.png", picture(90));
    assert!(s.apply(&broken).is_err());
    let change = s.apply(&typed("p2", 4, "c")).unwrap();
    assert_eq!(change.changed_pages.len(), 2);
    assert_fresh(&s, &files, "a picture changed around a failed edit");
}

/// Pages with elements placed on them.
fn pages_json() -> Value {
    let page = |id: &str, elements: Value| json!({"type": "page", "id": id, "master": "body", "elements": elements});
    let text = |id: &str, x: f64, y: f64, w: f64, n: usize| json!({"type": "text", "id": id, "x": x, "y": y, "w": w, "text": words(n, 12)});
    json!({
        "matenadar": "1",
        "meta": {"title": "Pages"},
        "design": {
            "base": {"font": "Libertinus Serif", "size": 10},
            "styles": {"loud": {"size": 18, "weight": "bold"}},
            "masters": {"body": {"width": "5in", "height": "7in", "margins": {"top": 54, "bottom": 54, "inside": 54, "outside": 45},
                "background": [{"type": "rect", "id": "edge", "x": 10, "y": 10, "w": 340, "h": 484, "stroke": {"width": 1, "color": "#cccccc"}}],
                "foreground": [{"type": "text", "id": "folio", "x": 170, "y": 470, "w": 20, "content": [{"field": "page"}]}]}}
        },
        "content": [
            page("cover", json!([
                {"type": "rect", "id": "sky", "x": 0, "y": 0, "w": 360, "h": 200, "fill": {"gradient": "linear", "angle": 30, "stops": [["#c2410c", 0], ["#1d1b19", 1]]}},
                {"type": "image", "id": "half", "src": "half.png", "x": 40, "y": 40, "w": 120, "h": 60},
                {"type": "text", "id": "title", "x": 40, "y": 120, "w": 200, "style": "loud", "text": "The night shift"},
                {"type": "text", "id": "tight", "x": 40, "y": 180, "w": 150, "h": 60, "text": words(3, 25)},
                {"type": "lettering", "id": "big", "x": 200, "y": 40, "size": 60, "color": "#ffffff", "text": "Shift"},
                {"type": "ellipse", "id": "sun", "x": 250, "y": 300, "w": 60, "h": 40, "fill": "#eebb44"},
                {"type": "text", "id": "faded", "x": 40, "y": 300, "w": 150, "opacity": 0.5, "text": "Somebody counted the crates"},
                {"type": "text", "id": "drawn", "x": 40, "y": 340, "w": 150, "decorative": true, "text": "by hand"},
                {"type": "text", "id": "dark", "x": 40, "y": 380, "w": 150, "shadow": {"dx": 2, "dy": 2, "color": "#999999"}, "text": "under the lamps"}
            ])),
            {"type": "spread", "id": "wide", "master": "body",
                "left": {"elements": [text("l1", 40.0, 40.0, 150.0, 1), text("l2", 40.0, 120.0, 150.0, 2), text("l3", 40.0, 200.0, 150.0, 3)]},
                "right": {"elements": [text("r1", 40.0, 40.0, 150.0, 4), text("r2", 40.0, 120.0, 150.0, 5), text("r3", 40.0, 200.0, 150.0, 6)]}},
            page("bare", json!([text("only", 40.0, 40.0, 150.0, 7)])),
            {"type": "page", "id": "days", "master": "body", "repeat": {"count": 3}, "elements": [text("d1", 40.0, 40.0, 150.0, 8), text("d2", 40.0, 120.0, 150.0, 9)]},
            {"type": "section", "id": "after", "master": "body", "flow": [{"type": "p", "id": "p1", "text": words(10, 60)}, {"type": "p", "id": "p2", "text": words(11, 60)}]}
        ]
    })
}

fn set(id: &str, path: &str, value: Value) -> Op {
    op(json!({"op": "set", "id": id, "path": path, "value": value}))
}

#[test]
fn an_element_on_a_page_is_laid_out_alone() {
    let files = files();
    let steps = |ops: &[Op]| steps(&mut open(&document(&pages_json()), &files), &files, ops.iter().cloned());
    // Typed in: words that fit, that run over and that are drawn in another way.
    let typing = [
        set("title", "/text", json!("The night shifts")),
        set("title", "/text", json!("The night shifts and the days that they took the place of")),
        set("tight", "/text", json!(words(3, 24))),
        set("tight", "/text", json!(words(3, 70))),
        set("tight", "/text", json!(words(3, 71))),
        set("big", "/text", json!("Shifts")),
        set("faded", "/text", json!("Somebody counted a crate")),
        set("drawn", "/text", json!("by hands")),
        set("dark", "/text", json!("under a lamp")),
        set("l2", "/text", json!("On the left")),
        set("r2", "/text", json!("On the right")),
    ];
    assert_eq!(steps(&typing), typing.len());
    // Dragged, resized, turned and painted.
    let ids = ["sky", "half", "title", "tight", "big", "sun", "faded", "drawn", "dark", "l1", "l2", "r2", "r3"];
    for id in ids {
        let moves = [set(id, "/x", json!(61.5)), set(id, "/y", json!(210)), set(id, "/x", json!("1.25in")), set(id, "/y", json!(-20))];
        assert_eq!(steps(&moves), moves.len(), "{id}");
    }
    let looks = [
        set("half", "/w", json!(90)),
        set("half", "/fit", json!("contain")),
        set("sun", "/h", json!(80)),
        set("sun", "/fill", json!("#4488aa")),
        set("sun", "/stroke", json!({"width": 2, "color": "#000000"})),
        set("title", "/rotate", json!(12)),
        set("title", "/w", json!(90)),
        set("title", "/anchor", json!("center")),
        set("title", "/set", json!({"color": "#aa3300", "align": "center"})),
        set("faded", "/opacity", json!(0.2)),
        set("dark", "/shadow", json!({"dx": 4, "dy": 1, "color": "#cc9999"})),
        set("dark", "/decorative", json!(true)),
        set("sky", "/opacity", json!(0.7)),
        set("sun", "/blend", json!("multiply")),
    ];
    for look in looks {
        assert_eq!(steps(std::slice::from_ref(&look)), 1, "{look:?}");
    }
}

#[test]
fn links_still_lead_into_an_element_laid_out_alone() {
    let mut doc = pages_json();
    let frame = json!({"type": "text", "id": "frame", "x": 200, "y": 240, "w": 120, "blocks": [
        {"type": "figure", "id": "fig", "src": "half.png", "h": "1in", "caption": "A half"}
    ]});
    doc["design"]["figures"] = json!({});
    doc["content"][0]["elements"].as_array_mut().unwrap().push(frame);
    doc["content"].as_array_mut().unwrap().insert(0, json!({"type": "section", "id": "front", "master": "body", "flow": [{"type": "lof", "id": "lof"}]}));
    let files = files();
    let mut s = open(&document(&doc), &files);
    assert_eq!(steps(&mut s, &files, [set("frame", "/x", json!(180)), set("frame", "/y", json!(60))]), 2);
}

#[test]
fn what_an_element_can_change_elsewhere_lays_it_all_out() {
    let files = files();
    let mut s = open(&document(&pages_json()), &files);
    // Two elements at once, of one page and of two.
    assert!(step(&mut s, &files, &[set("sun", "/x", json!(100)), set("title", "/x", json!(90))]));
    assert!(!step(&mut s, &files, &[set("sun", "/x", json!(110)), set("l1", "/x", json!(90))]));
    // Elements that come, go, change places or are others in the same place.
    let changes = [
        op(json!({"op": "insert", "after": "sun", "value": {"type": "rect", "id": "moon", "x": 9, "y": 9, "w": 9, "h": 9, "fill": "#eeeeee"}})),
        op(json!({"op": "move", "id": "moon", "to": {"id": "cover"}, "field": "elements", "index": 0})),
        op(json!({"op": "remove", "id": "moon"})),
    ];
    assert_eq!(steps(&mut s, &files, changes), 0);
    // One that is on every page of a kind, or on several.
    let mut alone = steps(&mut s, &files, [set("d1", "/x", json!(50)), set("d2", "/text", json!("Every day"))]);
    // One that shows on some pages only, or says which page it is on.
    alone += steps(&mut s, &files, [set("sun", "/when", json!("recto")), set("sun", "/x", json!(120)), set("sun", "/when", json!("verso"))]);
    let page = op(json!({"op": "set", "id": "faded", "path": "/content", "value": ["Page ", {"field": "page"}]}));
    alone += step(&mut s, &files, &[page, op(json!({"op": "unset", "id": "faded", "path": "/text"}))]) as usize;
    alone += steps(&mut s, &files, [set("faded", "/x", json!(70))]);
    assert_eq!(alone, 0);
    // The one thing on a page, whatever is found of it.
    steps(&mut s, &files, [set("only", "/x", json!(50)), set("only", "/text", json!("Alone here")), set("only", "/rotate", json!(5))]);
    // A face that isn't there: Typst warns each time.
    assert_eq!(steps(&mut s, &files, [set("title", "/set/font", json!("No Such Face"))]), 0);
    assert!(!s.warnings().is_empty());
    assert_eq!(steps(&mut s, &files, [set("title", "/text", json!("Nights")), set("l1", "/x", json!(30))]), 2);
    assert_eq!(steps(&mut s, &files, [set("title", "/set/font", json!("Libertinus Serif"))]), 0);
    assert!(s.warnings().is_empty());
}

/// Numbers picked at random, the same ones every time.
fn random() -> impl FnMut(usize) -> usize {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    }
}

/// A few hundred edits of the elements on some pages.
#[test]
fn random_edits_of_elements_come_out_as_a_new_session_would() {
    let files = files();
    let mut s = open(&document(&pages_json()), &files);
    let mut below = random();
    let ids = ["sky", "half", "title", "tight", "big", "sun", "faded", "drawn", "dark", "l1", "l3", "r1", "r3", "only", "d1"];
    let looks = [
        ("/rotate", json!(8)),
        ("/opacity", json!(0.4)),
        ("/opacity", json!(1.0)),
        ("/decorative", json!(true)),
        ("/shadow", json!({"dx": 2, "dy": 3, "color": "#00000088", "blur": 4})),
        ("/fill", json!("#dd8833")),
        ("/stroke", json!({"color": "#aa0000", "width": 2})),
        ("/anchor", json!("bottom-right")),
        ("/clip", json!(true)),
        ("/clip", json!("ellipse")),
        ("/fit", json!("shrink")),
        ("/valign", json!("middle")),
        ("/columns", json!(2)),
        ("/when", json!("recto")),
        ("/set/size", json!(14)),
        ("/set/balance", json!(true)),
        ("/blend", json!("screen")),
    ];
    let (mut undo, mut id, mut alone) = (Vec::new(), ids[0], 0);
    for n in 0..240 {
        if below(5) == 0 {
            id = ids[below(ids.len())];
        }
        let ops = match below(16) {
            0 | 1 if !undo.is_empty() => undo.pop().unwrap(),
            2 => vec![op(json!({"op": "insert", "after": id, "value": {"type": "text", "id": format!("new{n}"), "x": 20, "y": 30, "w": 60, "h": 12, "text": "Too many words for it"}}))],
            3 => vec![op(json!({"op": "remove", "id": format!("new{}", n - below(20).min(n))}))],
            4..8 => vec![set(id, "/x", json!(below(3000) as f64 / 10.0)), set(id, "/y", json!(below(4000) as f64 / 10.0))],
            8 => vec![set(id, "/w", json!(20 + below(200)))],
            9 => vec![set(id, "/h", json!(5 + below(200)))],
            10 => vec![op(json!({"op": "unset", "id": id, "path": looks[below(looks.len())].0}))],
            11 | 12 => {
                let (path, value) = looks[below(looks.len())].clone();
                vec![set(id, path, value)]
            }
            _ => vec![set(id, "/text", json!(words(n, 1 + below(20))))],
        };
        let (before, patches) = (s.document().to_json(), s.patches());
        let after = format!("step {n}, {}", serde_json::to_string(&ops).unwrap());
        match s.apply_all(&ops) {
            Ok(change) => {
                undo.push(change.inverses);
                alone += (s.patches() > patches) as usize;
            }
            Err(_) => assert_eq!(s.document().to_json(), before, "a refused {after}"),
        }
        assert_eq!(s.stale(), None, "after {after}");
        if n % 8 == 7 {
            assert_fresh(&s, &files, &after);
        }
    }
    assert!(alone > 80, "only {alone} elements were laid out alone");
}

/// A few hundred edits of the text of a book.
#[test]
fn random_edits_come_out_as_a_new_session_would() {
    let files = files();
    let mut s = open(&book(), &files);
    let mut below = random();
    let ids = ["p1", "p2", "p5", "p9", "p12", "p20", "p21", "p27", "p29", "in1", "in2", "h1", "drop", "asks"];
    let bits = ["a", " ", "the ", ".", "—", "é", "ĩ", "“Oh,” ", "fi", "W", " and then some more words", "#", "*", "\\", "日本", "supercalifragilistic", "\u{a0}"];
    let settings = [
        ("/set/size", json!(12)),
        ("/set/align", json!("center")),
        ("/set/balance", json!(true)),
        ("/set/drop_cap", json!({"lines": 2})),
        ("/set/color", json!("#aa3300")),
        ("/set/space_before", json!("7pt")),
        ("/set/fill", json!("#eeeeee")),
    ];
    let (mut undo, mut id, mut alone) = (Vec::new(), ids[0], 0);
    for n in 0..240 {
        let ops = match below(16) {
            0 if !undo.is_empty() => undo.pop().unwrap(),
            1 => {
                let (path, value) = settings[below(settings.len())].clone();
                vec![op(json!({"op": "set", "id": id, "path": path, "value": value}))]
            }
            2 => vec![op(json!({"op": "unset", "id": id, "path": "/set"}))],
            3 => vec![op(json!({"op": "insert", "after": id, "value": {"type": "p", "id": format!("new{n}"), "text": words(n, 20)}}))],
            4 => vec![op(json!({"op": "remove", "id": format!("new{}", n - below(20).min(n))}))],
            5 => worded(&s, id, json!(["Runs ", {"text": "of words", "em": true}, " and ", {"ref": "p29"}, {"note": ["Note."]}, " more"])),
            _ => {
                if below(5) == 0 {
                    id = ids[below(ids.len())];
                }
                let text = text_of(&s, id);
                let boundary = |mut i: usize| {
                    while !text.is_char_boundary(i) {
                        i -= 1;
                    }
                    i
                };
                let at = boundary(below(text.len() + 1));
                let end = boundary((at + below(5)).min(text.len()));
                if below(3) == 0 && end > at {
                    vec![op(json!({"op": "delete-text", "id": id, "start": at, "end": end}))]
                } else {
                    vec![typed(id, at, bits[below(bits.len())])]
                }
            }
        };
        let (before, patches) = (s.document().to_json(), s.patches());
        let after = format!("step {n}, {}", serde_json::to_string(&ops).unwrap());
        match s.apply_all(&ops) {
            Ok(change) => {
                undo.push(change.inverses);
                alone += (s.patches() > patches) as usize;
            }
            Err(_) => assert_eq!(s.document().to_json(), before, "a refused {after}"),
        }
        assert_eq!(s.stale(), None, "after {after}");
        if n % 12 == 11 {
            assert_fresh(&s, &files, &after);
        }
    }
    assert!(alone > 40, "only {alone} blocks were laid out alone");
}
