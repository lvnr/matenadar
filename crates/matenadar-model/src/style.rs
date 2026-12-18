//! Type styles, strokes, fills and page masters.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::element::Element;
use crate::units::{Color, Degrees, Length};

/// One family, or a list tried in order (later ones fill missing glyphs).
/// A name that is a key of `design.fonts` stands for that stack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FontStack {
    One(String),
    Many(Vec<String>),
}

impl FontStack {
    pub fn families(&self) -> Vec<&str> {
        match self {
            FontStack::One(f) => vec![f.as_str()],
            FontStack::Many(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Case {
    Upper,
    Lower,
    /// Small capitals from the font (`smcp`), lowercase letters only.
    SmallCaps,
    /// Every letter as a small capital (`c2sc` + `smcp`).
    AllSmallCaps,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    Left,
    Right,
    Center,
    Justify,
    /// Toward the outside edge: right on rectos, left on versos.
    Outside,
    Inside,
}

/// Character-level formatting. Every field is optional; unset fields come
/// from the enclosing style.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<FontStack>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Length>,
    /// 100–900, or "regular", "medium", "bold"…
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    /// Width axis in percent (100 = normal), for fonts with widths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stretch: Option<f64>,
    /// Letter spacing (`"0.12em"`, `"0.5pt"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracking: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub word_spacing: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case: Option<Case>,
    /// OpenType features: `"onum"`, `"ss01"`, `"-liga"` (turned off), `"salt=2"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    /// Raise (positive) or lower the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underline: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strike: Option<bool>,
    /// BCP 47 language for hyphenation and shaping (`"hy"`, `"ar"`, `"ja"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// A stroke around each glyph (outlined type).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<Stroke>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hyphenate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ligatures: Option<bool>,
    /// A halo behind each glyph (for type over pictures): a stroke whose
    /// colour and width give the halo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub halo: Option<Stroke>,
    /// Variable-font axes: `{"opsz": 12, "SOFT": 50}`. Weight, stretch and
    /// size already set `wght`, `wdth` and `opsz`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variations: Option<indexmap::IndexMap<String, f64>>,
    /// Baseline to baseline: a multiple of the size (`1.4`) or a length
    /// (`"14pt"`). A run in a larger size opens its line in proportion. On a
    /// run, `0` keeps it from opening its line at all (a large initial or
    /// mark that should not push lines apart).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_height: Option<LineHeight>,
    /// Let punctuation and hyphens at line ends hang slightly into the
    /// margin, so edges look straight (default true).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overhang: Option<bool>,
}

/// A paragraph style: text formatting plus how lines and paragraphs sit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    /// Another style whose settings this one starts from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inherits: Option<String>,
    #[serde(flatten)]
    pub text: TextStyle,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub align: Option<Align>,
    /// First-line indent. Book convention: a paragraph that follows a
    /// heading, a break or anything but another paragraph of an indented
    /// style is not indented (see `indent_first`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indent: Option<Length>,
    /// Indent even the first paragraph after a heading or break.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indent_first: Option<bool>,
    /// Every line but the first is indented this much.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hanging: Option<Length>,
    /// Extra left and right indents of the whole paragraph.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_left: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_right: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_before: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_after: Option<Length>,
    /// Don't end a page between this paragraph and the next block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_with_next: Option<bool>,
    /// Never split this paragraph across pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_together: Option<bool>,
    /// Allow a paragraph's last line alone at the top of a page, or its first
    /// line alone at the foot (both off by default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_widows: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_orphans: Option<bool>,
    /// Start this paragraph on a new page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_break_before: Option<bool>,
    /// A drop cap over the first `lines` lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop_cap: Option<DropCap>,
    /// A rule above or below the paragraph.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_above: Option<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_below: Option<Rule>,
    /// Lines of equal length: the paragraph takes the narrowest width that
    /// keeps its number of lines (CSS `text-wrap: balance`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<bool>,
    /// A background behind the paragraph's box.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<Fill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inset: Option<Insets>,
    /// `"simple"` breaks lines one at a time; `"optimized"` chooses breaks
    /// for the whole paragraph at once (Knuth–Plass), for evener lines. By
    /// default justified text is optimized and ragged text is simple.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linebreaks: Option<String>,
    /// `"pretty"`: never end the paragraph on a lone short word (the last
    /// two words stay together).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrap: Option<String>,
    /// How far justification may stretch and shrink word spaces and letter
    /// spacing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub justification: Option<Justification>,
}

/// Limits for justified lines: word spaces as a share of a normal space
/// (`"80%"` to `"150%"`), letter spacing as a length (`"-0.01em"`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Justification {
    pub spacing: Option<Limits>,
    pub tracking: Option<Limits>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub min: Option<Length>,
    pub max: Option<Length>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum LineHeight {
    Factor(f64),
    Length(Length),
}

impl Serialize for LineHeight {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            LineHeight::Factor(f) => s.serialize_f64(*f),
            // Always with its unit: a bare number reads back as a factor.
            LineHeight::Length(l) => s.serialize_str(&l.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DropCap {
    pub lines: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<FontStack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<serde_json::Value>,
    /// Space between the cap and the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<Length>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default)]
    pub stroke: Option<Stroke>,
    /// Length of the rule (default: the paragraph's width).
    #[serde(default)]
    pub width: Option<Length>,
    /// Gap between the rule and the text.
    #[serde(default)]
    pub gap: Option<Length>,
}

/// A stroke: a colour (`"#000"`), or width, colour and dash.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Stroke {
    Color(Color),
    Full(StrokeSpec),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrokeSpec {
    #[serde(default)]
    pub width: Option<Length>,
    #[serde(default)]
    pub color: Option<Color>,
    /// `"solid"`, `"dashed"`, `"dotted"`, `"densely-dashed"`… or an array of
    /// dash and gap lengths.
    #[serde(default)]
    pub dash: Option<serde_json::Value>,
    /// `"butt"`, `"round"`, `"square"`.
    #[serde(default)]
    pub cap: Option<String>,
    /// `"miter"`, `"round"`, `"bevel"`.
    #[serde(default)]
    pub join: Option<String>,
    /// Where the dash pattern starts along the stroke.
    #[serde(default)]
    pub dash_offset: Option<Length>,
}

/// Per-side strokes for boxes: one stroke for every side, or some sides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Border {
    All(Stroke),
    Sides(BorderSides),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BorderSides {
    pub top: Option<Stroke>,
    pub right: Option<Stroke>,
    pub bottom: Option<Stroke>,
    pub left: Option<Stroke>,
}

/// A fill: a colour, or a gradient.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Fill {
    Color(Color),
    Gradient(Gradient),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "gradient", rename_all = "kebab-case")]
pub enum Gradient {
    /// `angle` in degrees: 0 runs left to right, 90 top to bottom.
    Linear {
        #[serde(default)]
        angle: Degrees,
        stops: Vec<(Color, f64)>,
    },
    Radial {
        stops: Vec<(Color, f64)>,
        /// Centre in fractions of the box (default 0.5, 0.5).
        #[serde(default)]
        center: Option<(f64, f64)>,
        /// Radius as a fraction of the box (default 0.5).
        #[serde(default)]
        radius: Option<f64>,
    },
}

/// Insets: one length for every side, or per side.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Insets {
    All(Length),
    Sides(InsetSides),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InsetSides {
    pub top: Option<Length>,
    pub right: Option<Length>,
    pub bottom: Option<Length>,
    pub left: Option<Length>,
    pub x: Option<Length>,
    pub y: Option<Length>,
}

/// Corner radius: one for every corner, or per corner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Radius {
    All(Length),
    Corners(RadiusCorners),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RadiusCorners {
    pub top_left: Option<Length>,
    pub top_right: Option<Length>,
    pub bottom_right: Option<Length>,
    pub bottom_left: Option<Length>,
}

/// Where a flow's text goes on the page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Margins {
    pub top: Option<Length>,
    pub bottom: Option<Length>,
    /// The binding side.
    pub inside: Option<Length>,
    pub outside: Option<Length>,
    /// Margins that are the same on every page instead of mirrored. Setting
    /// either takes the place of `inside` and `outside`.
    pub left: Option<Length>,
    pub right: Option<Length>,
}

/// Ergonomic page-size preset names accepted by `Master.preset`.
pub const MASTER_PRESETS: [&str; 13] = [
    "a4",
    "a4-landscape",
    "a5",
    "a5-landscape",
    "a3",
    "letter",
    "letter-landscape",
    "legal",
    "16:9",
    "4:3",
    "social",
    "social-portrait",
    "social-story",
];

/// Exact `(width, height)` trim dimensions for a named `Master.preset`.
pub fn master_preset_size(preset: &str) -> Option<(Length, Length)> {
    use crate::units::{PT_PER_IN, PT_PER_MM};
    let mm = |v: f64| Length::Pt(v * PT_PER_MM);
    let inch = |v: f64| Length::Pt(v * PT_PER_IN);
    Some(match preset.trim().to_ascii_lowercase().as_str() {
        "a4" => (mm(210.0), mm(297.0)),
        "a4-landscape" => (mm(297.0), mm(210.0)),
        "a5" => (mm(148.0), mm(210.0)),
        "a5-landscape" => (mm(210.0), mm(148.0)),
        "a3" => (mm(297.0), mm(420.0)),
        "letter" => (inch(8.5), inch(11.0)),
        "letter-landscape" => (inch(11.0), inch(8.5)),
        "legal" => (inch(8.5), inch(14.0)),
        "16:9" => (Length::Pt(960.0), Length::Pt(540.0)),
        "4:3" => (Length::Pt(720.0), Length::Pt(540.0)),
        "social" => (Length::Pt(1080.0), Length::Pt(1080.0)),
        "social-portrait" => (Length::Pt(1080.0), Length::Pt(1350.0)),
        "social-story" => (Length::Pt(1080.0), Length::Pt(1920.0)),
        _ => return None,
    })
}

/// A page master: the trim, the flow area, and what is drawn on every page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Master {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inherits: Option<String>,
    /// Ergonomic page-size shorthand (`"a4"`, `"letter"`, `"a5"`, `"16:9"`,
    /// `"4:3"`, `"social"`…). Expands to exact trim dimensions when `width`
    /// or `height` is omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<Length>,
    /// The page grows with what it holds: as tall as its flow, on one page
    /// (`height` is then not used). For proofs of a store's modules, long
    /// strips and other pages read on a screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grow: Option<bool>,
    /// Bleed on the three outside edges (none at the spine).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bleed: Option<Length>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margins: Option<Margins>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gutter: Option<Length>,
    /// The page's colour, under everything (into the bleed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<Fill>,
    /// Drawn behind the page's content, on every page. Elements are placed
    /// from the trim's top-left corner and may carry `when` conditions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub background: Vec<Element>,
    /// Drawn over the page's content.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub foreground: Vec<Element>,
    /// Margin notes beside the flow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<NoteColumn>,
    /// The default paragraph style of flows on this master.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteColumn {
    /// `"outside"` (default), `"inside"`, `"left"` or `"right"`.
    #[serde(default)]
    pub side: Option<String>,
    pub width: Length,
    /// Between the text and the notes.
    #[serde(default)]
    pub gap: Option<Length>,
    /// Paragraph style of note text.
    #[serde(default)]
    pub style: Option<String>,
    /// Space between stacked notes.
    #[serde(default)]
    pub spacing: Option<Length>,
}

