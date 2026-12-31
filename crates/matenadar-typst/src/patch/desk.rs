//! Where one piece of the content is laid out alone, and compared with what
//! the pages have.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};

use comemo::{Track, TrackedMut};
use typst::World;
use typst::diag::{SourceResult, StrResult};
use typst::ecow::{EcoString, EcoVec};
use typst::engine::{Engine, Route, Sink, Traced};
use typst::foundations::{Content, Context, Label, Scope, Scopes, Selector, StyleChain};
use typst::introspection::{DocumentPosition, EmptyIntrospector, Introspector, Location, Locator};
use typst::layout::{Fragment, Frame, Regions};
use typst::model::Numbering;
use typst::syntax::{DiagSpan, FileId, SyntaxNode, VirtualPath, ast};
use typst::utils::Protected;
use typst_eval::{Eval as _, Vm};
use typst_layout::{Page, layout_fragment};

use super::Setting;
use crate::effects::{self, Effect};
use crate::world::{MtWorld, library, source_file_id};

/// How much deeper than need be a piece is nested when it is laid out alone,
/// so that one that passes Typst's limits here passes them in its place.
const DEEPER: usize = 8;

/// The effects of a program's elements.
pub type Effects = HashMap<u64, Effect>;

/// What Typst warned of, and where, but for what is in the file of the piece
/// itself: no other piece warns of anything there.
pub type Warned = Vec<(Option<DiagSpan>, EcoString)>;

pub struct Desk<'a> {
    pub world: &'a MtWorld,
    /// The file that the piece is in, and what that file imports.
    pub file: FileId,
    pub names: &'a Scope,
    /// The pages in hand, and those of the rounds that led to them. These are
    /// from before the effects.
    pub pages: &'a [Page],
    pub rounds: &'a [EcoVec<Page>],
    /// The effects on the pages in hand, and those of the program now.
    pub had: &'a Effects,
    pub effects: &'a Effects,
}

impl Desk<'_> {
    /// The content that an expression of the file makes.
    pub fn evaluate(&self, node: &SyntaxNode) -> Option<(Content, Warned)> {
        let expr = node.cast::<ast::Expr>()?;
        let (content, warned) = alone(self.world, self.file, |engine| {
            let context = Context::none();
            let mut scopes = Scopes::new(Some(library()));
            scopes.top = self.names.clone();
            let Engine { library, world, introspector, traced, ref mut sink, ref route } = *engine;
            let engine = Engine { library, world, introspector, traced, sink: TrackedMut::reborrow_mut(sink), route: route.clone() };
            let mut vm = Vm::new(engine, context.track(), scopes, node.span());
            let value = expr.eval(&mut vm)?;
            Ok(vm.flow.is_none().then(|| value.display().spanned(node.span())))
        })?;
        Some((content?, warned))
    }

    /// Lays a piece out, in some regions of the place it is in.
    pub fn lay_out(&self, setting: &Setting, content: &Content, regions: Regions) -> Option<(Fragment, Warned)> {
        let locator = Locator::synthesize(setting.home);
        alone(self.world, self.file, |engine| layout_fragment(engine, content, locator, StyleChain::new(&setting.styles), regions))
    }

    /// What `find` finds of some frames on the pages in hand, first, and on
    /// those of each round. None if it is missing from any.
    pub fn everywhere<T>(&self, frames: &[Frame], find: impl Fn(&[Page], &[Frame]) -> Option<T>) -> Option<Vec<T>> {
        let mut drawn = frames.to_vec();
        for frame in &mut drawn {
            effects::apply_to(frame, self.had);
        }
        let in_hand = find(self.pages, &drawn);
        std::iter::once(in_hand).chain(self.rounds.iter().map(|round| find(round, frames))).collect()
    }
}

