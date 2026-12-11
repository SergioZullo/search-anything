//! The count for the settings page.

use super::*;
use crate::CountLimits;
use std::time::Duration;

fn counted(
    tree: &Tree,
    adjust: impl FnOnce(&mut CodeFolder),
    limits: CountLimits,
) -> crate::CountReport {
    Plan::new(&code_config(&tree.root(), adjust)).count(limits, &NEVER)
}

#[test]
fn kept_files_are_counted_by_extension() {
    let tree = Tree::new();
    for file in ["a.rs", "b.rs", "c.py", "Dockerfile", "d.json"] {
        tree.write(file, "");
    }
    let report = counted(&tree, |_| {}, CountLimits::default());
    let root = &report.roots[0];
    assert_eq!(root.kept, 4);
    assert_eq!(root.kept_by_type.get("rs"), Some(&2));
    assert_eq!(root.kept_by_type.get("dockerfile"), Some(&1));
    assert!(!report.at_least);
}

#[test]
fn what_each_filter_removes_is_counted_inside_the_folders_it_leaves_out() {
    let tree = Tree::new();
    for file in [
        "a.rs",
        "node_modules/x/a.js",
        "node_modules/x/b.js",
        "node_modules/y.ts",
        "build/o.js",
        "node_modules/readme.txt",
    ] {
        tree.write(file, "");
    }
    tree.write("g.tmp.rs", "");
    let report = counted(
        &tree,
        |folder| folder.excluded_patterns = vec!["*.tmp.rs".into()],
        CountLimits::default(),
    );
    let root = &report.roots[0];
    assert_eq!(root.kept, 1);
    let dependencies = &root.removed["dependencies"];
    assert_eq!(dependencies.files, 4);
    assert_eq!(dependencies.by_type.get("js"), Some(&2));
    assert_eq!(root.removed["build output"].files, 1);
    assert_eq!(root.removed["excluded by pattern"].files, 1);
    assert!(!report.at_least);
}

#[test]
fn the_count_agrees_with_a_crawl() {
    let tree = Tree::new();
    for file in [
        "a.rs",
        "src/b.py",
        "vendor/c.go",
        "x.min.js",
        "d.json",
        "e.md",
        "obj/f.cs",
    ] {
        tree.write(file, "");
    }
    let config = code_config(&tree.root(), |_| {});
    let plan = Plan::new(&config);
    let report = plan.count(CountLimits::default(), &NEVER);
    assert_eq!(
        report.roots[0].kept,
        plan.crawl(&NEVER).files().len() as u64
    );
}

#[test]
fn a_stopped_look_inside_says_at_least() {
    let tree = Tree::new();
    for file in 0..50 {
        tree.write(&format!("node_modules/f{file}.js"), "");
    }
    let limits = CountLimits {
        max_entries: 10,
        max_time: Duration::from_secs(60),
    };
    let report = counted(&tree, |_| {}, limits);
    assert!(report.at_least);
    let found = report.roots[0]
        .removed
        .get("dependencies")
        .map_or(0, |removed| removed.files);
    assert!(found < 50);
}

#[test]
fn a_look_that_runs_out_of_time_says_at_least() {
    let tree = Tree::new();
    for file in 0..600 {
        tree.write(&format!("node_modules/f{file}.js"), "");
    }
    let limits = CountLimits {
        max_entries: u64::MAX,
        max_time: Duration::ZERO,
    };
    assert!(counted(&tree, |_| {}, limits).at_least);
}

#[test]
fn a_chosen_list_of_types_leaves_the_rest_out_of_what_is_counted_inside() {
    let tree = Tree::new();
    tree.write("node_modules/a.js", "");
    tree.write("node_modules/b.ts", "");
    let report = counted(
        &tree,
        |folder| folder.types = crate::CodeTypes::Only(vec!["ts".into()]),
        CountLimits::default(),
    );
    assert_eq!(report.roots[0].removed["dependencies"].files, 1);
}

#[test]
fn a_missing_folder_is_unavailable_in_the_count() {
    let tree = Tree::new();
    let report =
        Plan::new(&code_config(&tree.path("nope"), |_| {})).count(CountLimits::default(), &NEVER);
    assert_eq!(report.unavailable.len(), 1);
    assert!(report.roots.is_empty());
}
