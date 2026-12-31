/// Escapes `text` for Typst markup. Returns the markup and the offsets, in
/// the markup, of every backslash added, so a source offset can be mapped
/// back to an offset in `text`. Newlines are not handled here: the
/// generator turns them into `#linebreak()`.
///
/// Text often follows an embedded expression the generator wrote (a styled
/// run's `#emph[…]`, a field, `#linebreak()`), and Typst reads on into that
/// expression: a `;` ends it and is swallowed, a `(` calls it, a `.` reaches
/// into it, a `[` gives it another body. Each of the four is escaped wherever
/// it appears, so a run's first character can never join the code before it.
pub fn escape(text: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut escapes = Vec::new();
    escape_into(&mut out, text, |at| escapes.push(at));
    (out, escapes)
}

/// The characters [`escape`] puts a backslash before.
const MARKUP: [bool; 256] = {
    let list = br##"\\#*_`$<>@[]~-.'"/=+;("##;
    let mut is = [false; 256];
    let mut i = 0;
    while i < list.len() {
        is[list[i] as usize] = true;
        i += 1;
    }
    is
};

/// Writes `text` to `out` as [`escape`] does, and calls `added` with where
/// in `out` each backslash goes.
pub fn escape_into(out: &mut String, text: &str, mut added: impl FnMut(usize)) {
    // The characters are all ASCII, so no byte of a longer character is one,
    // and the text between them is copied as it stands.
    let mut from = 0;
    for (i, &b) in text.as_bytes().iter().enumerate() {
        if MARKUP[b as usize] {
            out.push_str(&text[from..i]);
            added(out.len());
            out.push('\\');
            from = i;
        }
    }
    out.push_str(&text[from..]);
}

/// `text` with the breaks of hyphenation exceptions written in: soft hyphens
/// where an exception allows a break, and a word joiner after a word that
/// must not break. Either keeps Typst's patterns off the word. Also returns
/// where the added characters' bytes are. `exceptions` maps a lowercase word
/// to the character counts before each allowed break.
pub fn with_breaks(text: &str, exceptions: &std::collections::HashMap<String, Vec<usize>>) -> (String, Vec<usize>) {
    // No exceptions (most books): nothing to add, no word to look up.
    if exceptions.is_empty() {
        return (text.to_string(), Vec::new());
    }
    // Only words as long as some exception are looked up (lowercased into one buffer).
    let (shortest, longest) = exceptions.keys().map(|k| k.chars().count()).fold((usize::MAX, 0), |(lo, hi), n| (lo.min(n), hi.max(n)));
    let mut lower = String::new();
    let mut out = String::with_capacity(text.len() + 8);
    let mut added = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let word_len: usize = rest.chars().take_while(|c| c.is_alphabetic()).map(char::len_utf8).sum();
        if word_len == 0 {
            let c = rest.chars().next().unwrap_or(' ');
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let word = &rest[..word_len];
        let chars = word.chars().count();
        let found = if chars < shortest || chars > longest {
            None
        } else {
            lower.clear();
            lower.extend(word.chars().flat_map(char::to_lowercase));
            exceptions.get(lower.as_str())
        };
        match found {
            Some(breaks) => {
                let mark = |out: &mut String, added: &mut Vec<usize>, c: char| {
                    added.extend(out.len()..out.len() + c.len_utf8());
                    out.push(c);
                };
                for (i, c) in word.chars().enumerate() {
                    if i > 0 && breaks.contains(&i) {
                        mark(&mut out, &mut added, '\u{ad}');
                    }
                    out.push(c);
                }
                if breaks.is_empty() {
                    mark(&mut out, &mut added, '\u{2060}');
                }
            }
            None => out.push_str(word),
        }
        rest = &rest[word_len..];
    }
    (out, added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markup_characters_and_records_where() {
        let (out, at) = escape("a#b 1. c//d");
        assert_eq!(out, r"a\#b 1\. c\/\/d");
        assert_eq!(at, [1, 6, 10, 12]);
    }

    #[test]
    fn escapes_each_markup_character_and_no_other() {
        for c in (0..=0x24fu32).filter_map(char::from_u32) {
            let special = r##"\#*_`$<>@[]~-.'"/=+;("##.contains(c);
            let (out, at) = escape(&format!("é{c}é"));
            assert_eq!(out, if special { format!("é\\{c}é") } else { format!("é{c}é") });
            assert_eq!(at, if special { vec![2] } else { vec![] });
        }
    }

    #[test]
    fn writes_the_breaks_of_exceptions() {
        let ex = std::collections::HashMap::from([("describes".to_string(), vec![2]), ("bookforge".to_string(), vec![])]);
        let (out, added) = with_breaks("It Describes Bookforge.", &ex);
        assert_eq!(out, "It De\u{ad}scribes Bookforge\u{2060}.");
        assert_eq!(added, [5, 6, 24, 25, 26]);
    }

    #[test]
    fn escapes_what_would_join_the_expression_before_it() {
        // After `#emph[…]` Typst would swallow the `;` and call the content with the `(`.
        let (out, at) = escape("; the lost (1889)");
        assert_eq!(out, r"\; the lost \(1889)");
        assert_eq!(at, [0, 12]);
    }

    #[test]
    fn leaves_plain_and_curly_text_alone() {
        let (out, at) = escape("“Dot,” she said… — fine");
        assert_eq!(out, "“Dot,” she said… — fine");
        assert!(at.is_empty());
    }
}
