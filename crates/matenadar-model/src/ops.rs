//! Operations: every change to a document, by a person, an agent or a
//! program, is one of these. Each returns its inverse, so changes can be
//! undone, replayed and sent over the wire.
//!
//! A node is addressed by its `id`, or by `at`, a JSON pointer from the
//! document's root (`"/design/styles/body"`, `"/content/2/flow"`).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Block, Document, Item};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Op {
    /// Sets a field: `path` is a JSON pointer inside the node (`"/style"`,
    /// `"/set/size"`). Missing objects on the way are created.
    Set {
        #[serde(flatten)]
        node: Target,
        path: String,
        value: Value,
    },
    /// Removes a field.
    Unset {
        #[serde(flatten)]
        node: Target,
        path: String,
    },
    /// Inserts `value` into the array `field` of the node (at the end
    /// without an `index`), or next to a sibling: `before` or `after` an id,
    /// which keeps its place when the list around it changes.
    Insert {
        #[serde(flatten)]
        node: Target,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        field: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        value: Value,
    },
    /// Removes the node from the array that holds it.
    Remove {
        #[serde(flatten)]
        node: Target,
    },
    /// Moves the node into the array `field` of `to`.
    Move {
        #[serde(flatten)]
        node: Target,
        to: Target,
        field: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    /// Inserts text at a byte offset of a paragraph's or heading's plain text.
    InsertText {
        #[serde(flatten)]
        node: Target,
        offset: usize,
        text: String,
    },
    /// Deletes the byte range `start..end` of the plain text.
    DeleteText {
        #[serde(flatten)]
        node: Target,
        start: usize,
        end: usize,
    },
}

