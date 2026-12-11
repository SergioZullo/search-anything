//! The text a later step gives the search index for a symbol.

mod common;
use common::*;
use outline::*;

fn described(o: &Outline, qualified: &str) -> String {
    describe(o, find(o, qualified))
}

#[test]
fn a_method_with_attributes_and_docs() {
    let o = read(Language::CSharp, &sample("orders.cs"));
    assert_eq!(
        described(&o, "Acme.Orders.OrderService.CancelAsync"),
        "method Acme.Orders.OrderService.CancelAsync: acme orders order service cancel async (in OrderService)\n\
         attributes: HttpPost(\"orders/{id}/cancel\"), ProducesResponseType(StatusCodes.Status204NoContent)\n\
         Cancels an order that has not shipped.\n\
         parameter id: The order's id.\n\
         returns: True when it was cancelled.\n\
         public async Task<bool> CancelAsync(int id, CancellationToken ct = default)"
    );
}

#[test]
fn a_class_names_its_bases() {
    let o = read(Language::CSharp, &sample("orders.cs"));
    let text = described(&o, "Acme.Orders.OrderService");
    assert!(text.contains("\nbases: BaseService, IPriced\n"), "{text}");
    assert!(
        text.starts_with(
            "class Acme.Orders.OrderService: acme orders order service (in Acme.Orders)"
        ),
        "{text}"
    );
}

#[test]
fn the_same_symbol_gives_the_same_text() {
    let o = read(Language::CSharp, &sample("orders.cs"));
    for s in &o.symbols {
        assert_eq!(describe(&o, s), describe(&o, s));
    }
}

#[test]
fn it_never_gives_more_than_the_limit() {
    let text = format!(
        "/// {}\n[Attr(\"{}\")]\nclass {} : {} {{ }}\n",
        "doc ".repeat(2_000),
        "a".repeat(2_000),
        "Name".repeat(40),
        "Base".repeat(100)
    );
    let o = read(Language::CSharp, &text);
    let d = describe(&o, &o.symbols[0]);
    assert!(
        d.chars().count() <= DESCRIPTION_CHARS,
        "{}",
        d.chars().count()
    );
    assert_eq!(DESCRIPTION_CHARS, 1_200);
    assert!(d.lines().count() <= 6);
}

#[test]
fn every_symbol_of_every_sample_has_a_short_description() {
    for (name, language) in all_samples() {
        let o = read(language, &sample(name));
        for s in &o.symbols {
            let d = describe(&o, s);
            assert!(
                !d.is_empty() && d.chars().count() <= DESCRIPTION_CHARS,
                "{name} {}",
                s.qualified_name
            );
            assert!(d.contains(s.kind.name()), "{name} {}", s.qualified_name);
        }
    }
}

#[test]
fn a_python_method() {
    let o = read(Language::Python, &sample("service.py"));
    assert_eq!(
        described(&o, "OrderService.cancel"),
        "method OrderService.cancel: order service cancel (in OrderService)\n\
         attributes: staticmethod\n\
         Cancels an order.\n\
         async def cancel(order_id: int, *, force: bool = False) -> bool"
    );
}
