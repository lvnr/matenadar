//! Lays Matenadar documents out with Typst: generates the layout program
//! from the model, compiles it, renders PDF, PNG and SVG, maps any point on
//! a page back to the node and character it shows, and checks the result
//! the way a printer would.

pub mod barcode;
pub mod blur;
pub mod caret;
pub mod chart;
pub mod check;
mod compile;
pub mod composite;
pub mod editor;
pub mod effects;
mod embed;
pub mod generate;
pub mod glyphs;
pub mod inspect;
pub mod jpeg;
pub mod lazy_images;
mod patch;
mod png;
pub mod resample;
mod scale;
#[cfg(not(target_arch = "wasm32"))]
mod scan;
pub mod session;
mod svg;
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