/// A named spot colorant for print separations (Pantone, metallic foil, emboss,
/// varnish, or cut/die-line plate). Renders with `fallback` on screen and emits
/// a PDF `/Separation` colour space in print exports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpotColor {
    /// Separation colorant name in PDF (e.g. `"PANTONE 871 C"`, `"FOIL_GOLD"`,
    /// `"all"` for registration marks). Omit or set `null` for non-printing plates
    /// such as varnish, emboss, or die-lines (`color.spot(none, ...)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Process fallback colour for screen previews and non-spot printers.
    pub fallback: Color,
    /// Default tint percentage `0..=100` (default `100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<f64>,
}

/// The design: colours, spot separations, fonts, styles, masters and components.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Design {
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub colors: IndexMap<String, Color>,
    /// Named spot colorants for print separations (`foil`, `pantone`, `varnish`…).
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub spots: IndexMap<String, SpotColor>,
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub fonts: IndexMap<String, FontStack>,
    /// Defaults for all text.
    pub base: Style,
    /// Paragraph styles by name.
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub styles: IndexMap<String, Style>,
    /// Character styles by name.
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub spans: IndexMap<String, TextStyle>,
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub masters: IndexMap<String, Master>,
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub components: IndexMap<String, crate::component::Component>,
    /// Words the hyphenation patterns get wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hyphenation: Option<Hyphenation>,
    /// Numbered figures: set, every figure with a caption gets a number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub figures: Option<Figures>,
}

/// How figures are numbered and labelled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Figures {
    /// The word before the number (default `"Figure"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `"book"` (default): 1, 2, 3… through the book. `"chapter"`: the count
    /// restarts in each section, after the section's `chapter` var when it
    /// has one (3.1, 3.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per: Option<String>,
    /// Between the number and the caption's words (default `". "`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
    /// A character style for the label and number (`Figure 3.2`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hyphenation {
    /// Words with their only allowed breaks marked: `"de-scribes"`,
    /// `"Mate-na-dar"`. A word written without hyphens never breaks. Matching
    /// ignores case, and applies in paragraphs that hyphenate.
    pub exceptions: Vec<String>,
}
