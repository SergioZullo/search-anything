//! Python: classes, functions and methods, decorators, docstrings, imports. A function's body is not entered, so
//! closures are not symbols.

use crate::docs;
use crate::model::Kind;
use crate::walk::{New, Step, Walker};
use tree_sitter::Node;

pub(crate) fn visit<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    match node.kind() {
        "comment" => {
            w.note_comment(node);
            Step::trivia()
        }
        "decorator" => {
            w.note_attribute(node);
            Step::trivia()
        }
        "decorated_definition" => Step::wrap(),
        "class_definition" => class(w, node),
        "function_definition" => function(w, node),
        "import_statement" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let module = match child.kind() {
                    "aliased_import" => child.child_by_field_name("name"),
                    "dotted_name" => Some(child),
                    _ => None,
                };
                if let Some(module) = module {
                    w.add_import(w.text(module));
                }
            }
            Step::skip()
        }
        "import_from_statement" => {
            if let Some(module) = node.child_by_field_name("module_name") {
                w.add_import(w.text(module));
            }
            Step::skip()
        }
        // Code that decides which definitions exist, at the top of a file or in a class.
        "module" | "ERROR" | "block" | "if_statement" | "elif_clause" | "else_clause"
        | "try_statement" | "except_clause" | "finally_clause" | "with_statement" => Step::into(),
        _ => Step::skip(),
    }
}

/// The docstring of a function or class: the first statement of its body, if it is a string.
fn docstring(w: &Walker, body: Option<Node>) -> Option<String> {
    let body = body?;
    let mut cursor = body.walk();
    for statement in body.named_children(&mut cursor).take(8) {
        match statement.kind() {
            "comment" => continue,
            "expression_statement" => {
                let string = statement.named_child(0).filter(|s| s.kind() == "string")?;
                return Some(docs::docstring(w.text(string)));
            }
            _ => return None,
        }
    }
    None
}

fn outer<'t>(node: Node<'t>) -> Node<'t> {
    node.parent()
        .filter(|p| p.kind() == "decorated_definition")
        .unwrap_or(node)
}

/// Where the head ends: at the colon in front of the body (a comment on the line after it is not part of it).
fn head_end(node: Node) -> usize {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == ":" {
            return child.start_byte();
        }
    }
    node.end_byte()
}

fn is_async(node: Node) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|c| c.kind() == "async")
}

fn class<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = w.field_text(node, "name");
    let body = node.child_by_field_name("body");
    let mut new = New::of(Kind::Class, name, node);
    new.outer = outer(node);
    new.body = body;
    new.signature = w.head(node.start_byte(), head_end(node));
    if let Some(supers) = node.child_by_field_name("superclasses") {
        let mut cursor = supers.walk();
        for arg in supers.named_children(&mut cursor) {
            if arg.kind() != "keyword_argument" && arg.kind() != "comment" {
                new.bases.push(w.text(arg).to_owned());
            }
        }
    }
    new.doc = docstring(w, body).filter(|d| !d.is_empty());
    match w.add(new) {
        Some(index) => Step::inside(index),
        None => Step::skip(),
    }
}

fn function<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = w.field_text(node, "name");
    let body = node.child_by_field_name("body");
    let in_class = w
        .current_parent()
        .and_then(|p| w.symbols.get(p as usize))
        .is_some_and(|s| s.kind == Kind::Class);
    let kind = if in_class {
        Kind::Method
    } else {
        Kind::Function
    };
    let mut new = New::of(kind, name, node);
    new.outer = outer(node);
    new.body = body;
    new.signature = w.head(node.start_byte(), head_end(node));
    if is_async(node) {
        new.modifiers.push("async".to_owned());
    }
    new.doc = docstring(w, body).filter(|d| !d.is_empty());
    w.add(new);
    Step::skip()
}
