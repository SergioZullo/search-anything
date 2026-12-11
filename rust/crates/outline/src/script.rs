//! TypeScript, TSX, JavaScript and JSX: functions, classes and their members, interfaces, type aliases, enums,
//! namespaces, constants that hold a function or (when exported) an object, default exports, React components,
//! decorators and JSDoc. Function bodies are not entered: what is inside a function is not part of the file's outline.

use crate::limits::MAX_MARKUP_SCAN;
use crate::model::{Kind, Language};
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
        "import_statement" => {
            if let Some(source) = node.child_by_field_name("source") {
                w.add_import(unquote(w.text(source)));
            }
            Step::skip()
        }
        "export_statement" => {
            if let Some(source) = node.child_by_field_name("source") {
                w.add_import(unquote(w.text(source)));
            }
            Step::wrap()
        }
        "expression_statement" | "ambient_declaration" => Step::wrap(),
        "program" | "ERROR" | "statement_block" | "class_body" | "interface_body" | "enum_body" => {
            Step::into()
        }
        "function_declaration" | "generator_function_declaration" | "function_signature" => {
            function(w, node)
        }
        "function_expression" | "generator_function" | "arrow_function" => anonymous(w, node),
        "class_declaration" | "abstract_class_declaration" | "class" => class(w, node),
        "interface_declaration" => interface(w, node),
        "type_alias_declaration" => {
            let name = w.field_text(node, "name");
            simple(w, node, Kind::TypeAlias, name)
        }
        "enum_declaration" => {
            let name = w.field_text(node, "name");
            let mut new = base(w, node, Kind::Enum, name);
            new.body = node.child_by_field_name("body");
            finish(w, new, true)
        }
        "module" | "internal_module" => {
            let name = unquote(&w.field_text(node, "name")).to_owned();
            let mut new = base(w, node, Kind::Namespace, name);
            new.body = node.child_by_field_name("body");
            finish(w, new, true)
        }
        "method_definition" | "abstract_method_signature" | "method_signature" => method(w, node),
        "public_field_definition" | "field_definition" => field(w, node),
        "property_signature" => {
            let name = w.field_text(node, "name");
            simple(w, node, Kind::Property, name)
        }
        "enum_assignment" | "property_identifier" | "string" | "computed_property_name"
            if node.parent().is_some_and(|p| p.kind() == "enum_body") =>
        {
            let name = if node.kind() == "enum_assignment" {
                w.field_text(node, "name")
            } else {
                w.text(node).to_owned()
            };
            let mut new = New::of(Kind::EnumMember, unquote(&name).to_owned(), node);
            new.signature = w.between(node.start_byte(), node.end_byte());
            w.add(new);
            Step::skip()
        }
        "lexical_declaration" | "variable_declaration" => declaration(w, node),
        _ => Step::skip(),
    }
}

/// A string literal's text without its quotes.
fn unquote(s: &str) -> &str {
    s.trim().trim_matches(['"', '\'', '`'])
}

/// `export` and `default` when the declaration is exported, and the node whose lines and comments count.
fn exported<'t>(node: Node<'t>) -> (Node<'t>, Vec<String>) {
    match node.parent().filter(|p| p.kind() == "export_statement") {
        Some(parent) => {
            let mut mods = vec!["export".to_owned()];
            let mut cursor = parent.walk();
            if parent.children(&mut cursor).any(|c| c.kind() == "default") {
                mods.push("default".to_owned());
            }
            (parent, mods)
        }
        None => (node, Vec::new()),
    }
}

fn own_decorators(w: &Walker, node: Node) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "decorator" {
            out.push(crate::attribute_text(w.language, w.text(child)));
        }
    }
    out
}

/// The start of the declaration's own text: after any decorators written inside it.
fn start_after_decorators(node: Node) -> usize {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "decorator" && child.kind() != "comment" {
            return child.start_byte();
        }
    }
    node.start_byte()
}

/// A new symbol with what every declaration has: exported words, modifiers, decorators and the signature up to its body.
fn base<'t>(w: &Walker<'t, '_>, node: Node<'t>, kind: Kind, name: String) -> New<'t> {
    let (outer, mut modifiers) = exported(node);
    let mut new = New::of(kind, name, node);
    new.outer = outer;
    // The words of the declaration itself use the text of the accessibility modifier, not its kind.
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let k = child.kind();
        if k == "accessibility_modifier" {
            modifiers.push(w.text(child).to_owned());
        } else if matches!(
            k,
            "static" | "async" | "abstract" | "readonly" | "override" | "get" | "set" | "declare"
        ) {
            modifiers.push(k.to_owned());
        }
    }
    new.modifiers = modifiers;
    new.attributes = own_decorators(w, node);
    let body = node.child_by_field_name("body");
    let end = body.map_or(node.end_byte(), |b| b.start_byte());
    new.signature = w.between(start_after_decorators(node), end);
    new
}

