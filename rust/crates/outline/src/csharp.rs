//! C#: namespaces (block and file-scoped), types, members, local functions, regions, `#if` blocks, top-level statements.

use crate::model::Kind;
use crate::walk::{New, Step, Walker, first_line, last_line};
use tree_sitter::Node;

pub(crate) fn visit<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    match node.kind() {
        "comment" => {
            w.note_comment(node);
            Step::trivia()
        }
        "using_directive" => {
            using(w, node);
            Step::skip()
        }
        "namespace_declaration" => {
            let name = w.field_text(node, "name");
            declaration(w, node, Kind::Namespace, name)
        }
        "file_scoped_namespace_declaration" => file_scoped_namespace(w, node),
        "class_declaration" => named(w, node, Kind::Class),
        "struct_declaration" => named(w, node, Kind::Struct),
        "interface_declaration" => named(w, node, Kind::Interface),
        "enum_declaration" => named(w, node, Kind::Enum),
        "record_declaration" => named(w, node, Kind::Record),
        "delegate_declaration" => named(w, node, Kind::Delegate),
        "method_declaration" => method(w, node),
        "local_function_statement" => named(w, node, Kind::LocalFunction),
        "constructor_declaration" => named(w, node, Kind::Constructor),
        "destructor_declaration" => {
            let name = format!("~{}", w.field_text(node, "name"));
            declaration(w, node, Kind::Destructor, name)
        }
        "property_declaration" => property(w, node),
        "event_declaration" => property(w, node),
        "indexer_declaration" => declaration(w, node, Kind::Indexer, "this".to_owned()),
        "operator_declaration" => operator(w, node, false),
        "conversion_operator_declaration" => operator(w, node, true),
        "event_field_declaration" => fields(w, node, true),
        "field_declaration" => fields(w, node, false),
        "enum_member_declaration" => {
            let name = w.field_text(node, "name");
            let mut new = New::of(Kind::EnumMember, name, node);
            new.signature = w.between(node.start_byte(), node.end_byte());
            w.add(new);
            Step::skip()
        }
        "global_statement" => top_level(w, node),
        "preproc_region" => region(w, node),
        "preproc_endregion" => {
            let end = first_line(node);
            let open = w.level_mut().regions.pop();
            if let Some(symbol) = open.and_then(|i| w.symbols.get_mut(i as usize)) {
                symbol.last_line = end.max(symbol.first_line);
            }
            Step::skip()
        }
        // Containers that are not symbols but hold some: `#if` blocks, bodies, error recovery.
        "compilation_unit"
        | "declaration_list"
        | "enum_member_declaration_list"
        | "preproc_if"
        | "preproc_elif"
        | "preproc_else"
        | "ERROR" => Step::into(),
        // Heads and leaves: nothing to find inside.
        "attribute_list"
        | "parameter_list"
        | "base_list"
        | "type_parameter_list"
        | "type_parameter_constraints_clause"
        | "modifier"
        | "string_literal"
        | "identifier"
        | "interpolated_string_expression"
        | "verbatim_string_literal"
        | "raw_string_literal" => Step::skip(),
        _ => Step::into(),
    }
}

fn using(w: &mut Walker, node: Node) {
    let text = crate::text::collapse(w.text(node));
    let text = text.strip_prefix("global ").unwrap_or(&text);
    let text = text.strip_prefix("using ").unwrap_or(text);
    let text = text.trim_end_matches(';').trim();
    w.add_import(text);
}

fn named<'t>(w: &mut Walker<'t, '_>, node: Node<'t>, kind: Kind) -> Step {
    let name = w.field_text(node, "name");
    declaration(w, node, kind, name)
}

fn method<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let mut name = w.field_text(node, "name");
    let mut cursor = node.walk();
    let specifier = node
        .children(&mut cursor)
        .find(|c| c.kind() == "explicit_interface_specifier");
    if let Some(specifier) = specifier {
        // `IPriced<T>.` in front of the name.
        let interface = crate::text::collapse(w.text(specifier));
        name = format!("{interface}{name}");
    }
    declaration(w, node, Kind::Method, name)
}

