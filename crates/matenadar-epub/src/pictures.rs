//! The pictures of a reflowable book that take work to make: hand-laid pages and
//! spreads, drawings, and the document's pictures with a filter of their own.
//!
//! Where there are threads, a book is written once to learn which pictures it wants;
//! those are made at the same time, and it is written again with them in place.

use std::collections::HashMap;
use std::sync::Arc;

use matenadar_model::Document;
use matenadar_model::element::Filter;
use matenadar_typst::{Fonts, Paths, Session};
use serde_json::{Value, json};
use typst::foundations::Bytes;
use typst::utils::hash128;

use crate::{each, page_jpeg, side_by_side};

/// A picture's file and its extension; none if it can't be drawn.
pub(crate) type Made = Result<Option<(Bytes, &'static str)>, String>;

/// A picture to make.
pub(crate) enum Job {
    /// A page as laid out for print.
    Page(usize),
    /// A page and the next as one wide picture, as the reader sees them open.
    Spread(usize),
    /// Placed elements laid out alone, on a page their size.
    Drawing { w: f64, h: f64, elements: Vec<Value> },
    /// One of the document's pictures, with a filter.
    Toned { file: String, filter: Filter },
}

impl Job {
    /// The same for the same picture.
    fn key(&self) -> u128 {
        match self {
            Job::Page(page) => hash128(&(0, page)),
            Job::Spread(page) => hash128(&(1, page)),
            Job::Drawing { w, h, elements } => {
                hash128(&(2, w.to_bits(), h.to_bits(), serde_json::to_string(elements).unwrap_or_default()))
            }
            Job::Toned { file, filter } => hash128(&(3, file, serde_json::to_string(filter).unwrap_or_default())),
        }
    }
}

pub(crate) struct Pictures<'a> {
    session: &'a Session,
    paths: &'a Paths,
    fonts: Arc<Fonts>,
    dpi: f32,
    /// The document's design, as JSON, for drawings.
    design: Value,
    made: HashMap<u128, Made>,
    /// Those asked for and not made yet, while they are only listed.
    wanted: Option<Vec<(u128, Job)>>,
}

impl<'a> Pictures<'a> {
    pub fn new(session: &'a Session, paths: &'a Paths, fonts: Arc<Fonts>, dpi: f32) -> Self {
        let design = serde_json::to_value(&session.document().design).unwrap_or_default();
        let wanted = cfg!(not(target_arch = "wasm32")).then(Vec::new);
        Pictures { session, paths, fonts, dpi, design, made: HashMap::new(), wanted }
    }

    /// The picture `job` describes; while they are listed, a blank in its place.
    pub fn get(&mut self, job: Job) -> Made {
        let key = job.key();
        if let Some(made) = self.made.get(&key) {
            return made.clone();
        }
        let made = match &mut self.wanted {
            Some(wanted) => {
                wanted.push((key, job));
                Ok(Some((Bytes::new([]), "png")))
            }
            None => self.make(job),
        };
        self.made.insert(key, made.clone());
        made
    }

    /// Makes the pictures listed so far, and from now on any other when it is asked for.
    /// Whether there were any, and so whether what was written holds blanks.
    pub fn make_wanted(&mut self) -> bool {
        let wanted = self.wanted.take().unwrap_or_default();
        self.made = each(wanted, |(key, job)| (key, self.make(job))).into_iter().collect();
        !self.made.is_empty()
    }

    fn make(&self, job: Job) -> Made {
        match job {
            Job::Page(page) => page_jpeg(self.session, page, self.dpi, false).map(|(data, _)| Some((Bytes::new(data), "jpg"))),
            Job::Spread(page) => {
                let half = |page| self.session.rgb(page, self.dpi, None);
                let (Some(left), Some(right)) = (half(page), half(page + 1)) else { return Ok(None) };
                Ok(Some((Bytes::new(side_by_side(left, right)?), "jpg")))
            }
            Job::Drawing { w, h, elements } => Ok(self.drawing(w, h, elements)),
            Job::Toned { file, filter } => {
                let data = self.session.files().read(&file);
                Ok(data.and_then(|data| matenadar_typst::tone::apply(&data, &filter)).map(|(data, ext)| (Bytes::new(data), ext)))
            }
        }
    }

    fn drawing(&self, w: f64, h: f64, elements: Vec<Value>) -> Option<(Bytes, &'static str)> {
        let mut design = self.design.clone();
        design["masters"]["mt-drawing"] = json!({"width": w, "height": h, "margins": {"top": 0, "bottom": 0, "inside": 0, "outside": 0}});
        let mini = json!({
            "matenadar": "1",
            "meta": {"title": "drawing"},
            "fonts": self.session.document().fonts,
            "design": design,
            "content": [{"type": "page", "id": "mt-drawing", "master": "mt-drawing", "elements": elements}]
        });
        let doc = Document::from_value(mini).ok()?;
        let s = Session::with_files(doc, self.paths.clone(), self.fonts.clone(), self.session.files().clone()).ok()?;
        // Line art stays PNG; anything large becomes JPEG.
        s.png_or_jpeg(1, self.dpi, 400_000, 90).map(|(data, ext)| (Bytes::new(data), ext))
    }
}
