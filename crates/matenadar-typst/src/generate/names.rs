//! The design, worked out once for everything written with it: what its
//! styles and masters come to, and what the program calls them.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use matenadar_model::Design;
use matenadar_model::style::{Master, Style};

/// A paragraph style: how the program writes it, and what it says.
#[derive(Clone)]
pub(super) struct Styled {
    /// A variable of the design's file, or a dictionary.
    expr: Arc<str>,
    pub style: Arc<Style>,
    /// The design's name for it, unless it was made on the spot.
    pub name: Option<Arc<str>>,
}

impl Styled {
    /// A style made on the spot, written as a dictionary.
    pub fn made(dict: String, style: Style) -> Self {
        Self { expr: dict.into(), style: Arc::new(style), name: None }
    }
}

impl fmt::Display for Styled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.expr)
    }
}

/// The names of a design, resolved.
pub(super) struct Names {
    /// The base style, `mt-base`.
    pub base: Styled,
    /// What a name the design doesn't have gives: its base alone.
    unknown: Arc<Style>,
    styles: HashMap<String, Styled>,
    /// The character styles' variables.
    spans: HashMap<String, String>,
    /// Each master's place in the design, and the master with what it inherits.
    masters: HashMap<String, (usize, Option<Arc<Master>>)>,
    /// Hyphenation exceptions: a lowercase word and the character counts
    /// before its allowed breaks.
    pub hyphenation: HashMap<String, Vec<usize>>,
}

impl Names {
    pub fn of(design: &Design) -> Self {
        let base = Styled { expr: "mt-base".into(), style: Arc::new(design.style("")), name: None };
        let unknown = if design.styles.contains_key("") { Arc::new(design.base.with(&Style::default())) } else { base.style.clone() };
        let styles = design
            .styles
            .keys()
            .enumerate()
            .map(|(i, name)| {
                let style = Styled { expr: format!("mt-st-{i}").into(), style: Arc::new(design.style(name)), name: Some(name.as_str().into()) };
                (name.clone(), style)
            })
            .collect();
        let spans = design.spans.keys().enumerate().map(|(i, name)| (name.clone(), format!("mt-sp-{i}"))).collect();
        let masters = design.masters.keys().enumerate().map(|(i, name)| (name.clone(), (i, design.master(name).map(Arc::new)))).collect();
        Self { base, unknown, styles, spans, masters, hyphenation: exceptions(design) }
    }

    /// The style `name` with all it inherits, as [`Design::style`] gives it.
    pub fn style(&self, name: &str) -> &Arc<Style> {
        self.styles.get(name).map_or(&self.unknown, |s| &s.style)
    }

    /// The style `name` as the program has it: the base for an unknown name.
    pub fn styled(&self, name: &str) -> &Styled {
        self.styles.get(name).unwrap_or(&self.base)
    }

    pub fn span(&self, name: &str) -> Option<&str> {
        self.spans.get(name).map(String::as_str)
    }

    /// The master `name` with all it inherits, as [`Design::master`] gives it.
    pub fn master(&self, name: &str) -> Option<&Arc<Master>> {
        self.masters.get(name)?.1.as_ref()
    }

    /// The number of a master's variable: the first's for an unknown name.
    pub fn master_number(&self, name: &str) -> usize {
        self.masters.get(name).map_or(0, |m| m.0)
    }
}

/// The design's hyphenation exceptions, by lowercase word.
fn exceptions(design: &Design) -> HashMap<String, Vec<usize>> {
    let mut out = HashMap::new();
    for w in design.hyphenation.iter().flat_map(|h| &h.exceptions) {
        let mut breaks = Vec::new();
        let mut word = String::new();
        for c in w.trim().chars() {
            if c == '-' {
                breaks.push(word.chars().count());
            } else {
                word.push(c);
            }
        }
        if !word.is_empty() {
            out.insert(word.to_lowercase(), breaks);
        }
    }
    out
}