fn property<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let mut name = w.field_text(node, "name");
    let mut cursor = node.walk();
    let specifier = node
        .children(&mut cursor)
        .find(|c| c.kind() == "explicit_interface_specifier");
    if let Some(specifier) = specifier {
        let interface = crate::text::collapse(w.text(specifier));
        name = format!("{interface}{name}");
    }
    let kind = if node.kind() == "event_declaration" {
        Kind::Event
    } else {
        Kind::Property
    };
    declaration(w, node, kind, name)
}

/// `operator +` and `implicit operator int`: the words as written between the modifiers and the parameters.
fn operator<'t>(w: &mut Walker<'t, '_>, node: Node<'t>, conversion: bool) -> Step {
    let mut start = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let wanted = if conversion {
            matches!(child.kind(), "implicit" | "explicit")
        } else {
            child.kind() == "operator"
        };
        if wanted {
            start = Some(child.start_byte());
            break;
        }
    }
    let end = node
        .child_by_field_name("parameters")
        .map_or(node.end_byte(), |p| p.start_byte());
    let name = match start {
        Some(start) => w.between(start, end),
        None => "operator".to_owned(),
    };
    declaration(w, node, Kind::Operator, name)
}

/// Fields that are const or static readonly (one symbol for each name declared) and events declared as fields.
fn fields<'t>(w: &mut Walker<'t, '_>, node: Node<'t>, event: bool) -> Step {
    let head = header(w, node);
    let is_const = head.modifiers.iter().any(|m| m == "const");
    let is_static_readonly = head.modifiers.iter().any(|m| m == "static")
        && head.modifiers.iter().any(|m| m == "readonly");
    if !event && !is_const && !is_static_readonly {
        return Step::skip();
    }
    let kind = if event {
        Kind::Event
    } else if is_const {
        Kind::Constant
    } else {
        Kind::Field
    };
    let signature = w.between(head.start, node.end_byte());
    let mut names: Vec<String> = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "variable_declaration" {
            let mut inner = child.walk();
            for declarator in child.children(&mut inner) {
                if declarator.kind() == "variable_declarator" {
                    names.push(w.field_text(declarator, "name"));
                }
            }
        }
    }
    for name in names {
        let mut new = New::of(kind, name, node);
        new.signature = signature.clone();
        new.modifiers = head.modifiers.clone();
        new.attributes = head.attributes.clone();
        if w.add(new).is_none() {
            break;
        }
    }
    Step::skip()
}

/// What the children in front of a declaration's body say.
struct Header<'t> {
    modifiers: Vec<String>,
    attributes: Vec<String>,
    bases: Vec<String>,
    /// Where the declaration's own text starts (after its attributes).
    start: usize,
    /// Where the signature ends, and the body if there is one.
    end: usize,
    body: Option<Node<'t>>,
    is_struct_record: bool,
}

fn header<'t>(w: &Walker<'t, '_>, node: Node<'t>) -> Header<'t> {
    let mut head = Header {
        modifiers: Vec::new(),
        attributes: Vec::new(),
        bases: Vec::new(),
        start: node.start_byte(),
        end: node.end_byte(),
        body: None,
        is_struct_record: false,
    };
    let mut seen_start = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let kind = child.kind();
        match kind {
            "attribute_list" => {
                attribute_list(w, child, &mut head.attributes);
                continue;
            }
            "preproc_if_in_attribute_list" | "comment" => continue,
            _ => {}
        }
        if !seen_start {
            head.start = child.start_byte();
            seen_start = true;
        }
        match kind {
            "modifier" => head.modifiers.push(w.text(child).to_owned()),
            "struct" if node.kind() == "record_declaration" => head.is_struct_record = true,
            "base_list" => base_list(w, child, &mut head.bases),
            "block"
            | "arrow_expression_clause"
            | "declaration_list"
            | "enum_member_declaration_list"
            | "accessor_list" => {
                head.end = child.start_byte();
                head.body = Some(child);
                break;
            }
            _ => {}
        }
    }
    head
}

