//! Laying a whole program out: the rounds `typst::compile` goes through,
//! keeping what [`crate::patch`] goes on from.

use std::collections::HashSet;
use std::sync::OnceLock;

use comemo::Track;
use typst::World;
use typst::diag::SourceDiagnostic;
use typst::ecow::EcoVec;
use typst::engine::{Engine, Route, Sink, Traced};
use typst::foundations::{Content, Output, StyleChain, Target, TargetElem};
use typst::introspection::{EmptyIntrospector, Introspector, MAX_ITERS, analyze};
use typst::model::{Document as _, DocumentInfo};
use typst::syntax::Span;
use typst::utils::{Protected, hash128};
use typst_layout::{Page, PagedDocument};

use crate::world::MtWorld;

/// A program laid out.
pub(crate) struct Compiled {
    pub document: PagedDocument,
    pub warnings: EcoVec<SourceDiagnostic>,
    /// What the program evaluates to.
    pub content: Content,
    /// The pages of every round before the last. Each round asks the layout
    /// of the one before it where things are.
    pub rounds: Vec<EcoVec<Page>>,
}

/// Lays the program out over and over until what it asks about its own
/// layout no longer changes, as `typst::compile` does.
pub(crate) fn compile(world: &MtWorld) -> Result<Compiled, EcoVec<SourceDiagnostic>> {
    let mut sink = Sink::new();
    run(world, &mut sink).map(|(document, content, rounds)| Compiled { document, warnings: sink.warnings(), content, rounds }).map_err(once_each)
}

type Rounds = (PagedDocument, Content, Vec<EcoVec<Page>>);

fn run(world: &MtWorld, sink: &mut Sink) -> Result<Rounds, EcoVec<SourceDiagnostic>> {
    let library = world.library();
    let world = (world as &dyn World).track();
    let traced = Traced::default();
    let base = StyleChain::new(&library.styles);
    let target = TargetElem::target.set(Target::Paged).wrap();
    let styles = base.chain(&target);
    let nothing = EmptyIntrospector;

    let main = world.source(world.main()).map_err(|e| EcoVec::from([SourceDiagnostic::error(Span::detached(), e.to_string())]))?;
    let content = typst_eval::eval(world, library, traced.track(), sink.track_mut(), Route::default().track(), &main)?.content();

    let mut history: Vec<PagedDocument> = Vec::with_capacity(MAX_ITERS - 1);
    let document = loop {
        let introspector: &dyn Introspector = history.last().map_or(&nothing, |d| d.introspector().as_ref());
        let constraint = comemo::Constraint::new();
        let mut subsink = Sink::new();
        let mut engine = Engine {
            library,
            world,
            introspector: Protected::new(introspector.track_with(&constraint)),
            traced: traced.track(),
            sink: subsink.track_mut(),
            route: Route::default(),
        };
        let document = PagedDocument::create(&mut engine, &content, styles)?;
        let settled = constraint.validate(document.introspector().as_ref() as &dyn Introspector);
        if !settled && history.len() < MAX_ITERS - 1 {
            history.push(document);
            continue;
        }
        let mut warnings = EcoVec::new();
        if !settled {
            let mut introspectors = [&nothing as &dyn Introspector; MAX_ITERS + 1];
            for (at, d) in history.iter().chain([&document]).enumerate() {
                introspectors[at + 1] = d.introspector().as_ref();
            }
            warnings = analyze(world, introspectors, subsink.introspections());
        }
        sink.extend_from_sink(subsink);
        for warning in warnings {
            sink.warn(warning);
        }
        break document;
    };

    let delayed = sink.delayed();
    if !delayed.is_empty() {
        return Err(delayed);
    }
    let rounds = history.iter().map(|d| d.pages().iter().cloned().collect()).collect();
    Ok((document, content, rounds))
}

fn once_each(mut errors: EcoVec<SourceDiagnostic>) -> EcoVec<SourceDiagnostic> {
    let mut seen = HashSet::new();
    errors.retain(|e| seen.insert(hash128(&(&e.span, &e.message))));
    errors
}

/// The pages in hand, and the document they make, which knows where
/// everything is on them. That takes a look at all of every page, so after a
/// change to one page it is done when it is first asked for.
pub(crate) struct Layout {
    pages: EcoVec<Page>,
    info: DocumentInfo,
    document: OnceLock<PagedDocument>,
}

impl Layout {
    pub fn new(document: PagedDocument) -> Self {
        Self { pages: document.pages().iter().cloned().collect(), info: document.info().clone(), document: OnceLock::from(document) }
    }

    pub fn pages(&self) -> &[Page] {
        &self.pages
    }

    pub fn document(&self) -> &PagedDocument {
        self.document.get_or_init(|| PagedDocument::new(self.pages.clone(), self.info.clone()))
    }

    /// Puts a page in the place of another, which it returns.
    pub fn replace(&mut self, index: usize, page: Page) -> Page {
        self.document = OnceLock::new();
        std::mem::replace(&mut self.pages.make_mut()[index], page)
    }
}
