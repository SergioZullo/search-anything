//! Folders skipped inside a main folder (`Config::main_excluded`).

use super::*;
use crate::{Because, CountLimits};

fn main_config(root: &Path, skipped: &[PathBuf]) -> Config {
    Config {
        main: vec![root.to_path_buf()],
        main_excluded: skipped.to_vec(),
        home: None,
        ..Config::default()
    }
}

fn notes() -> Tree {
    let tree = Tree::new();
    tree.write("a/x.md", "x");
    tree.write("a/deep/z.md", "z");
    tree.write("b/y.md", "y");
    tree.write("top.md", "t");
    tree
}

#[test]
fn a_walk_leaves_out_a_skipped_folder_and_what_is_below_it() {
    let tree = notes();
    let config = main_config(&tree.root(), &[tree.path("a")]);
    let crawl = crawl(&config);
    assert_eq!(kept(&crawl, &tree.root()), set(&["b/y.md", "top.md"]));
    assert_eq!(crawl.skipped_folders.get("excluded folder"), Some(&1));
}

#[test]
fn a_skipped_folder_outside_the_main_folder_does_nothing() {
    let tree = notes();
    let elsewhere = tempfile::tempdir().unwrap();
    let config = main_config(&tree.root(), &[elsewhere.path().join("a")]);
    assert_eq!(kept(&crawl(&config), &tree.root()).len(), 4);
}

#[test]
fn a_skipped_folder_is_not_given_to_a_sibling_main_folder() {
    let tree = notes();
    let config = Config {
        main: vec![tree.path("a"), tree.path("b")],
        main_excluded: vec![tree.path("a/deep")],
        home: None,
        ..Config::default()
    };
    assert_eq!(
        kept(&crawl(&config), &tree.root()),
        set(&["a/x.md", "b/y.md"])
    );
}

#[test]
fn a_skip_that_is_a_chosen_folder_is_ignored_the_chosen_folder_is_read() {
    let tree = notes();
    let config = Config {
        main: vec![tree.root(), tree.path("a")],
        main_excluded: vec![tree.path("a")],
        home: None,
        ..Config::default()
    };
    let crawl = crawl(&config);
    assert_eq!(
        kept(&crawl, &tree.root()),
        set(&["a/x.md", "a/deep/z.md", "b/y.md", "top.md"])
    );
}

#[test]
fn a_skip_that_holds_a_chosen_folder_leaves_out_the_rest_and_the_chosen_folder_is_read() {
    let tree = notes();
    tree.write("a/keep/k.md", "k");
    let config = Config {
        main: vec![tree.root(), tree.path("a/keep")],
        main_excluded: vec![tree.path("a")],
        home: None,
        ..Config::default()
    };
    assert_eq!(
        kept(&crawl(&config), &tree.root()),
        set(&["a/keep/k.md", "b/y.md", "top.md"])
    );
}

#[test]
fn a_skip_that_is_the_main_folder_itself_is_ignored() {
    let tree = notes();
    let config = main_config(&tree.root(), &[tree.root()]);
    assert_eq!(kept(&crawl(&config), &tree.root()).len(), 4);
}

#[test]
fn a_skip_does_not_reach_a_code_folder_inside() {
    let tree = notes();
    tree.write("a/code/m.rs", "fn main() {}");
    let mut config = main_config(&tree.root(), &[tree.path("a")]);
    config.code.push(CodeFolder::new(tree.path("a/code")));
    assert_eq!(
        kept(&crawl(&config), &tree.root()),
        set(&["a/code/m.rs", "b/y.md", "top.md"])
    );
}

#[test]
fn a_relative_skip_is_a_problem_not_a_surprise() {
    let tree = notes();
    let config = main_config(&tree.root(), &["a".into()]);
    let plan = Plan::new(&config);
    assert_eq!(plan.problems().len(), 1);
    assert_eq!(kept(&plan.crawl(&NEVER), &tree.root()).len(), 4);
}

#[test]
fn changes_for_says_gone_for_a_file_in_a_folder_now_skipped_and_nothing_for_a_new_one() {
    let tree = notes();
    let before = known(&crawl(&main_config(&tree.root(), &[])));
    let plan = Plan::new(&main_config(&tree.root(), &[tree.path("a")]));
    tree.write("a/new.md", "n");
    tree.write("b/new.md", "n");
    let paths = [
        tree.path("a/x.md"),
        tree.path("a/new.md"),
        tree.path("b/new.md"),
    ];
    let delta = plan
        .changes_for(
            &paths,
            |scope| {
                before
                    .iter()
                    .filter(|k| k.path.starts_with(scope))
                    .cloned()
                    .collect()
            },
            &NEVER,
        )
        .unwrap();
    assert_eq!(names(&delta.changes.gone, &tree.root()), set(&["a/x.md"]));
    assert_eq!(delta.changes.new.len(), 1);
    assert_eq!(kept(&delta.crawl, &tree.root()), set(&["b/new.md"]));
}

#[test]
fn relevance_says_a_file_in_a_skipped_folder_does_not_matter() {
    let tree = notes();
    let plan = Plan::new(&main_config(&tree.root(), &[tree.path("a")]));
    let relevance = plan.relevance();
    assert!(!relevance.relevant(&tree.path("a/x.md")));
    assert!(!relevance.relevant(&tree.path("a/deep/z.md")));
    assert!(relevance.relevant(&tree.path("b/y.md")));
}

#[test]
fn the_count_puts_a_skipped_folders_files_under_excluded_folder() {
    let tree = notes();
    let plan = Plan::new(&main_config(&tree.root(), &[tree.path("a")]));
    let report = plan.count(CountLimits::default(), &NEVER);
    let root = &report.roots[0];
    assert_eq!(root.kept, 2);
    assert_eq!(root.removed["excluded folder"].files, 2);
}

#[test]
fn explain_names_the_skipped_folder() {
    let tree = notes();
    let plan = Plan::new(&main_config(&tree.root(), &[tree.path("a")]));
    let why = plan.explain(&tree.path("a/deep/z.md")).unwrap();
    assert!(why.left_out);
    assert_eq!(why.because, Some(Because::Other("excluded folder")));
    assert!(!plan.explain(&tree.path("b/y.md")).unwrap().left_out);
}

#[test]
fn an_older_config_without_the_list_still_loads() {
    let config: Config = serde_json::from_str(r#"{"main": ["/notes"]}"#).unwrap();
    assert!(config.main_excluded.is_empty());
}

#[test]
fn the_list_survives_json() {
    let config = main_config(Path::new("/notes"), &[PathBuf::from("/notes/old")]);
    let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
    assert_eq!(back.main_excluded, [PathBuf::from("/notes/old")]);
}