fn attribute_list(w: &Walker, list: Node, out: &mut Vec<String>) {
    let mut target = String::new();
    let mut cursor = list.walk();
    for child in list.children(&mut cursor) {
        match child.kind() {
            "attribute_target_specifier" => {
                target = crate::text::collapse(w.text(child));
            }
            "attribute" => {
                let text = crate::text::collapse(w.text(child));
                out.push(if target.is_empty() {
                    text
                } else {
                    format!("{target} {text}")
                });
            }
            _ => {}
        }
    }
}

fn base_list(w: &Walker, list: Node, out: &mut Vec<String>) {
    let mut cursor = list.walk();
    for child in list.named_children(&mut cursor) {
        match child.kind() {
            "argument_list" | "comment" => {}
            "primary_constructor_base_type" => {
                if let Some(t) = child.child_by_field_name("type") {
                    out.push(w.text(t).to_owned());
                }
            }
            _ => out.push(w.text(child).to_owned()),
        }
    }
}

/// The accessors of a property as written in its head: `{ get; private set; }`.
fn accessor_summary(w: &Walker, list: Node) -> (String, bool) {
    let mut parts: Vec<String> = Vec::new();
    let mut has_body = false;
    let mut cursor = list.walk();
    for accessor in list.named_children(&mut cursor) {
        if accessor.kind() != "accessor_declaration" {
            continue;
        }
        has_body |= accessor.child_by_field_name("body").is_some();
        let mut mods: Vec<&str> = Vec::new();
        let mut inner = accessor.walk();
        for child in accessor.children(&mut inner) {
            if child.kind() == "modifier" {
                mods.push(w.text(child));
            }
        }
        let name = w.field_text(accessor, "name");
        mods.push(&name);
        parts.push(format!("{};", mods.join(" ")));
    }
    (format!("{{ {} }}", parts.join(" ")), has_body)
}

/// A symbol for a declaration whose children are inside it.
fn declaration<'t>(w: &mut Walker<'t, '_>, node: Node<'t>, kind: Kind, name: String) -> Step {
    let head = header(w, node);
    let mut new = New::of(kind, name, node);
    let mut signature = w.between(head.start, head.end);
    let mut body = head.body;
    if let Some(list) = body.filter(|b| b.kind() == "accessor_list") {
        let (summary, has_body) = accessor_summary(w, list);
        signature = format!("{signature} {summary}");
        if !has_body {
            body = None;
        }
    }
    new.signature = signature;
    new.modifiers = head.modifiers;
    new.attributes = head.attributes;
    new.bases = head.bases;
    if head.is_struct_record {
        new.modifiers.push("struct".to_owned());
    }
    new.body = body;
    match w.add(new) {
        Some(index) => Step::inside(index),
        None => Step::skip(),
    }
}

/// `namespace A.B;`: it is a sibling of what follows it, which it holds until the end of the file.
fn file_scoped_namespace<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = w.field_text(node, "name");
    let mut new = New::of(Kind::Namespace, name, node);
    new.signature = w.between(node.start_byte(), node.end_byte());
    new.last_line = Some(w.file_last_line);
    if let Some(index) = w.add(new) {
        let level = w.level_mut();
        level.parent = Some(index);
        level.nest += 1;
    }
    Step::skip()
}

/// The statements at the top of the file are one symbol, from the first to the last of them.
fn top_level<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let index = match w.top_level {
        Some(index) => index,
        None => {
            let mut last = node;
            if let Some(parent) = node.parent() {
                let mut cursor = parent.walk();
                if cursor.goto_last_child() {
                    loop {
                        if cursor.node().kind() == "global_statement" {
                            last = cursor.node();
                            break;
                        }
                        if !cursor.goto_previous_sibling() {
                            break;
                        }
                    }
                }
            }
            let mut new = New::of(Kind::TopLevel, "top-level statements".to_owned(), node);
            new.last_line = Some(last_line(last));
            let Some(index) = w.add(new) else {
                return Step::skip();
            };
            w.top_level = Some(index);
            index
        }
    };
    Step::inside(index)
}

fn region<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = w.field_text(node, "content");
    let mut new = New::of(Kind::Region, name.trim().to_owned(), node);
    new.signature = crate::text::collapse(w.text(node));
    new.last_line = Some(first_line(node));
    if let Some(index) = w.add(new) {
        w.level_mut().regions.push(index);
    }
    Step::skip()
}
