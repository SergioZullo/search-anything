//! The walk over a parsed tree: one forward pass with a tree cursor and a stack of levels of its own, so nothing here
//! recurses and nesting of any depth cannot overflow the thread's stack. The languages (in their own files) say what each
//! node is; this file keeps the parents, the comments waiting for their declaration, the limits and the clock.

use crate::docs;
use crate::limits::{
    Limits, MAX_ATTRIBUTES, MAX_COMMENT_RUN, MAX_IMPORTS, MAX_QUALIFIED_CHARS, MAX_TREE_DEPTH,
};
use crate::model::{Incomplete, Kind, Language, Symbol};
use crate::text::{collapse, truncate};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tree_sitter::Node;

/// How many nodes are looked at between two looks at the clock.
const NODES_PER_CLOCK_CHECK: u32 = 64;

/// What to do with the children of a node just looked at.
pub(crate) struct Step {
    pub(crate) descend: bool,
    /// The symbol the children are inside, if the node made one.
    pub(crate) parent: Option<u32>,
    /// Hand the waiting comments and attributes to the children (`export`, a Python decorated definition).
    pub(crate) wrap: bool,
    /// This node was a comment or an attribute: what is waiting stays waiting.
    pub(crate) keep: bool,
}

impl Step {
    /// Leave the children alone.
    pub(crate) fn skip() -> Step {
        Step {
            descend: false,
            parent: None,
            wrap: false,
            keep: false,
        }
    }
    /// The children are looked at as if they were next to this node.
    pub(crate) fn into() -> Step {
        Step {
            descend: true,
            parent: None,
            wrap: false,
            keep: false,
        }
    }
    /// Like `into`, and the comments waiting go to the children.
    pub(crate) fn wrap() -> Step {
        Step {
            descend: true,
            parent: None,
            wrap: true,
            keep: false,
        }
    }
    /// The children are inside this symbol.
    pub(crate) fn inside(symbol: u32) -> Step {
        Step {
            descend: true,
            parent: Some(symbol),
            wrap: false,
            keep: false,
        }
    }
    /// A comment or attribute: kept for the declaration after it.
    pub(crate) fn trivia() -> Step {
        Step {
            descend: false,
            parent: None,
            wrap: false,
            keep: true,
        }
    }
}

/// Comments and attributes seen above a declaration, waiting for it.
#[derive(Default)]
pub(crate) struct Pending<'t> {
    pub(crate) comments: Vec<Node<'t>>,
    pub(crate) attrs: Vec<Node<'t>>,
}

/// What is known about the nodes at one depth of the tree.
pub(crate) struct Level<'t> {
    pub(crate) parent: Option<u32>,
    /// Declarations the parent is inside.
    pub(crate) nest: u32,
    pub(crate) pending: Pending<'t>,
    /// C# regions opened at this level and not closed yet.
    pub(crate) regions: Vec<u32>,
}

impl Level<'_> {
    fn new(parent: Option<u32>, nest: u32) -> Self {
        Level {
            parent,
            nest,
            pending: Pending::default(),
            regions: Vec::new(),
        }
    }
}

/// What a language gives to make a symbol.
pub(crate) struct New<'t> {
    pub(crate) kind: Kind,
    pub(crate) name: String,
    /// The node whose lines and neighbours count (the `export` around a declaration).
    pub(crate) outer: Node<'t>,
    /// The declaration itself.
    pub(crate) inner: Node<'t>,
    pub(crate) signature: String,
    pub(crate) bases: Vec<String>,
    /// Attributes written inside the declaration; the ones above it come from what was waiting.
    pub(crate) attributes: Vec<String>,
    pub(crate) modifiers: Vec<String>,
    pub(crate) body: Option<Node<'t>>,
    /// A doc comment that is not above it (a Python docstring).
    pub(crate) doc: Option<String>,
    pub(crate) last_line: Option<u32>,
}

impl<'t> New<'t> {
    pub(crate) fn of(kind: Kind, name: String, node: Node<'t>) -> Self {
        New {
            kind,
            name,
            outer: node,
            inner: node,
            signature: String::new(),
            bases: Vec::new(),
            attributes: Vec::new(),
            modifiers: Vec::new(),
            body: None,
            doc: None,
            last_line: None,
        }
    }
}

pub(crate) struct Walker<'t, 's> {
    pub(crate) src: &'s str,
    pub(crate) language: Language,
    pub(crate) limits: &'s Limits,
    pub(crate) symbols: Vec<Symbol>,
    pub(crate) imports: Vec<String>,
    pub(crate) why: Option<Incomplete>,
    pub(crate) levels: Vec<Level<'t>>,
    /// C#: the symbol that stands for the statements at the top of the file, once made.
    pub(crate) top_level: Option<u32>,
    pub(crate) file_last_line: u32,
    cancel: Option<&'s AtomicBool>,
    started: Instant,
    walk_time: Duration,
    ticks: u32,
    stopped: bool,
}

