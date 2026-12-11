//! What the reader finds in code, one fact at a time. Expected values are written by hand from the samples.

mod common;
use common::*;
use outline::{Incomplete, Kind, Language};

fn cs() -> outline::Outline {
    read(Language::CSharp, &sample("orders.cs"))
}

#[test]
fn csharp_file_scoped_namespace_holds_the_types_after_it() {
    let o = cs();
    let ns = find(&o, "Acme.Orders");
    assert_eq!(ns.kind, Kind::Namespace);
    assert_eq!(
        ns.last_line, o.lines,
        "a file-scoped namespace runs to the end of the file"
    );
    let service = find(&o, "Acme.Orders.OrderService");
    assert_eq!(service.parent, Some(index_of(&o, "Acme.Orders")));
}

#[test]
fn csharp_class_has_its_bases_attributes_and_primary_constructor() {
    let o = cs();
    let s = find(&o, "Acme.Orders.OrderService");
    assert_eq!(s.kind, Kind::Class);
    assert_eq!(s.bases, ["BaseService", "IPriced"]);
    assert_eq!(s.attributes, ["ApiController", "Route(\"orders\")"]);
    assert_eq!(s.modifiers, ["public", "partial"]);
    assert_eq!(
        s.signature,
        "public partial class OrderService(ILogger<OrderService> log, int limit) : BaseService, IPriced"
    );
}

#[test]
fn csharp_method_keeps_the_attribute_arguments_as_text() {
    let o = cs();
    let m = find(&o, "Acme.Orders.OrderService.CancelAsync");
    assert_eq!(m.kind, Kind::Method);
    assert_eq!(
        m.attributes,
        [
            "HttpPost(\"orders/{id}/cancel\")",
            "ProducesResponseType(StatusCodes.Status204NoContent)"
        ]
    );
}

#[test]
fn csharp_xml_doc_becomes_plain_text() {
    let o = cs();
    let m = find(&o, "Acme.Orders.OrderService.Find");
    assert_eq!(
        m.doc,
        "Picks the first match.\n\
         type parameter T: The item type.\n\
         parameter items: What to look in.\n\
         parameter pred: The test. Must not be null.\n\
         returns: The match, or null.\n\
         throws ArgumentNullException: When pred is missing."
    );
}

#[test]
fn csharp_doc_shows_cref_as_the_name_and_notes_inheritdoc() {
    let o = cs();
    let class = find(&o, "Acme.Orders.OrderService");
    assert_eq!(
        class.doc,
        "Handles orders: finding, pricing and cancelling them.\n\
         remarks: Safe to call from several threads. See Order and Price."
    );
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.Price").doc,
        "inherits documentation"
    );
}

#[test]
fn csharp_plain_comment_above_a_type_is_its_doc_when_there_is_no_doc_comment() {
    let o = cs();
    assert_eq!(
        find(&o, "Acme.Orders.BaseService").doc,
        "The base of every service in this file."
    );
}

#[test]
fn csharp_local_function_belongs_to_its_method() {
    let o = cs();
    let local = find(&o, "Acme.Orders.OrderService.CancelAsync.CanCancel");
    assert_eq!(local.kind, Kind::LocalFunction);
    assert_eq!(
        local.parent,
        Some(index_of(&o, "Acme.Orders.OrderService.CancelAsync"))
    );
}

#[test]
fn csharp_regions_are_symbols_and_do_not_own_their_members() {
    let o = cs();
    let region = find(&o, "Acme.Orders.OrderService.Pricing");
    assert_eq!(region.kind, Kind::Region);
    let price = find(&o, "Acme.Orders.OrderService.Price");
    assert!(price.first_line > region.first_line && price.last_line < region.last_line);
    assert_eq!(price.parent, Some(index_of(&o, "Acme.Orders.OrderService")));
}

#[test]
fn csharp_both_sides_of_an_if_block_are_read() {
    let o = cs();
    let traces = o
        .symbols
        .iter()
        .filter(|s| s.qualified_name == "Acme.Orders.OrderService.Trace")
        .count();
    assert_eq!(traces, 2);
}

#[test]
fn csharp_explicit_interface_implementation_keeps_the_interface_in_its_name() {
    let o = cs();
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.IPriced.Price").kind,
        Kind::Method
    );
}