fn finish<'t>(w: &mut Walker<'t, '_>, new: New<'t>, inside: bool) -> Step {
    match w.add(new) {
        Some(index) if inside => Step::inside(index),
        _ => Step::skip(),
    }
}

/// A declaration with nothing inside it worth entering.
fn simple<'t>(w: &mut Walker<'t, '_>, node: Node<'t>, kind: Kind, name: String) -> Step {
    let new = base(w, node, kind, name);
    finish(w, new, false)
}

fn has_capital(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

fn markup_language(language: Language) -> bool {
    matches!(
        language,
        Language::Tsx | Language::JavaScript | Language::Jsx
    )
}

/// Whether the node has JSX inside it: a function that returns markup with a capital for a name is a component. At
/// most [`MAX_MARKUP_SCAN`] nodes are looked at.
fn has_markup(node: Node) -> bool {
    let mut cursor = node.walk();
    let mut depth = 0usize;
    let mut looked = 0usize;
    loop {
        looked += 1;
        if looked > MAX_MARKUP_SCAN {
            return false;
        }
        if matches!(
            cursor.node().kind(),
            "jsx_element" | "jsx_self_closing_element" | "jsx_fragment"
        ) {
            return true;
        }
        if cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        loop {
            if depth == 0 {
                return false;
            }
            if cursor.goto_next_sibling() {
                break;
            }
            cursor.goto_parent();
            depth -= 1;
        }
    }
}

fn function_kind(w: &Walker, node: Node, name: &str) -> Kind {
    if markup_language(w.language) && has_capital(name) && has_markup(node) {
        Kind::Component
    } else {
        Kind::Function
    }
}

fn function<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = w.field_text(node, "name");
    let kind = function_kind(w, node, &name);
    let mut new = base(w, node, kind, name);
    new.body = node.child_by_field_name("body");
    finish(w, new, false)
}

/// A function or class written as an expression: only `export default` ones, and named ones in a statement of their own.
fn anonymous<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let parent_kind = node.parent().map(|p| p.kind());
    let name = w.field_text(node, "name");
    let wanted = parent_kind == Some("export_statement")
        || (!name.is_empty() && parent_kind == Some("expression_statement"));
    if !wanted {
        return Step::skip();
    }
    let name = if name.is_empty() {
        "default".to_owned()
    } else {
        name
    };
    let kind = function_kind(w, node, &name);
    let mut new = base(w, node, kind, name);
    new.body = node.child_by_field_name("body");
    finish(w, new, false)
}

fn class<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let mut name = w.field_text(node, "name");
    if name.is_empty() {
        if node
            .parent()
            .is_some_and(|p| p.kind() == "export_statement")
        {
            name = "default".to_owned();
        } else {
            return Step::skip();
        }
    }
    let mut new = base(w, node, Kind::Class, name);
    new.body = node.child_by_field_name("body");
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "class_heritage" {
            heritage(w, child, &mut new.bases);
        }
    }
    finish(w, new, true)
}

/// `extends A<T> implements B, C`: each type as written.
fn heritage(w: &Walker, node: Node, out: &mut Vec<String>) {
    let mut cursor = node.walk();
    for clause in node.children(&mut cursor) {
        match clause.kind() {
            "extends_clause" => {
                let text = w.text(clause);
                out.push(
                    text.trim_start()
                        .strip_prefix("extends")
                        .unwrap_or(text)
                        .trim()
                        .to_owned(),
                );
            }
            "implements_clause" => {
                let mut inner = clause.walk();
                for t in clause.named_children(&mut inner) {
                    out.push(w.text(t).to_owned());
                }
            }
            "extends" | "comment" => {}
            // JavaScript: `class A extends B`.
            _ if clause.is_named() => out.push(w.text(clause).to_owned()),
            _ => {}
        }
    }
}

fn interface<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = w.field_text(node, "name");
    let mut new = base(w, node, Kind::Interface, name);
    new.body = node.child_by_field_name("body");
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "extends_type_clause" {
            let mut inner = child.walk();
            for t in child.named_children(&mut inner) {
                new.bases.push(w.text(t).to_owned());
            }
        }
    }
    finish(w, new, true)
}