pub(crate) fn first_line(node: Node) -> u32 {
    node.start_position().row as u32 + 1
}

/// The line of a node's last character. A node that swallowed its final line break ends at column 0 of the next row;
/// that row is not the node's.
pub(crate) fn last_line(node: Node) -> u32 {
    let end = node.end_position();
    if end.column == 0 && end.row > node.start_position().row {
        end.row as u32
    } else {
        end.row as u32 + 1
    }
}

impl<'t, 's> Walker<'t, 's> {
    pub(crate) fn new(
        language: Language,
        src: &'s str,
        limits: &'s Limits,
        cancel: Option<&'s AtomicBool>,
        file_last_line: u32,
    ) -> Self {
        Walker {
            src,
            language,
            limits,
            symbols: Vec::new(),
            imports: Vec::new(),
            why: None,
            levels: Vec::new(),
            top_level: None,
            file_last_line,
            cancel,
            started: Instant::now(),
            walk_time: limits.walk_time,
            ticks: 0,
            stopped: false,
        }
    }

    /// The text of a node, empty if tree-sitter ever gave a range that is not on character boundaries.
    pub(crate) fn text(&self, node: Node) -> &'s str {
        self.src.get(node.byte_range()).unwrap_or("")
    }

    pub(crate) fn field_text(&self, node: Node, field: &str) -> String {
        node.child_by_field_name(field)
            .map(|n| self.text(n).to_owned())
            .unwrap_or_default()
    }

    /// One line of the text between two byte positions, cleaned for a signature.
    pub(crate) fn between(&self, start: usize, end: usize) -> String {
        let raw = self.src.get(start..end.max(start)).unwrap_or("");
        let cleaned = collapse(raw);
        cleaned
            .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '{' | ';'))
            .to_owned()
    }

    /// Like [`Walker::between`], also without a colon or an equals sign at the end (`def f(x):`, `const a =`).
    pub(crate) fn head(&self, start: usize, end: usize) -> String {
        let text = self.between(start, end);
        text.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '='))
            .to_owned()
    }

    pub(crate) fn name(&self, raw: &str) -> String {
        truncate(&collapse(raw), self.limits.max_name_chars)
    }

    pub(crate) fn add_import(&mut self, raw: &str) {
        let import = truncate(&collapse(raw), self.limits.max_name_chars);
        if import.is_empty() {
            return;
        }
        if self.imports.len() >= MAX_IMPORTS {
            return;
        }
        self.imports.push(import);
    }

    pub(crate) fn current_nest(&self) -> u32 {
        self.levels.last().map_or(0, |l| l.nest)
    }

    pub(crate) fn current_parent(&self) -> Option<u32> {
        self.levels.last().and_then(|l| l.parent)
    }

    pub(crate) fn level_mut(&mut self) -> &mut Level<'t> {
        // The walk always has a level while it visits a node.
        if self.levels.is_empty() {
            self.levels.push(Level::new(None, 0));
        }
        let last = self.levels.len() - 1;
        &mut self.levels[last]
    }

    /// A comment seen at this level: it waits for the declaration after it, and only a comment on the line right
    /// above the one before it keeps the run going.
    pub(crate) fn note_comment(&mut self, node: Node<'t>) {
        let first = first_line(node);
        let pending = &mut self.level_mut().pending;
        if pending
            .comments
            .last()
            .is_some_and(|previous| last_line(*previous) + 1 < first)
        {
            pending.comments.clear();
        }
        if pending.comments.len() >= MAX_COMMENT_RUN {
            pending.comments.remove(0);
        }
        pending.comments.push(node);
    }

    /// An attribute or decorator written as a sibling above its declaration.
    pub(crate) fn note_attribute(&mut self, node: Node<'t>) {
        let pending = &mut self.level_mut().pending;
        if pending.attrs.len() < MAX_ATTRIBUTES {
            pending.attrs.push(node);
        }
    }

    /// Makes a symbol. `None` when a limit says no (and then nothing below it is looked at either).
    pub(crate) fn add(&mut self, new: New<'t>) -> Option<u32> {
        if self.symbols.len() >= self.limits.max_symbols {
            self.stop(Incomplete::TooManySymbols);
            return None;
        }
        if self.current_nest() >= self.limits.max_depth {
            self.note(Incomplete::TooDeep);
            return None;
        }
        let pending = std::mem::take(&mut self.level_mut().pending);
        let outer_first = first_line(new.outer);
        let mut first = outer_first;
        let mut attributes: Vec<String> = Vec::new();
        for attr in &pending.attrs {
            first = first.min(first_line(*attr));
            let text = crate::attribute_text(self.language, self.text(*attr));
            if !text.is_empty() {
                attributes.push(truncate(&text, self.limits.max_attribute_chars));
            }
        }
        for own in new.attributes {
            if attributes.len() >= MAX_ATTRIBUTES {
                break;
            }
            attributes.push(truncate(&collapse(&own), self.limits.max_attribute_chars));
        }
        let doc = match new.doc {
            Some(doc) => doc,
            None => {
                let adjacent = pending
                    .comments
                    .last()
                    .is_some_and(|c| last_line(*c) + 1 >= first);
                if adjacent {
                    let texts: Vec<&str> = pending.comments.iter().map(|c| self.text(*c)).collect();
                    docs::from_comments(self.language, &texts)
                } else {
                    String::new()
                }
            }
        };
        let parent = self.current_parent();
        let name = self.name(&new.name);
        let qualified = match parent {
            Some(p) => {
                let base = &self.symbols[p as usize].qualified_name;
                if base.is_empty() {
                    name.clone()
                } else {
                    format!("{base}.{name}")
                }
            }
            None => name.clone(),
        };
        let mut bases = new.bases;
        bases.truncate(crate::limits::MAX_BASES);
        let mut modifiers = new.modifiers;
        modifiers.truncate(crate::limits::MAX_MODIFIERS);
        let last = new.last_line.unwrap_or_else(|| last_line(new.inner));
        let symbol = Symbol {
            kind: new.kind,
            name,
            qualified_name: truncate(&qualified, MAX_QUALIFIED_CHARS),
            parent,
            signature: truncate(&new.signature, self.limits.max_signature_chars),
            bases: bases
                .iter()
                .map(|b| truncate(&collapse(b), self.limits.max_name_chars))
                .collect(),
            attributes,
            modifiers,
            doc: truncate(&doc, self.limits.max_doc_chars),
            first_line: first,
            last_line: last.max(first),
            body_first_line: new.body.map(first_line),
        };
        self.symbols.push(symbol);
        Some((self.symbols.len() - 1) as u32)
    }

    /// Records that something was left out, keeping the first reason.
    pub(crate) fn note(&mut self, why: Incomplete) {
        if self.why.is_none() {
            self.why = Some(why);
        }
    }

    /// Records the reason and ends the walk.
    pub(crate) fn stop(&mut self, why: Incomplete) {
        self.note(why);
        self.stopped = true;
    }

    /// Looks at the cancel flag and the clock, every few nodes (and at the first).
    fn tick(&mut self) {
        if self.ticks.is_multiple_of(NODES_PER_CLOCK_CHECK) {
            if self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                self.stop(Incomplete::Cancelled);
            } else if self.started.elapsed() >= self.walk_time {
                self.stop(Incomplete::WalkTimeout);
            }
        }
        self.ticks = self.ticks.wrapping_add(1);
    }

    /// Walks the tree from its root.
    pub(crate) fn run(&mut self, root: Node<'t>) {
        let mut cursor = root.walk();
        self.levels.push(Level::new(None, 0));
        loop {
            self.tick();
            if self.stopped {
                return;
            }
            let node = cursor.node();
            let step = crate::visit(self, node);
            // Keywords and punctuation (`export`, `{`) sit between a comment and its declaration without ending the wait.
            if !step.keep && !step.wrap && node.is_named() {
                self.level_mut().pending = Pending::default();
            }
            if step.descend {
                if self.levels.len() >= MAX_TREE_DEPTH {
                    self.note(Incomplete::TooDeep);
                } else if cursor.goto_first_child() {
                    let (parent, nest) = match step.parent {
                        Some(p) => (Some(p), self.current_nest() + 1),
                        None => (self.current_parent(), self.current_nest()),
                    };
                    let mut level = Level::new(parent, nest);
                    if step.wrap {
                        level.pending = std::mem::take(&mut self.level_mut().pending);
                    }
                    self.levels.push(level);
                    continue;
                }
            }
            if step.wrap {
                self.level_mut().pending = Pending::default();
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return;
                }
                if let Some(done) = self.levels.pop() {
                    // Regions never closed run to the end of what holds them.
                    let end = last_line(cursor.node());
                    for region in done.regions {
                        if let Some(symbol) = self.symbols.get_mut(region as usize) {
                            symbol.last_line = end.max(symbol.first_line);
                        }
                    }
                }
            }
        }
    }
}