#[test]
fn csharp_only_const_and_static_readonly_fields_are_symbols() {
    let o = cs();
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.MaxLines").kind,
        Kind::Constant
    );
    assert_eq!(find(&o, "Acme.Orders.OrderService.Grace").kind, Kind::Field);
    assert!(!o.symbols.iter().any(|s| s.name == "_orders"));
    assert!(!o.symbols.iter().any(|s| s.name == "Calls"));
}

#[test]
fn csharp_members_of_every_shape() {
    let o = cs();
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.Changed").kind,
        Kind::Event
    );
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.this").kind,
        Kind::Indexer
    );
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.operator +").kind,
        Kind::Operator
    );
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.implicit operator int").kind,
        Kind::Operator
    );
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.~OrderService").kind,
        Kind::Destructor
    );
    assert_eq!(
        find(&o, "Acme.Orders.OrderService.Name").kind,
        Kind::Property
    );
    assert_eq!(find(&o, "Acme.Orders.OrderChanged").kind, Kind::Delegate);
    assert_eq!(
        find(&o, "Acme.Orders.OrderState.Cancelled").kind,
        Kind::EnumMember
    );
    assert_eq!(find(&o, "Acme.Orders.OrderService.Order").kind, Kind::Class);
    assert_eq!(find(&o, "Acme.Orders.Parcel").kind, Kind::Record);
    assert_eq!(find(&o, "Acme.Orders.Cents").kind, Kind::Struct);
}

#[test]
fn csharp_generic_constraints_are_in_the_signature() {
    let o = cs();
    assert_eq!(
        find(&o, "Acme.Orders.Cache").signature,
        "public class Cache<TKey, TValue> where TKey : notnull where TValue : class, new()"
    );
}

#[test]
fn csharp_imports_are_listed() {
    assert_eq!(
        cs().imports,
        [
            "System",
            "System.Collections.Generic",
            "static System.Math",
            "Money = Acme.Billing.Money"
        ]
    );
}

#[test]
fn csharp_nested_block_namespaces_make_one_dotted_chain() {
    let o = read(Language::CSharp, &sample("legacy.cs"));
    let w = o
        .symbols
        .iter()
        .filter(|s| s.qualified_name == "Acme.Legacy.Reports.Writer")
        .count();
    assert_eq!(w, 2, "two partial parts, two symbols");
    assert_eq!(
        find(&o, "Acme.Legacy.Reports.Writer.Line").doc,
        "Writes one line. Does not flush."
    );
}

#[test]
fn csharp_top_level_statements_are_one_symbol_with_their_local_functions() {
    let o = read(Language::CSharp, &sample("Program.cs"));
    let top = o
        .symbols
        .iter()
        .find(|s| s.kind == Kind::TopLevel)
        .expect("top-level symbol");
    assert_eq!((top.first_line, top.last_line), (3, 7));
    let twice = o
        .symbols
        .iter()
        .find(|s| s.name == "Twice")
        .expect("local function");
    assert_eq!(twice.kind, Kind::LocalFunction);
}

#[test]
fn typescript_class_with_decorators_and_heritage() {
    let o = read(Language::TypeScript, &sample("service.ts"));
    let c = find(&o, "OrderService");
    assert_eq!(c.kind, Kind::Class);
    assert_eq!(c.bases, ["BaseService<T>", "IPriced", "Disposable"]);
    assert_eq!(c.attributes, ["Injectable()"]);
    assert_eq!(c.modifiers, ["export"]);
    let m = find(&o, "OrderService.cancel");
    assert_eq!(m.attributes, ["Post(\"orders/:id/cancel\")"]);
    assert_eq!(m.doc, "Cancels an order.");
    assert_eq!(find(&o, "OrderService.size").kind, Kind::Property);
    assert_eq!(find(&o, "OrderService.constructor").kind, Kind::Constructor);
}

#[test]
fn typescript_exports_functions_consts_and_defaults() {
    let o = read(Language::TypeScript, &sample("service.ts"));
    assert_eq!(find(&o, "add").doc, "Adds two numbers.");
    assert_eq!(find(&o, "handler").kind, Kind::Function);
    assert_eq!(find(&o, "config").kind, Kind::Constant);
    assert!(
        !o.symbols.iter().any(|s| s.name == "limit"),
        "an exported number is not a symbol"
    );
    let default = o
        .symbols
        .iter()
        .find(|s| s.name == "default")
        .expect("default export");
    assert_eq!(default.kind, Kind::Class);
    assert_eq!(find(&o, "Tools.Hammer").kind, Kind::Class);
    assert_eq!(find(&o, "legacy").kind, Kind::Namespace);
    assert_eq!(
        o.imports,
        ["@angular/core", "./order", "./util", "fs", "./more"]
    );
}

