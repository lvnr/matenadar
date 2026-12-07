//! Punctuation right after a styled run. The generator writes a styled run as
//! an embedded expression (`#emph[…]`, `#mt-span(…)[…]`, `#link(…)[…]`), and
//! Typst reads on into it: before v0.4.1 a `;` there was swallowed (the
//! semicolon vanished from the page) and a `(` called the expression (the
//! whole layout failed with "expected function, found content").

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use matenadar_model::Document;
use matenadar_typst::{Files, Fonts, Paths, Session, inspect};
use serde_json::{Value, json};

fn fonts() -> Arc<Fonts> {
    static FONTS: OnceLock<Arc<Fonts>> = OnceLock::new();
    FONTS.get_or_init(|| Arc::new(Fonts::new(&[], false))).clone()
}

fn open(flow: Vec<Value>) -> Session {
    let v = json!({
        "matenadar": "1",
        "meta": {"title": "punctuation"},
        "design": {
            "base": {"font": "Libertinus Serif", "size": 10, "line_height": 1.35},
            "spans": {"title": {"italic": true}},
            "masters": {
                "page": {
                    "width": "6in",
                    "height": "9in",
                    "margins": {"top": "0.5in", "bottom": "0.5in", "inside": "0.5in", "outside": "0.5in"}
                }
            }
        },
        "content": [{"type": "section", "id": "s", "master": "page", "flow": flow}]
    });
    let doc = Document::from_json(&v.to_string()).expect("document parses");
    assert_eq!(matenadar_model::validate(&doc), vec![], "the test document is valid");
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    let s = Session::with_files(doc, paths, fonts(), Files::memory()).expect("layout succeeds");
    assert_eq!(s.problems(), &[] as &[String], "no generator problems");
    s
}

/// Every text item of the document, with the spaces taken out: runs come back
/// as separate items, so only the order of the characters is compared.
fn all_text(s: &Session) -> String {
    inspect::items(s)
        .into_iter()
        .filter_map(|i| match i.kind {
            inspect::Kind::Text { text, .. } => Some(text),
            _ => None,
        })
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// The run styles the generator wraps in an embedded expression.
fn styled(word: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("italic", json!({"text": word, "italic": true})),
        ("bold weight", json!({"text": word, "weight": 700})),
        ("em", json!({"text": word, "em": true})),
        ("strong", json!({"text": word, "strong": true})),
        ("span", json!({"text": word, "span": "title"})),
        ("link", json!({"text": word, "link": "https://example.com"})),
        ("sup", json!({"text": word, "sup": true})),
        ("sub", json!({"text": word, "sub": true})),
        ("nobreak", json!({"text": word, "nobreak": true})),
        ("underline", json!({"text": word, "mark": {"kind": "underline"}})),
        ("box", json!({"text": word, "mark": {"kind": "box"}})),
    ]
}

#[test]
fn punctuation_after_every_styled_run_reaches_the_page() {
    // The marks Typst could read into the expression before them, and a few that it never did.
    let after = [";", "(", ".", "[", ":", ",", ")", "]", "!", "?", "*", "#", "'", "\u{201d}"];
    let mut flow = Vec::new();
    let mut expected = Vec::new();
    for (n, (style, run)) in styled("Meaning").into_iter().enumerate() {
        for (m, mark) in after.iter().enumerate() {
            let tail = format!("{mark} the rest {n}x{m}.");
            flow.push(json!({"type": "p", "id": format!("p{n}-{m}"), "content": ["Before ", run.clone(), tail.clone()]}));
            // A bare string run and an object run are written the same way; check both.
            flow.push(json!({"type": "p", "id": format!("q{n}-{m}"), "content": [{"text": "Before "}, run.clone(), {"text": tail}]}));
            let want: String = format!("BeforeMeaning{mark}therest{n}x{m}.").chars().filter(|c| !c.is_whitespace()).collect();
            expected.push((style, *mark, want));
        }
    }
    let s = open(flow);
    let text = all_text(&s);
    let missing: Vec<String> = expected
        .iter()
        .filter(|(_, _, want)| !text.contains(want.as_str()))
        .map(|(style, mark, _)| format!("{mark:?} after {style}"))
        .collect();
    assert!(missing.is_empty(), "punctuation lost after styled runs: {missing:?}");
}

#[test]
fn a_semicolon_after_an_italic_title_is_kept() {
    // The case found in a real book: "Man's Search for Meaning; the lost manuscript was The Doctor and the Soul."
    let s = open(vec![json!({"type": "p", "id": "note", "content": [
        {"text": "Story: Viktor Frankl, "},
        {"text": "Man\u{2019}s Search for Meaning", "italic": true},
        {"text": "; the lost manuscript was "},
        {"text": "The Doctor and the Soul", "italic": true},
        {"text": "."}
    ]})]);
    let text = all_text(&s);
    assert!(text.contains("Meaning;thelostmanuscriptwas"), "the semicolon is on the page: {text}");
    assert!(text.contains("Soul."), "the full stop is on the page: {text}");
}

#[test]
fn a_parenthesis_after_a_styled_run_does_not_fail_the_layout() {
    let s = open(vec![json!({"type": "p", "id": "p", "content": [
        {"text": "Twilight of the Idols", "italic": true},
        {"text": "(1889), \u{201c}Maxims and Arrows.\u{201d}"}
    ]})]);
    assert!(all_text(&s).contains("Idols(1889),"));
}

#[test]
fn punctuation_after_a_line_break_and_a_field_is_kept() {
    let s = open(vec![
        json!({"type": "p", "id": "br", "content": ["One\n; two\n(three)"]}),
        json!({"type": "p", "id": "field", "content": ["Page ", {"field": "page"}, "; (of the book)."]}),
    ]);
    let text = all_text(&s);
    assert!(text.contains("One;two(three)"), "after a line break: {text}");
    assert!(text.contains(";(ofthebook)."), "after a field: {text}");
}
