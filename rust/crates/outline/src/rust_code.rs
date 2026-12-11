//! Rust: functions, structs, enums, traits, impls (their methods are inside the impl, which is named for the type),
//! modules, constants, type aliases, macros by name, attributes and `///` docs.

use crate::model::Kind;
use crate::walk::{New, Step, Walker};
use tree_sitter::Node;

pub(crate) fn visit<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    match node.kind() {
        "line_comment" | "block_comment" => {
            // `//!` documents the file or module around it, not the item below it.
            if w.text(node).starts_with("//!") || w.text(node).starts_with("/*!") {
                return Step::skip();
            }
            w.note_comment(node);
            Step::trivia()
        }
        "attribute_item" => {
            w.note_attribute(node);
            Step::trivia()
        }
        "use_declaration" => {
            if let Some(argument) = node.child_by_field_name("argument") {
                w.add_import(w.text(argument));
            }
            Step::skip()
        }
        "source_file" | "ERROR" | "declaration_list" | "enum_variant_list" | "foreign_mod_item" => {
            Step::into()
        }
        "mod_item" => item(w, node, Kind::Module, true),
        "struct_item" => item(w, node, Kind::Struct, false),
        "union_item" => item(w, node, Kind::Struct, false),
        "enum_item" => item(w, node, Kind::Enum, true),
        "enum_variant" => item(w, node, Kind::EnumMember, false),
        "trait_item" => item(w, node, Kind::Trait, true),
        "impl_item" => impl_block(w, node),
        "function_item" | "function_signature_item" => {
            let in_type = w
                .current_parent()
                .and_then(|p| w.symbols.get(p as usize))
                .is_some_and(|s| matches!(s.kind, Kind::Impl | Kind::Trait));
            item(
                w,
                node,
                if in_type {
                    Kind::Method
                } else {
                    Kind::Function
                },
                false,
            )
        }
        "const_item" | "static_item" => item(w, node, Kind::Constant, false),
        "type_item" | "associated_type" => item(w, node, Kind::TypeAlias, false),
        "macro_definition" => item(w, node, Kind::Macro, false),
        _ => Step::skip(),
    }
}

/// `pub`, `async unsafe`, ... as written in front of the item.
fn modifiers(w: &Walker, node: Node) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "visibility_modifier" => out.push(crate::text::collapse(w.text(child))),
            "function_modifiers" => out.extend(w.text(child).split_whitespace().map(str::to_owned)),
            "unsafe" => out.push("unsafe".to_owned()),
            _ => {}
        }
    }
    if node.kind() == "union_item" {
        out.push("union".to_owned());
    }
    out
}

fn item<'t>(w: &mut Walker<'t, '_>, node: Node<'t>, kind: Kind, enter: bool) -> Step {
    let name = w.field_text(node, "name");
    let mut new = New::of(kind, name, node);
    new.modifiers = modifiers(w, node);
    let body = node.child_by_field_name("body");
    new.signature = w.between(
        node.start_byte(),
        body.map_or(node.end_byte(), |b| b.start_byte()),
    );
    if enter || matches!(kind, Kind::Function | Kind::Method) {
        new.body = body;
    }
    if kind == Kind::Trait
        && let Some(bounds) = node.child_by_field_name("bounds")
    {
        bound_names(w, bounds, &mut new.bases);
    }
    match w.add(new) {
        Some(index) if enter => Step::inside(index),
        _ => Step::skip(),
    }
}

fn bound_names(w: &Walker, bounds: Node, out: &mut Vec<String>) {
    let mut cursor = bounds.walk();
    for bound in bounds.named_children(&mut cursor) {
        if bound.kind() != "comment" {
            out.push(w.text(bound).to_owned());
        }
    }
}

/// `impl<T> Trait for Type<T> where ...`: named for the type, with the trait as its base.
fn impl_block<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let type_text = w.field_text(node, "type");
    let name = type_text
        .split('<')
        .next()
        .unwrap_or(&type_text)
        .trim()
        .to_owned();
    let mut new = New::of(Kind::Impl, name, node);
    new.modifiers = modifiers(w, node);
    let body = node.child_by_field_name("body");
    new.signature = w
        .between(
            node.start_byte(),
            body.map_or(node.end_byte(), |b| b.start_byte()),
        )
        .trim_end_matches(',')
        .to_owned();
    new.body = body;
    if let Some(t) = node.child_by_field_name("trait") {
        new.bases.push(w.text(t).to_owned());
    }
    match w.add(new) {
        Some(index) => Step::inside(index),
        None => Step::skip(),
    }
}