#[test]
fn tsx_finds_react_components() {
    let o = read(Language::Tsx, &sample("component.tsx"));
    assert_eq!(find(&o, "Counter").kind, Kind::Component);
    assert_eq!(find(&o, "Label").kind, Kind::Component);
    assert_eq!(find(&o, "App").kind, Kind::Component);
    assert_eq!(find(&o, "helper").kind, Kind::Function);
    assert_eq!(find(&o, "plain").kind, Kind::Function);
}

#[test]
fn python_classes_functions_decorators_and_docstrings() {
    let o = read(Language::Python, &sample("service.py"));
    let c = find(&o, "OrderService");
    assert_eq!(c.attributes, ["dataclass", "register(\"orders\")"]);
    assert_eq!(c.bases, ["Base"]);
    assert_eq!(c.doc, "Handles orders.\n\nFinds, prices and cancels them.");
    assert_eq!(find(&o, "OrderService.size").doc, "How many orders.");
    assert_eq!(find(&o, "OrderService.cancel").modifiers, ["async"]);
    assert_eq!(find(&o, "OrderService.cancel").kind, Kind::Method);
    assert_eq!(find(&o, "top_level").kind, Kind::Function);
    assert!(
        !o.symbols.iter().any(|s| s.name == "inner"),
        "closures are not symbols"
    );
    assert_eq!(find(&o, "Base").doc, "The base of the services.");
    assert_eq!(o.imports, ["os", "typing", "decimal", "."]);
}

#[test]
fn rust_methods_belong_to_the_type_they_are_implemented_for() {
    let o = read(Language::Rust, &sample("orders.rs"));
    let imp = o
        .symbols
        .iter()
        .find(|s| s.kind == Kind::Impl && s.bases == ["Priced"])
        .expect("trait impl");
    assert_eq!(imp.name, "Parcel");
    let price = o.symbols.iter().find(|s| {
        s.qualified_name == "Parcel.price" && s.parent == Some(index_of(&o, "Parcel"))
            || s.name == "price"
                && s.kind == Kind::Method
                && s.parent
                    .is_some_and(|p| o.symbols[p as usize].kind == Kind::Impl)
    });
    assert!(price.is_some());
    assert_eq!(find(&o, "Parcel.new").doc, "Makes one.");
    assert_eq!(find(&o, "Parcel").attributes, ["derive(Debug, Clone)"]);
    assert_eq!(find(&o, "Priced").bases, ["Display", "Send"]);
    assert_eq!(find(&o, "billing.with_tax").kind, Kind::Function);
    assert_eq!(find(&o, "twice").kind, Kind::Macro);
    assert_eq!(find(&o, "MAX").kind, Kind::Constant);
}

#[test]
fn nothing_found_is_an_empty_complete_outline() {
    let o = read(Language::CSharp, "");
    assert!(o.complete && o.symbols.is_empty() && o.why.is_none());
    let _ = Incomplete::Cancelled;
}

#[test]
fn a_comment_with_a_blank_line_before_the_declaration_is_not_its_doc() {
    // Rust's line comments swallow their line break, so they end at the start of the next row: that row is not theirs.
    let o = read(
        Language::Rust,
        "/// not for f\n\nfn f() {}\n/// for g\nfn g() {}\n",
    );
    assert_eq!(find(&o, "f").doc, "");
    assert_eq!(find(&o, "g").doc, "for g");
    let o = read(
        Language::CSharp,
        "// not for A\n\nclass A { }\n// for B\nclass B { }\n",
    );
    assert_eq!(find(&o, "A").doc, "");
    assert_eq!(find(&o, "B").doc, "for B");
}

#[test]
fn a_symbol_ending_in_a_line_break_ends_on_its_own_line() {
    let o = read(
        Language::Rust,
        "mod m {\n    fn f() {}\n}\n\nfn after() {}\n",
    );
    assert_eq!((find(&o, "m").first_line, find(&o, "m").last_line), (1, 3));
    let o = read(
        Language::CSharp,
        "#region R\nclass A { }\n#endregion\n\nclass B { }\n",
    );
    let r = find(&o, "R");
    assert_eq!((r.first_line, r.last_line), (1, 3));
}