/// A node: by id, or by a JSON pointer from the root (`""` is the root).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl Target {
    pub fn id(id: impl Into<String>) -> Self {
        Self { id: Some(id.into()), at: None }
    }

    pub fn at(pointer: impl Into<String>) -> Self {
        Self { id: None, at: Some(pointer.into()) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpError(pub String);

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OpError {}

fn err<T>(msg: impl Into<String>) -> Result<T, OpError> {
    Err(OpError(msg.into()))
}

impl Document {
    /// Applies `op` and returns its inverse. The document is unchanged when
    /// the operation fails or would leave it malformed.
    pub fn apply(&mut self, op: &Op) -> Result<Op, OpError> {
        let (doc, mut inverses) = self.applied(std::slice::from_ref(op))?;
        *self = doc;
        Ok(inverses.remove(0))
    }

    /// The document as it is after `ops`, applied in order as one change,
    /// with each operation's inverse (in the order the operations ran). The
    /// document is read and written once whatever the number of operations;
    /// only the result has to be well formed. A failing operation is named
    /// by its place when there are several.
    pub fn applied(&self, ops: &[Op]) -> Result<(Document, Vec<Op>), OpError> {
        let mut root = written(self)?;
        let inverses = apply_values(&mut root, ops)?;
        let doc = read(&root)?;
        if ops.iter().any(sets_something) {
            check_kept(&written(&doc)?, ops, &inverses)?;
        }
        Ok((doc, inverses))
    }
}

fn written(doc: &Document) -> Result<Value, OpError> {
    serde_json::to_value(doc).map_err(|e| OpError(e.to_string()))
}

fn read(root: &Value) -> Result<Document, OpError> {
    Document::read(root).map_err(|e| OpError(format!("the change would leave the document malformed: {e}")))
}

/// Applies operations in order to a document's JSON and returns their
/// inverses. A failing one is named by its place when there are several.
fn apply_values(root: &mut Value, ops: &[Op]) -> Result<Vec<Op>, OpError> {
    ops.iter()
        .enumerate()
        .map(|(i, op)| apply_value(root, op).map_err(|e| if ops.len() > 1 { OpError(format!("operation {}: {e}", i + 1)) } else { e }))
        .collect()
}

/// Whether an operation sets a value the model writes back. What it leaves
/// out when written (none, empty, false) can't be told from what it dropped.
fn sets_something(op: &Op) -> bool {
    matches!(op, Op::Set { value, .. }
        if !matches!(value, Value::Null | Value::Bool(false))
            && !value.as_array().is_some_and(Vec::is_empty)
            && !value.as_object().is_some_and(|o| o.is_empty())
            && value.as_str() != Some(""))
}

/// A field the node doesn't have is dropped when the document is read: the setting would change
/// nothing, and its inverse would find nothing to undo. Refused, naming it. `kept` is the document
/// after the change, as it writes itself.
fn check_kept(kept: &Value, ops: &[Op], inverses: &[Op]) -> Result<(), OpError> {
    for (i, (op, inverse)) in ops.iter().zip(inverses).enumerate() {
        let (Op::Set { path, .. }, Op::Set { node, .. } | Op::Unset { node, .. }) = (op, inverse) else { continue };
        if sets_something(op)
            && let Ok(base) = resolve(kept, node)
            && kept.pointer(&format!("{base}{path}")).is_none()
        {
            let at = if ops.len() > 1 { format!("operation {}: ", i + 1) } else { String::new() };
            return err(format!("{at}{path} is not a field this node keeps (a paragraph's or heading's own settings go under /set)"));
        }
    }
    Ok(())
}

/// A document being edited, with its JSON kept beside it, so that an
/// operation reads and writes the part of the document it changes and not
/// all of it. A change comes out as [`Document::applied`] makes it.
#[derive(Clone, Debug)]
pub struct Draft {
    doc: Document,
    /// `doc` as JSON, written when it is first asked for.
    json: OnceLock<Value>,
    /// The parts that would read differently from the JSON they write.
    ///
    /// Writing rounds some values (an em or a percentage to four decimals),
    /// and [`Document::applied`] writes and reads the whole document at each
    /// change, so a value set by one change is rounded by the next. These
    /// parts are read again then, to come out the same. None until the
    /// first change: any part may be such.
    unsettled: Option<BTreeSet<Place>>,
}

/// What a change to a [`Draft`] replaced, for [`Draft::restore`].
#[derive(Debug)]
pub struct Replaced {
    was: Was,
    unsettled: Option<BTreeSet<Place>>,
}

#[derive(Debug)]
enum Was {
    All(Box<Document>),
    Parts(Vec<(Place, Part)>),
}

impl Replaced {
    /// The items of the content that the change touched, by index, if it
    /// touched nothing else and every item kept its place.
    pub fn items(&self) -> Option<BTreeSet<usize>> {
        match &self.was {
            Was::All(_) => None,
            Was::Parts(parts) => Some(parts.iter().map(|(place, _)| place.item()).collect()),
        }
    }
}

/// A part of the document that is read and written on its own: a section,
/// page or spread, or one block of a section's flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Item(usize),
    Block(usize, usize),
}

#[derive(Debug)]
enum Part {
    Item(Box<Item>),
    Block(Box<Block>),
}

impl Place {
    /// The part that holds what `ptr` points at (not the part itself, whose
    /// place in the list around it would change), if one part does.
    fn holding(doc: &Document, ptr: &str) -> Option<Self> {
        // As JSON pointers write an index: no sign, no leading zeros.
        fn index(s: &str) -> Option<usize> {
            let plain = s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
            if plain { s.parse().ok() } else { None }
        }
        let (i, rest) = ptr.strip_prefix("/content/")?.split_once('/')?;
        let i = index(i)?;
        let item = doc.content.get(i)?;
        if let Item::Section(s) = item
            && let Some((j, _)) = rest.strip_prefix("flow/").and_then(|r| r.split_once('/'))
            && let Some(j) = index(j).filter(|&j| j < s.flow.len())
        {
            return Some(Place::Block(i, j));
        }
        Some(Place::Item(i))
    }

    fn item(self) -> usize {
        match self {
            Place::Item(i) | Place::Block(i, _) => i,
        }
    }

    /// This part of the document's JSON.
    fn json(self, root: &mut Value) -> Option<&mut Value> {
        let item = root.get_mut("content")?.get_mut(self.item())?;
        match self {
            Place::Item(_) => Some(item),
            Place::Block(_, j) => item.get_mut("flow")?.get_mut(j),
        }
    }

    /// This part of the document, written as JSON.
    fn write(self, doc: &Document) -> Option<Value> {
        match (self, doc.content.get(self.item())?) {
            (Place::Item(_), item) => serde_json::to_value(item).ok(),
            (Place::Block(_, j), Item::Section(s)) => serde_json::to_value(s.flow.get(j)?).ok(),
            _ => None,
        }
    }

    /// Reads this part from its JSON.
    fn read(self, json: &Value) -> Option<Part> {
        match self {
            Place::Item(_) => serde_path_to_error::deserialize(json).ok().map(|i| Part::Item(Box::new(i))),
            Place::Block(..) => serde_path_to_error::deserialize(json).ok().map(|b| Part::Block(Box::new(b))),
        }
    }

    /// Puts `part` here, and gives back what was here.
    fn swap(self, doc: &mut Document, part: Part) -> Part {
        match (self, part, &mut doc.content[self.item()]) {
            (Place::Item(_), Part::Item(new), item) => Part::Item(Box::new(std::mem::replace(item, *new))),
            (Place::Block(_, j), Part::Block(new), Item::Section(s)) => Part::Block(Box::new(std::mem::replace(&mut s.flow[j], *new))),
            _ => unreachable!("a part goes back where it came from"),
        }
    }
}

/// Adds a part to those a change touches. A whole item takes in its blocks.
fn touch(places: &mut BTreeSet<Place>, place: Place) {
    match place {
        Place::Item(i) => {
            places.retain(|p| p.item() != i);
            places.insert(place);
        }
        Place::Block(i, _) => {
            if !places.contains(&Place::Item(i)) {
                places.insert(place);
            }
        }
    }
}

/// The items of a document that write other JSON than they were read from.
/// None when something besides the content's items does.
fn rounded(read: &Value, written: &Value) -> Option<BTreeSet<Place>> {
    let (r, w) = (read.as_object()?, written.as_object()?);
    if r.len() != w.len() || !r.iter().all(|(k, v)| k == "content" || w.get(k) == Some(v)) {
        return None;
    }
    let (r, w) = (r.get("content")?.as_array()?, w.get("content")?.as_array()?);
    (r.len() == w.len()).then(|| (0..r.len()).filter(|&i| r[i] != w[i]).map(Place::Item).collect())
}

impl Draft {
    pub fn new(doc: Document) -> Self {
        Self { doc, json: OnceLock::new(), unsettled: None }
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    /// The document as JSON.
    pub fn json(&self) -> &Value {
        self.json.get_or_init(|| serde_json::to_value(&self.doc).unwrap_or_default())
    }

    /// Applies operations in order as one change, and gives each one's
    /// inverse (in the order the operations ran) with what the change
    /// replaced. On failure the draft is as it was.
    pub fn apply(&mut self, ops: &[Op]) -> Result<(Vec<Op>, Replaced), OpError> {
        if let Some(done) = self.apply_in_place(ops) {
            return Ok(done);
        }
        let mut root = match self.json.take() {
            Some(json) => json,
            None => written(&self.doc)?,
        };
        let inverses = apply_values(&mut root, ops)?;
        let doc = read(&root)?;
        let json = written(&doc)?;
        if ops.iter().any(sets_something) {
            check_kept(&json, ops, &inverses)?;
        }
        let was = Was::All(Box::new(std::mem::replace(&mut self.doc, doc)));
        let unsettled = std::mem::replace(&mut self.unsettled, rounded(&root, &json));
        self.json = OnceLock::from(json);
        Ok((inverses, Replaced { was, unsettled }))
    }

    /// Takes back the last change.
    pub fn restore(&mut self, replaced: Replaced) {
        self.unsettled = replaced.unsettled;
        match replaced.was {
            Was::All(doc) => {
                self.doc = *doc;
                self.json = OnceLock::new();
            }
            Was::Parts(parts) => {
                let places = parts.iter().map(|(p, _)| *p).collect();
                for (place, part) in parts {
                    place.swap(&mut self.doc, part);
                }
                self.rewrite(&places);
            }
        }
    }

    /// Writes some parts of the JSON again from the document.
    fn rewrite(&mut self, places: &BTreeSet<Place>) {
        let Some(mut root) = self.json.take() else { return };
        for &place in places {
            let (Some(json), Some(at)) = (place.write(&self.doc), place.json(&mut root)) else { return };
            *at = json;
        }
        self.json = OnceLock::from(root);
    }

    /// The quick way to apply operations: only the parts they touch are read
    /// and written. None, with nothing changed, when one changes the
    /// document elsewhere or something is wrong: the whole way then does it,
    /// or says what is.
    fn apply_in_place(&mut self, ops: &[Op]) -> Option<(Vec<Op>, Replaced)> {
        let mut places = self.unsettled.clone()?;
        self.json();
        let mut root = self.json.take()?;
        let changed = self.change(&mut root, ops, &mut places);
        self.json = OnceLock::from(root);
        let Some(Changed { inverses, parts, unsettled }) = changed else {
            self.rewrite(&places);
            return None;
        };
        let was = Was::Parts(parts.into_iter().map(|(place, part)| (place, place.swap(&mut self.doc, part))).collect());
        let unsettled = self.unsettled.replace(unsettled);
        Some((inverses, Replaced { was, unsettled }))
    }

    /// Applies operations to `root` and reads the parts in `places`, to
    /// which it adds each part before an operation changes it.
    fn change(&self, root: &mut Value, ops: &[Op], places: &mut BTreeSet<Place>) -> Option<Changed> {
        let mut inverses = Vec::with_capacity(ops.len());
        for op in ops {
            for ptr in changes_at(root, op)? {
                touch(places, Place::holding(&self.doc, &ptr)?);
            }
            inverses.push(apply_value(root, op).ok()?);
        }
        let mut parts = Vec::with_capacity(places.len());
        let mut unsettled = BTreeSet::new();
        for &place in places.iter() {
            let json = place.json(root)?;
            let part = place.read(json)?;
            // As the part writes itself: rounded, and without fields it doesn't have.
            let written = match &part {
                Part::Item(i) => serde_json::to_value(i),
                Part::Block(b) => serde_json::to_value(b),
            }
            .ok()?;
            if *json != written {
                *json = written;
                unsettled.insert(place);
            }
            parts.push((place, part));
        }
        if ops.iter().any(sets_something) {
            check_kept(root, ops, &inverses).ok()?;
        }
        Some(Changed { inverses, parts, unsettled })
    }
}

/// What [`Draft::change`] made, before the document takes it in.
struct Changed {
    inverses: Vec<Op>,
    parts: Vec<(Place, Part)>,
    unsettled: BTreeSet<Place>,
}

/// Where in the document's JSON an operation will change something: what it
/// sets or removes, or the list it changes. None when it names no node.
fn changes_at(root: &Value, op: &Op) -> Option<Vec<String>> {
    let list_of = |ptr: String| ptr.rfind('/').map(|i| ptr[..i].to_string());
    Some(match op {
        Op::Set { node, path, .. } | Op::Unset { node, path } => vec![format!("{}{path}", resolve(root, node).ok()?)],
        Op::Insert { before, after, .. } if before.is_some() || after.is_some() => {
            vec![list_of(find_id(root, before.as_deref().or(after.as_deref())?)?)?]
        }
        Op::Insert { node, field, .. } => vec![format!("{}/{}", resolve(root, node).ok()?, escape(field))],
        Op::Remove { node } => vec![list_of(resolve(root, node).ok()?)?],
        Op::Move { node, to, field, .. } => {
            vec![list_of(resolve(root, node).ok()?)?, format!("{}/{}", resolve(root, to).ok()?, escape(field))]
        }
        Op::InsertText { node, .. } | Op::DeleteText { node, .. } => vec![format!("{}/text", resolve(root, node).ok()?)],
    })
}

/// Applies `op` to a document's JSON and returns its inverse.
pub fn apply_value(root: &mut Value, op: &Op) -> Result<Op, OpError> {
    match op {
        Op::Set { node, path, value } => {
            let base = resolve(root, node)?;
            let full = format!("{base}{path}");
            let old = root.pointer(&full).cloned();
            // Objects the setting makes on the way go again on undo.
            let made = if old.is_none() { first_missing(root, &base, path) } else { path.clone() };
            set_pointer(root, &full, value.clone())?;
            let node = if path == "/id" || path.starts_with("/id/") { Target::at(base) } else { target_of(root, base) };
            Ok(match old {
                Some(v) => Op::Set { node, path: path.clone(), value: v },
                None => Op::Unset { node, path: made },
            })
        }
        Op::Unset { node, path } => {
            let base = resolve(root, node)?;
            let full = format!("{base}{path}");
            let (parent, key) = split(&full)?;
            let obj = root.pointer_mut(&parent).and_then(Value::as_object_mut).ok_or_else(|| OpError(format!("nothing at {full}")))?;
            let old = obj.shift_remove(&key).ok_or_else(|| OpError(format!("nothing at {full}")))?;
            let node = if path == "/id" { Target::at(base) } else { target_of(root, base) };
            Ok(Op::Set { node, path: path.clone(), value: old })
        }
        Op::Insert { before, after, value, .. } if before.is_some() || after.is_some() => {
            let sibling = before.as_deref().or(after.as_deref()).expect("checked");
            let ptr = find_id(root, sibling).ok_or_else(|| OpError(format!("no node with id \"{sibling}\"")))?;
            let (arr_ptr, key) = split(&ptr)?;
            let i: usize = key.parse().map_err(|_| OpError(format!("\"{sibling}\" is not in a list")))?;
            let (holder, field) = split(&arr_ptr)?;
            let index = if after.is_some() { i + 1 } else { i };
            apply_value(root, &Op::Insert { node: Target::at(holder), field, index: Some(index), before: None, after: None, value: value.clone() })
        }
        Op::Insert { node, field, index, value, .. } => {
            let base = resolve(root, node)?;
            let arr_ptr = format!("{base}/{}", escape(field));
            if root.pointer(&arr_ptr).is_none() {
                set_pointer(root, &arr_ptr, Value::Array(vec![]))?;
            }
            let arr = root.pointer_mut(&arr_ptr).and_then(Value::as_array_mut).ok_or_else(|| OpError(format!("{arr_ptr} is not a list")))?;
            let i = index.unwrap_or(arr.len());
            if i > arr.len() {
                return err(format!("index {i} is past the end of {arr_ptr} ({} items)", arr.len()));
            }
            if let Some(id) = value.get("id").and_then(Value::as_str)
                && find_id(root, id).is_some()
            {
                return err(format!("the id \"{id}\" is already used"));
            }
            let arr = root.pointer_mut(&arr_ptr).and_then(Value::as_array_mut).expect("checked above");
            arr.insert(i, value.clone());
            Ok(Op::Remove { node: Target::at(format!("{arr_ptr}/{i}")) })
        }
        Op::Remove { node } => {
            let ptr = resolve(root, node)?;
            let (parent, key) = split(&ptr)?;
            let i: usize = key.parse().map_err(|_| OpError(format!("{ptr} is not an item of a list")))?;
            let arr = root.pointer_mut(&parent).and_then(Value::as_array_mut).ok_or_else(|| OpError(format!("{ptr} is not an item of a list")))?;
            if i >= arr.len() {
                return err(format!("nothing at {ptr}"));
            }
            let old = arr.remove(i);
            let (holder, field) = split(&parent)?;
            Ok(Op::Insert { node: Target::at(holder), field: unescape(&field), index: Some(i), before: None, after: None, value: old })
        }
        Op::Move { node, to, field, index } => {
            let from = resolve(root, node)?;
            let value = root.pointer(&from).cloned().ok_or_else(|| OpError(format!("nothing at {from}")))?;
            let target_before = resolve(root, to)?;
            if target_before.starts_with(&from) {
                return err("can't move a node into itself");
            }
            let undo_remove = apply_value(root, &Op::Remove { node: Target::at(from.clone()) })?;
            // Removing may shift the target's pointer; find it again by id when possible.
            let target = resolve(root, to).or_else(|_| Ok::<_, OpError>(target_before))?;
            let Op::Insert { node: old_holder, field: old_field, index: old_index, .. } = undo_remove else { unreachable!() };
            let undo_insert = apply_value(root, &Op::Insert { node: Target::at(target), field: field.clone(), index: *index, before: None, after: None, value: Value::Null })
                .and_then(|inv| {
                    // Put the real value where the placeholder went.
                    if let Op::Remove { node: Target { at: Some(p), .. } } = &inv {
                        *root.pointer_mut(p).expect("just inserted") = value.clone();
                    }
                    Ok(inv)
                })?;
            let Op::Remove { node: new_at } = undo_insert else { unreachable!() };
            Ok(Op::Move { node: new_at, to: old_holder, field: old_field, index: old_index })
        }
        Op::InsertText { node, offset, text } => {
            let ptr = resolve(root, node)?;
            let target = root.pointer_mut(&ptr).ok_or_else(|| OpError(format!("nothing at {ptr}")))?;
            let old_content = target.get("content").cloned();
            let (_, touched) = edit_text(target, *offset, *offset, text)?;
            if let Some(old) = old_content
                && touched == 0
            {
                return Ok(Op::Set { node: target_of(root, ptr), path: "/content".into(), value: old });
            }
            Ok(Op::DeleteText { node: target_of(root, ptr), start: *offset, end: offset + text.len() })
        }
        Op::DeleteText { node, start, end } => {
            let ptr = resolve(root, node)?;
            let target = root.pointer_mut(&ptr).ok_or_else(|| OpError(format!("nothing at {ptr}")))?;
            let old_content = target.get("content").cloned();
            let (removed, touched) = edit_text(target, *start, *end, "")?;
            // Across runs, putting the text back can't restore each run's
            // marks, so the inverse restores the runs themselves.
            match old_content {
                Some(old) if touched > 1 => Ok(Op::Set { node: target_of(root, ptr), path: "/content".into(), value: old }),
                _ => Ok(Op::InsertText { node: target_of(root, ptr), offset: *start, text: removed }),
            }
        }
    }
}

/// The shortest part of `path` (under `base`) that is not there yet.
fn first_missing(root: &Value, base: &str, path: &str) -> String {
    let mut at = String::new();
    for part in path.split('/').skip(1) {
        at.push('/');
        at.push_str(part);
        if root.pointer(&format!("{base}{at}")).is_none() {
            return at;
        }
    }
    path.to_string()
}

fn resolve(root: &Value, t: &Target) -> Result<String, OpError> {
    match (&t.id, &t.at) {
        (Some(id), None) => find_id(root, id).ok_or_else(|| OpError(format!("no node with id \"{id}\""))),
        (None, Some(at)) => {
            if at.is_empty() || root.pointer(at).is_some() {
                Ok(at.clone())
            } else {
                err(format!("nothing at {at}"))
            }
        }
        _ => err("address a node with either id or at"),
    }
}

/// How an inverse names the node at `ptr`: by its id when it has one (it
/// keeps naming the node when the lists around it change), else by place.
fn target_of(root: &Value, ptr: String) -> Target {
    match root.pointer(&ptr).and_then(|v| v.get("id")).and_then(Value::as_str) {
        Some(id) if find_id(root, id).as_deref() == Some(ptr.as_str()) => Target::id(id),
        _ => Target::at(ptr),
    }
}

/// The JSON pointer of the object whose `id` is `id`.
pub fn find_id(root: &Value, id: &str) -> Option<String> {
    enum Step<'a> {
        Key(&'a str),
        Index(usize),
    }
    /// Finds the object, and on the way back the steps to it, last first.
    fn go<'a>(v: &'a Value, id: &str, steps: &mut Vec<Step<'a>>) -> bool {
        match v {
            Value::Object(map) => {
                if map.iter().find(|(k, _)| *k == "id").and_then(|(_, v)| v.as_str()) == Some(id) {
                    return true;
                }
                for (k, child) in map {
                    if go(child, id, steps) {
                        steps.push(Step::Key(k));
                        return true;
                    }
                }
                false
            }
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    if go(child, id, steps) {
                        steps.push(Step::Index(i));
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }
    let mut steps = Vec::new();
    if !go(root, id, &mut steps) {
        return None;
    }
    let mut path = String::new();
    for step in steps.iter().rev() {
        path.push('/');
        match step {
            Step::Key(k) => path.push_str(&escape(k)),
            Step::Index(i) => path.push_str(&i.to_string()),
        }
    }
    Some(path)
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn unescape(key: &str) -> String {
    key.replace("~1", "/").replace("~0", "~")
}

fn split(ptr: &str) -> Result<(String, String), OpError> {
    let i = ptr.rfind('/').ok_or_else(|| OpError(format!("{ptr:?} has no parent")))?;
    Ok((ptr[..i].to_string(), unescape(&ptr[i + 1..])))
}

fn set_pointer(root: &mut Value, ptr: &str, value: Value) -> Result<(), OpError> {
    if ptr.is_empty() {
        *root = value;
        return Ok(());
    }
    let (parent, key) = split(ptr)?;
    if root.pointer(&parent).is_none() {
        set_pointer(root, &parent, Value::Object(Default::default()))?;
    }
    match root.pointer_mut(&parent) {
        Some(Value::Object(map)) => {
            map.insert(key, value);
            Ok(())
        }
        Some(Value::Array(items)) => {
            let i: usize = key.parse().map_err(|_| OpError(format!("{ptr}: a list index must be a number")))?;
            if i < items.len() {
                items[i] = value;
                Ok(())
            } else if i == items.len() {
                items.push(value);
                Ok(())
            } else {
                err(format!("index {i} is past the end of {parent}"))
            }
        }
        _ => err(format!("{parent} is not an object or a list")),
    }
}

/// Replaces `start..end` of a block's plain text with `text`, in its `text`
/// field or across its `content` runs. Returns what was removed and how
/// many runs the edit touched.
fn edit_text(node: &mut Value, start: usize, end: usize, text: &str) -> Result<(String, usize), OpError> {
    if start > end {
        return err("start is after end");
    }
    if let Some(Value::String(s)) = node.get_mut("text") {
        if end > s.len() || !s.is_char_boundary(start) || !s.is_char_boundary(end) {
            return err(format!("offsets {start}..{end} are not character boundaries of the text"));
        }
        let removed = s[start..end].to_string();
        s.replace_range(start..end, text);
        return Ok((removed, 1));
    }
    let Some(Value::Array(runs)) = node.get_mut("content") else {
        return err("this node has no text to edit");
    };
    let total: usize = runs.iter().map(|r| run_text(r).map_or(0, str::len)).sum();
    if end > total {
        return err(format!("offset {end} is past the end of the text ({total} bytes)"));
    }
    let mut removed = String::new();
    let mut at = 0;
    let mut inserted = text.is_empty();
    let mut touched = 0;
    for run in runs.iter_mut() {
        let Some(t) = run_text(run).map(str::to_string) else { continue };
        let (rs, re) = (at, at + t.len());
        at = re;
        let (s, e) = (start.max(rs), end.min(re));
        let touches = s < e || (!inserted && start >= rs && start <= re);
        if !touches {
            continue;
        }
        let (ls, le) = (s.min(re) - rs, e.max(s).min(re) - rs);
        if !t.is_char_boundary(ls) || !t.is_char_boundary(le) {
            return err("offsets are not character boundaries of the text");
        }
        removed.push_str(&t[ls..le]);
        let mut new = t.clone();
        let insert_here = !inserted && start >= rs && start <= re;
        new.replace_range(ls..le, if insert_here { text } else { "" });
        inserted |= insert_here;
        touched += 1;
        set_run_text(run, new);
    }
    if !inserted {
        runs.push(Value::String(text.to_string()));
    }
    runs.retain(|r| run_text(r).is_none_or(|t| !t.is_empty()));
    Ok((removed, touched))
}

fn run_text(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Object(m) => m.get("text").and_then(Value::as_str),
        _ => None,
    }
}

fn set_run_text(v: &mut Value, text: String) {
    match v {
        Value::String(s) => *s = text,
        Value::Object(m) => {
            m.insert("text".into(), Value::String(text));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc() -> Document {
        serde_json::from_value(json!({
            "matenadar": "1",
            "meta": {"title": "T"},
            "design": {"styles": {"body": {}}, "masters": {"page": {"width": "6in", "height": "9in"}}},
            "content": [{"type": "section", "id": "s1", "master": "page", "flow": [
                {"type": "p", "id": "p1", "content": ["I was ", {"text": "late", "em": true}, "."]},
                {"type": "p", "id": "p2", "text": "Second."}
            ]}]
        }))
        .unwrap()
    }

    fn roundtrip(op: Op) {
        let mut d = doc();
        let before = d.clone();
        let inv = d.apply(&op).unwrap();
        assert_ne!(d, before, "{op:?} changed nothing");
        d.apply(&inv).unwrap();
        assert_eq!(d, before, "undoing {op:?}");
    }

    #[test]
    fn every_operation_undoes() {
        roundtrip(Op::Set { node: Target::id("p2"), path: "/style".into(), value: json!("body") });
        roundtrip(Op::Set { node: Target::at("/design"), path: "/colors/ink".into(), value: json!("#222") });
        roundtrip(Op::Unset { node: Target::id("p2"), path: "/text".into() });
        roundtrip(Op::Insert { node: Target::id("s1"), field: "flow".into(), index: Some(1), before: None, after: None, value: json!({"type": "p", "id": "p9", "text": "New"}) });
        roundtrip(serde_json::from_value(json!({"op": "insert", "after": "p1", "value": {"type": "page-break", "id": "pb"}})).unwrap());
        roundtrip(Op::Remove { node: Target::id("p1") });
        roundtrip(Op::Move { node: Target::id("p2"), to: Target::id("s1"), field: "flow".into(), index: Some(0) });
        roundtrip(Op::InsertText { node: Target::id("p1"), offset: 6, text: "very ".into() });
        roundtrip(Op::DeleteText { node: Target::id("p1"), start: 4, end: 10 });
        roundtrip(Op::InsertText { node: Target::id("p2"), offset: 0, text: "A ".into() });
    }

    #[test]
    fn edits_text_across_runs() {
        let mut d = doc();
        d.apply(&Op::DeleteText { node: Target::id("p1"), start: 4, end: 10 }).unwrap();
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v.pointer("/content/0/flow/0/content").unwrap(), &json!(["I wa", "."]));
    }

    #[test]
    fn refuses_bad_changes_and_leaves_the_document_alone() {
        let mut d = doc();
        let before = d.clone();
        assert!(d.apply(&Op::Remove { node: Target::id("ghost") }).is_err());
        assert!(d.apply(&Op::Set { node: Target::id("p1"), path: "/type".into(), value: json!("nonsense") }).is_err());
        assert!(d.apply(&Op::Insert { node: Target::id("s1"), field: "flow".into(), index: None, before: None, after: None, value: json!({"type": "p", "id": "p1"}) }).is_err());
        assert_eq!(d, before);
    }

    #[test]
    fn undoing_a_setting_removes_what_it_made() {
        let mut d = doc();
        let before = d.clone();
        let inv = d.apply(&Op::Set { node: Target::id("p2"), path: "/set/space_before".into(), value: json!("6pt") }).unwrap();
        assert_eq!(inv, Op::Unset { node: Target::id("p2"), path: "/set".into() });
        d.apply(&inv).unwrap();
        assert_eq!(d, before);
    }

    #[test]
    fn an_inverse_names_its_node_by_id_when_the_list_moves() {
        let mut d = doc();
        let before = d.clone();
        let set = d.apply(&Op::Set { node: Target::id("p2"), path: "/set/space_before".into(), value: json!("14pt") }).unwrap();
        let insert: Op = serde_json::from_value(json!({"op": "insert", "before": "p2", "value": {"type": "space", "h": "14pt"}})).unwrap();
        let remove = d.apply(&insert).unwrap();
        // Undone last first; the setting's inverse names p2, wherever the list has put it.
        assert_eq!(set, Op::Unset { node: Target::id("p2"), path: "/set".into() });
        d.apply(&remove).unwrap();
        d.apply(&set).unwrap();
        assert_eq!(d, before);
    }

    #[test]
    fn a_field_the_node_does_not_keep_is_refused() {
        let mut d = doc();
        let e = d.apply(&Op::Set { node: Target::id("p2"), path: "/no_such_field".into(), value: json!(1) }).unwrap_err();
        assert!(e.0.contains("/no_such_field is not a field this node keeps"), "{e}");
    }

    #[test]
    fn inserts_next_to_a_sibling() {
        let mut d = doc();
        let op: Op = serde_json::from_value(json!({"op": "insert", "before": "p2", "value": {"type": "page-break", "id": "pb"}})).unwrap();
        d.apply(&op).unwrap();
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v.pointer("/content/0/flow/1/id").unwrap(), "pb");
        assert_eq!(v.pointer("/content/0/flow/2/id").unwrap(), "p2");
        let text = serde_json::to_string(&op).unwrap();
        assert_eq!(text, r#"{"op":"insert","before":"p2","value":{"type":"page-break","id":"pb"}}"#);
    }

    /// A document with nodes of most shapes, some with values that writing rounds.
    fn rich() -> Document {
        serde_json::from_value(json!({
            "matenadar": "1",
            "meta": {"title": "T", "lang": "en"},
            "design": {
                "colors": {"ink": "#222"},
                "styles": {"body": {"size": 10.5, "tracking": "0.00125em"}, "quote": {"indent_left": "1.5em"}},
                "masters": {"page": {"width": "6in", "height": "9in", "foreground": [{"type": "text", "id": "folio", "x": 1, "y": "8.5in", "w": "1in", "h": 12, "content": [{"field": "page"}]}]}}
            },
            "content": [
                {"type": "section", "id": "s1", "master": "page", "vars": {"id": "not-a-node", "chapter": "1"}, "flow": [
                    {"type": "h", "id": "h1", "level": 1, "text": "One"},
                    {"type": "p", "id": "p1", "content": ["I was ", {"text": "late", "em": true, "tracking": "0.00333em"}, "."]},
                    {"type": "p", "id": "p2", "text": "Second.", "set": {"space_before": "0.123456em"}},
                    {"type": "box", "id": "b1", "blocks": [{"type": "p", "id": "p3", "text": "Boxed."}, {"type": "p", "text": "Without an id."}]},
                    {"type": "list", "id": "l1", "items": ["a", [{"type": "p", "id": "p4", "text": "In a list."}]]}
                ]},
                {"type": "page", "id": "pg", "master": "page", "elements": [
                    {"type": "text", "id": "t1", "x": 10, "y": "1.5%", "w": 100, "h": 50, "blocks": [{"type": "p", "id": "p5", "text": "Framed."}]},
                    {"type": "rect", "id": "r1", "x": 0, "y": 0, "w": "33.33333%", "h": 5}
                ]},
                {"type": "section", "id": "s2", "master": "page", "flow": [
                    {"type": "p", "id": "p6", "text": "Six."},
                    {"type": "p", "id": "p7", "text": "Seven."},
                    {"type": "p", "id": "p1", "text": "An id used twice."}
                ]}
            ],
            "on_page": {"p2": {"hide": ["folio"]}}
        }))
        .unwrap()
    }

    /// The same numbers every time.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
        fn pick<'a, T: ?Sized>(&mut self, of: &[&'a T]) -> &'a T {
            of[self.roll(of.len())]
        }
    }

    fn any_node(d: &mut Dice) -> Value {
        const IDS: [&str; 18] = ["s1", "h1", "p1", "p2", "b1", "p3", "l1", "p4", "pg", "t1", "p5", "r1", "s2", "p6", "p7", "folio", "not-a-node", "ghost"];
        const AT: [&str; 13] = [
            "", "/content/0", "/content/0/flow/1", "/content/0/flow/3/blocks/1", "/content/1/elements/0", "/content/2/flow/0", "/content/00", "/content/9",
            "/design/styles/body", "/design/masters/page/foreground/0", "/meta", "/content", "/content/0/flow",
        ];
        if d.roll(4) > 0 { json!({"id": d.pick(&IDS)}) } else { json!({"at": d.pick(&AT)}) }
    }

    fn any_op(d: &mut Dice, n: usize) -> Op {
        const PATHS: [&str; 20] = [
            "/text", "/style", "/set/tracking", "/set/space_before", "/set", "/id", "/content", "/flow", "/type", "/nonsense", "/x", "/w", "/title", "/vars/chapter", "/styles/body/size",
            "/tracking", "", "/content/0/flow/2/text", "/flow/03", "/on_page/p1",
        ];
        const FIELDS: [&str; 6] = ["flow", "blocks", "elements", "content", "items", "odd/field"];
        let value = |d: &mut Dice| match d.roll(12) {
            0 => json!("0.00125em"),
            1 => json!("12.5pt"),
            2 => json!(6),
            3 => json!(7.25),
            4 => json!(null),
            5 => json!(""),
            6 => json!({"tracking": "0.01239em", "space_before": 3}),
            7 => json!(["one ", {"text": "two", "strong": true}]),
            8 => json!([]),
            9 => json!({"hide": ["all"]}),
            10 => json!([{"type": "p", "id": format!("n{n}"), "text": "New list."}]),
            _ => json!("Words"),
        };
        let mut op = any_node(d);
        let block = json!({"type": d.pick(&["p", "p", "p", "h", "box", "nonsense"]), "id": format!("new{}", if d.roll(5) == 0 { 1 } else { n }), "text": "New.", "set": {"tracking": "0.00777em"}});
        match d.roll(9) {
            0..=2 => {
                op["op"] = json!("set");
                op["path"] = json!(d.pick(&PATHS));
                op["value"] = value(d);
            }
            3 => {
                op["op"] = json!("unset");
                op["path"] = json!(d.pick(&PATHS));
            }
            4 => {
                op["op"] = json!("insert");
                op["field"] = json!(d.pick(&FIELDS));
                if d.roll(2) == 0 {
                    op["index"] = json!(d.roll(4));
                }
                op["value"] = block;
            }
            5 => {
                let side = d.pick(&["before", "after"]);
                op = json!({"op": "insert", side: d.pick(&["p1", "p2", "p3", "p4", "p5", "p7", "s2", "t1", "ghost"]), "value": block});
            }
            6 => op["op"] = json!("remove"),
            7 => {
                op["op"] = json!("move");
                op["to"] = any_node(d);
                op["field"] = json!(d.pick(&FIELDS));
                if d.roll(2) == 0 {
                    op["index"] = json!(d.roll(3));
                }
            }
            _ if d.roll(2) == 0 => {
                op["op"] = json!("insert-text");
                op["offset"] = json!(d.roll(9));
                op["text"] = json!("é ");
            }
            _ => {
                let start = d.roll(6);
                op["op"] = json!("delete-text");
                op["start"] = json!(start);
                op["end"] = json!(start + d.roll(6));
            }
        }
        serde_json::from_value(op).unwrap()
    }

    #[test]
    fn a_draft_changes_as_the_whole_document_does() {
        let (mut kept, mut refused, mut quick) = (0, 0, 0);
        for seed in 1..=60u64 {
            let mut d = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut whole = rich();
            let mut draft = Draft::new(whole.clone());
            let mut undo: Vec<Vec<Op>> = Vec::new();
            for n in 0..60 {
                let undoing = d.roll(5) == 0 && !undo.is_empty();
                let ops = if undoing { undo.pop().unwrap() } else { (0..1 + d.roll(3) / 2).map(|k| any_op(&mut d, n * 10 + k)).collect() };
                let before = draft.clone();
                match (whole.applied(&ops), draft.apply(&ops)) {
                    (Ok((doc, inverses)), Ok((ours, replaced))) => {
                        assert_eq!(draft.document(), &doc, "seed {seed}, step {n}: {ops:?}");
                        assert_eq!(ours, inverses, "seed {seed}, step {n}: {ops:?}");
                        quick += matches!(replaced.was, Was::Parts(_)) as usize;
                        if d.roll(4) == 0 {
                            // Refused later on (by the layout): as if it had not been.
                            draft.restore(replaced);
                            assert_eq!(draft.document(), before.document(), "seed {seed}, step {n}: taking back {ops:?}");
                            assert_eq!(draft.unsettled, before.unsettled);
                        } else {
                            whole = doc;
                            if !undoing {
                                undo.push(inverses.into_iter().rev().collect());
                            }
                        }
                        kept += 1;
                    }
                    (Err(e), Err(ours)) => {
                        assert_eq!(ours, e, "seed {seed}, step {n}: {ops:?}");
                        assert_eq!(draft.document(), before.document());
                        refused += 1;
                    }
                    (whole, ours) => panic!("seed {seed}, step {n}: {ops:?}\nwhole: {:?}\ndraft: {:?}", whole.map(|w| w.1), ours.map(|o| o.0)),
                }
                assert_eq!(draft.json(), &serde_json::to_value(draft.document()).unwrap(), "seed {seed}, step {n}: the JSON fell out of step after {ops:?}");
            }
        }
        assert!(kept > 500 && refused > 500 && quick > 300, "{kept} kept, {refused} refused, {quick} the quick way");
    }

    #[test]
    fn a_value_is_rounded_by_the_change_after_it() {
        let tracking = |d: &Draft| serde_json::to_value(d.document()).unwrap().pointer("/content/0/flow/1/set/tracking").cloned();
        let em = |d: &Draft| match &d.document().content[0] {
            Item::Section(s) => match &s.flow[1] {
                Block::P(p) => p.set.as_ref().and_then(|s| s.text.tracking),
                _ => None,
            },
            _ => None,
        };
        let mut d = Draft::new(doc());
        d.apply(&[Op::InsertText { node: Target::id("p1"), offset: 0, text: "x".into() }]).unwrap();
        d.apply(&[Op::Set { node: Target::id("p2"), path: "/set/tracking".into(), value: json!("0.00125em") }]).unwrap();
        assert_eq!(em(&d), Some(crate::Length::Em(0.00125)));
        // Written with four decimals, and read again by the next change, wherever that is.
        assert_eq!(tracking(&d), Some(json!("0.0013em")));
        d.apply(&[Op::InsertText { node: Target::id("p1"), offset: 0, text: "x".into() }]).unwrap();
        assert_eq!(em(&d), Some(crate::Length::Em(0.0013)));
    }

    #[test]
    fn operations_round_trip_through_json() {
        let op = Op::Set { node: Target::id("p1"), path: "/style".into(), value: json!("body") };
        let text = serde_json::to_string(&op).unwrap();
        assert_eq!(text, r#"{"op":"set","id":"p1","path":"/style","value":"body"}"#);
        assert_eq!(serde_json::from_str::<Op>(&text).unwrap(), op);
    }
}