/// What a file of the content imports: the prelude's names and the design's.
pub fn names(world: &MtWorld, file: FileId) -> Option<Scope> {
    let mut names = Scope::new();
    for id in [world.prelude(), source_file_id("/@src/design.typ")] {
        let source = world.source_by_id(id)?;
        // What there is to warn of in these is known from the whole layout.
        let (module, _) = alone(world, file, |engine| {
            typst_eval::eval(engine.world, engine.library, engine.traced, TrackedMut::reborrow_mut(&mut engine.sink), engine.route.track(), source)
        })?;
        for (name, binding) in module.scope().iter() {
            names.bind(name.clone(), binding.clone());
        }
    }
    Some(names)
}

/// Runs a part of a layout with nothing known about the document. Gives what
/// it makes, unless it fails or asks about the document.
fn alone<T>(world: &MtWorld, file: FileId, work: impl FnOnce(&mut Engine) -> SourceResult<T>) -> Option<(T, Warned)> {
    let nobody = Nobody::default();
    let traced = Traced::default();
    let mut sink = Sink::new();
    let mut outer = Route::root();
    for _ in 0..DEEPER {
        outer.increase();
    }
    let mut engine = Engine {
        library: library(),
        world: (world as &dyn World).track(),
        introspector: Protected::new((&nobody as &dyn Introspector).track()),
        traced: traced.track(),
        sink: sink.track_mut(),
        route: Route::extend(outer.track()).with_id(file),
    };
    let made = work(&mut engine).ok()?;
    if !sink.delayed().is_empty() || nobody.asked.into_inner() {
        return None;
    }
    let elsewhere = |span: DiagSpan| (span.id() != Some(file)).then_some(span);
    let warned = sink.warnings().into_iter().map(|w| (elsewhere(w.span), w.message)).collect();
    Some((made, warned))
}

/// Knows nothing about the document, and remembers whether it was asked.
#[derive(Default)]
struct Nobody {
    asked: AtomicBool,
}

impl Nobody {
    fn ask(&self) -> &'static EmptyIntrospector {
        self.asked.store(true, Ordering::Relaxed);
        &EmptyIntrospector
    }
}

impl Introspector for Nobody {
    fn query(&self, selector: &Selector) -> EcoVec<Content> {
        self.ask().query(selector)
    }

    fn query_first(&self, selector: &Selector) -> Option<Content> {
        self.ask().query_first(selector)
    }

    fn query_unique(&self, selector: &Selector) -> StrResult<Content> {
        self.ask().query_unique(selector)
    }

    fn query_label(&self, label: Label) -> StrResult<&Content> {
        self.ask().query_label(label)
    }

    fn query_labelled(&self) -> EcoVec<Content> {
        self.ask().query_labelled()
    }

    fn query_count_before(&self, selector: &Selector, end: Location) -> usize {
        self.ask().query_count_before(selector, end)
    }

    fn label_count(&self, label: Label) -> usize {
        self.ask().label_count(label)
    }

    /// Asked to name what is only measured, which shows nowhere.
    fn locator(&self, _: u128, _: Location) -> Option<Location> {
        None
    }

    fn pages(&self, location: Location) -> Option<NonZeroUsize> {
        self.ask().pages(location)
    }

    fn page(&self, location: Location) -> Option<NonZeroUsize> {
        self.ask().page(location)
    }

    fn position(&self, location: Location) -> Option<DocumentPosition> {
        self.ask().position(location)
    }

    fn page_numbering(&self, location: Location) -> Option<&Numbering> {
        self.ask().page_numbering(location)
    }

    fn page_supplement(&self, location: Location) -> Option<&Content> {
        self.ask().page_supplement(location)
    }

    fn anchor(&self, location: Location) -> Option<&EcoString> {
        self.ask().anchor(location)
    }

    fn document(&self, location: Location) -> Option<Location> {
        self.ask().document(location)
    }

    fn path(&self, location: Location) -> Option<&VirtualPath> {
        self.ask().path(location)
    }
}
