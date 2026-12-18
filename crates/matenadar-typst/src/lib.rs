//! Lays Matenadar documents out with Typst: generates the layout program
//! from the model, compiles it, renders PDF, PNG and SVG, maps any point on
//! a page back to the node and character it shows, and checks the result
//! the way a printer would.

pub mod barcode;
pub mod blur;
pub mod caret;
pub mod chart;
pub mod check;
pub mod composite;
pub mod editor;
pub mod effects;
pub mod generate;
pub mod glyphs;
pub mod inspect;
pub mod lazy_images;
pub mod resample;
pub mod session;
pub mod tone;
pub mod world;

pub use check::{CheckOptions, Issue, Severity, check};
pub use editor::Editor;
pub use session::{
    Change, Changes, EngineError, PageInfo, Paths, PdfAttachmentData, PdfOptions, Session,
    SourceExport, SourceNode, UsedFont, evict_cache, source_of,
};
pub use typst::foundations::Bytes;
pub use world::{Files, Fonts};
