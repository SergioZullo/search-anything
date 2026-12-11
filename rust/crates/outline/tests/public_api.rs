//! What other crates may rely on: the outline's version number and its identifier splitting.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

#[test]
fn the_outline_version_is_a_number_that_starts_at_one() {
    assert_eq!(outline::VERSION, 1);
}

#[test]
fn words_is_public_and_splits_names_as_describe_writes_them() {
    assert_eq!(
        outline::words("OrderService.CancelAsync"),
        "order service cancel async"
    );
    assert_eq!(outline::words("HTTPServer"), "http server");
}