fn method<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = w.field_text(node, "name");
    let mut cursor = node.walk();
    let accessor = node
        .children(&mut cursor)
        .any(|c| matches!(c.kind(), "get" | "set"));
    let kind = if name == "constructor" {
        Kind::Constructor
    } else if accessor {
        Kind::Property
    } else {
        Kind::Method
    };
    let mut new = base(w, node, kind, name);
    new.body = node.child_by_field_name("body");
    finish(w, new, false)
}

/// A class field is a symbol when it holds a function or has a decorator (`@Input() label`).
fn field<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let name = {
        let n = w.field_text(node, "name");
        if n.is_empty() {
            w.field_text(node, "property")
        } else {
            n
        }
    };
    let value = node.child_by_field_name("value");
    let holds_function = value.is_some_and(|v| {
        matches!(
            v.kind(),
            "arrow_function" | "function_expression" | "function"
        )
    });
    let decorated = !own_decorators(w, node).is_empty() || !w.level_mut().pending.attrs.is_empty();
    if !holds_function && !decorated {
        return Step::skip();
    }
    let kind = if holds_function {
        Kind::Method
    } else {
        Kind::Property
    };
    let mut new = base(w, node, kind, name);
    if let Some(v) = value {
        new.body = v.child_by_field_name("body");
        if holds_function {
            new.signature = w.between(
                start_after_decorators(node),
                new.body.map_or(v.end_byte(), |b| b.start_byte()),
            );
        } else {
            new.signature = w.between(start_after_decorators(node), v.start_byte());
            new.signature = new.signature.trim_end_matches([' ', '=']).to_owned();
        }
    }
    finish(w, new, false)
}

/// `const x = ...`: a function, a component, or (exported) an object; `require("m")` is an import.
fn declaration<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    let (outer, mods) = exported(node);
    let is_exported = outer.id() != node.id();
    let keyword = {
        let mut cursor = node.walk();
        node.children(&mut cursor)
            .find(|c| matches!(c.kind(), "const" | "let" | "var"))
            .map_or("const", |c| c.kind())
    };
    let mut declarators: Vec<Node<'t>> = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "variable_declarator" {
            declarators.push(child);
        }
    }
    for declarator in declarators {
        let Some(name_node) = declarator.child_by_field_name("name") else {
            continue;
        };
        if name_node.kind() != "identifier" {
            continue;
        }
        let name = w.text(name_node).to_owned();
        let Some(value) = declarator.child_by_field_name("value") else {
            continue;
        };
        let kind = match value.kind() {
            "arrow_function" | "function_expression" | "function" | "generator_function" => {
                Some(function_kind(w, value, &name))
            }
            "object" if is_exported => Some(Kind::Constant),
            "call_expression" => {
                require_import(w, value);
                // `memo(() => <div/>)`, `forwardRef(function Name() {...})`.
                if markup_language(w.language) && has_capital(&name) && has_markup(value) {
                    Some(Kind::Component)
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some(kind) = kind else { continue };
        let mut new = New::of(kind, name, declarator);
        new.outer = outer;
        new.modifiers = mods.clone();
        let body = value.child_by_field_name("body");
        let arguments = value.child_by_field_name("arguments");
        new.body = body.or(arguments).or(if value.kind() == "object" {
            Some(value)
        } else {
            None
        });
        let end = match (kind, body, arguments) {
            (Kind::Constant, _, _) | (_, None, None) => value.start_byte(),
            (_, Some(b), _) => b.start_byte(),
            // `const Label = memo(...)`: the call without what is in it.
            (_, None, Some(a)) => a.start_byte(),
        };
        let head = w.head(declarator.start_byte(), end);
        new.signature = if arguments.is_some() && body.is_none() {
            format!("{keyword} {head}(…)")
        } else {
            format!("{keyword} {head}")
        };
        if w.add(new).is_none() {
            break;
        }
    }
    Step::skip()
}

/// `require("fs")` as the value of a declaration.
fn require_import(w: &mut Walker, call: Node) {
    let is_require = call
        .child_by_field_name("function")
        .is_some_and(|f| f.kind() == "identifier" && w.text(f) == "require");
    if !is_require {
        return;
    }
    let first = call
        .child_by_field_name("arguments")
        .and_then(|a| a.named_child(0));
    if let Some(first) = first.filter(|f| f.kind() == "string") {
        w.add_import(unquote(w.text(first)));
    }
}
