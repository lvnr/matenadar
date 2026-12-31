//! The source map: which node each stretch of the generated source is, and
//! where in the node's words.

use std::ops::Range;
use std::sync::Arc;

/// Maps byte offsets in the generated source back to nodes, and to offsets
/// in a node's plain text. A copy shares its contents.
#[derive(Clone, Default, Debug)]
pub struct SourceMap(Arc<Marks>);

/// The contents of a source map, while the source is written.
#[derive(Default, Debug)]
pub(super) struct Marks {
    segments: Vec<Segment>,
    /// The nodes whose words the segments are.
    names: Vec<String>,
    /// The segments' escapes, one segment's after the other's: offsets,
    /// from the segment's start, of backslashes added by escaping.
    escapes: Vec<usize>,
    /// Sorted by start (outer before inner); ranges nest.
    nodes: Vec<NodeRange>,
    /// Each node's enclosing node.
    parents: Vec<Option<usize>>,
}

#[derive(Debug)]
struct Segment {
    src: Range<usize>,
    /// The node, as a place in `names`.
    node: usize,
    text_start: usize,
    /// Its part of `escapes`.
    escapes: Range<usize>,
}

#[derive(Clone, Debug)]
pub struct NodeRange {
    pub id: String,
    pub kind: &'static str,
    pub src: Range<usize>,
    /// An element placed on a page or in a canvas, rather than a block.
    pub placed: bool,
}

/// A position in the source map's lists.
#[derive(Clone, Copy, Debug)]
pub struct MapMark {
    segs: usize,
    nodes: usize,
}

impl Marks {
    pub fn mark(&self) -> MapMark {
        MapMark { segs: self.segments.len(), nodes: self.nodes.len() }
    }

    /// Moves what was added between two marks `by` bytes on in the source.
    pub fn shift(&mut self, from: MapMark, to: MapMark, by: usize) {
        for seg in &mut self.segments[from.segs..to.segs] {
            seg.src = seg.src.start + by..seg.src.end + by;
        }
        for node in &mut self.nodes[from.nodes..to.nodes] {
            node.src = node.src.start + by..node.src.end + by;
        }
    }

    /// Adds a stretch of `node`'s words, from `text_start` on, with the
    /// escapes that `escapes` writes to the list it is given.
    pub fn add_segment(&mut self, node: &str, text_start: usize, escapes: impl FnOnce(&mut Vec<usize>) -> Range<usize>) {
        if self.names.last().is_none_or(|n| n != node) {
            self.names.push(node.to_string());
        }
        let first = self.escapes.len();
        let src = escapes(&mut self.escapes);
        self.segments.push(Segment { src, node: self.names.len() - 1, text_start, escapes: first..self.escapes.len() });
    }

    pub fn add_node(&mut self, node: NodeRange) {
        self.nodes.push(node);
    }

    /// The finished map: segments and nodes in order, each node linked to
    /// the node around it.
    pub fn finish(mut self) -> SourceMap {
        self.segments.sort_by_key(|s| s.src.start);
        self.nodes.sort_by(|a, b| a.src.start.cmp(&b.src.start).then(b.src.end.cmp(&a.src.end)));
        self.parents = vec![None; self.nodes.len()];
        let mut open: Vec<usize> = Vec::new();
        for i in 0..self.nodes.len() {
            while let Some(&top) = open.last()
                && self.nodes[top].src.end <= self.nodes[i].src.start
            {
                open.pop();
            }
            self.parents[i] = open.last().copied();
            open.push(i);
        }
        SourceMap(Arc::new(self))
    }
}

impl SourceMap {
    /// The node and plain-text offset at `src_offset`, if it falls in text.
    pub fn locate(&self, src_offset: usize) -> Option<(&str, usize)> {
        let i = self.0.segments.partition_point(|s| s.src.start <= src_offset).checked_sub(1)?;
        let s = &self.0.segments[i];
        if src_offset > s.src.end {
            return None;
        }
        let rel = src_offset - s.src.start;
        let added = self.0.escapes[s.escapes.clone()].partition_point(|&e| e < rel);
        Some((&self.0.names[s.node], s.text_start + rel - added))
    }

    /// The stretch of the source that holds all of a node's words, if it has any.
    pub(crate) fn words_of(&self, id: &str) -> Option<std::ops::RangeInclusive<usize>> {
        let named: Vec<usize> = (0..self.0.names.len()).filter(|&i| self.0.names[i] == id).collect();
        let mut own = self.0.segments.iter().filter(|s| named.contains(&s.node)).map(|s| &s.src);
        let first = own.next()?;
        // In the order they start; the last to start need not be the last to end.
        Some(first.start..=own.fold(first.end, |end, src| end.max(src.end)))
    }

    /// The innermost node whose source contains `src_offset`.
    pub fn node_at(&self, src_offset: usize) -> Option<&NodeRange> {
        self.nodes_at(src_offset).next()
    }

    /// The innermost placed element whose source contains `src_offset`.
    pub fn element_at(&self, src_offset: usize) -> Option<&NodeRange> {
        self.nodes_at(src_offset).find(|n| n.placed)
    }

    /// Every node whose source contains `src_offset`, innermost first.
    pub fn nodes_at(&self, src_offset: usize) -> impl Iterator<Item = &NodeRange> {
        let Marks { nodes, parents, .. } = &*self.0;
        // The last node starting at or before the offset is the innermost
        // containing node, or lies inside it: walk out until one contains it.
        let mut at = nodes.partition_point(|n| n.src.start <= src_offset).checked_sub(1);
        while let Some(i) = at
            && src_offset >= nodes[i].src.end
        {
            at = parents[i];
        }
        std::iter::successors(at, |&i| parents[i]).map(|i| &nodes[i])
    }

    pub fn nodes(&self) -> &[NodeRange] {
        &self.0.nodes
    }

    pub fn len(&self) -> usize {
        self.0.segments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.segments.is_empty()
    }
}
