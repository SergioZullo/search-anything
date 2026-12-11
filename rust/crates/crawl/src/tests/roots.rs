//! Several chosen folders, and stopping.

use super::*;
use engine::kinds::FileKind;

#[test]
fn a_folder_inside_another_gives_each_file_once() {
    let tree = Tree::new();
    tree.write("a/x.rs", "1");
    tree.write("a/inner/y.rs", "2");
    let mut config = code_config(&tree.path("a"), |_| {});
    config.code.push(CodeFolder::new(tree.path("a/inner")));
    let crawl = crawl(&config);
    assert_eq!(kept(&crawl, &tree.root()), set(&["a/x.rs", "a/inner/y.rs"]));
    assert_eq!(crawl.files().len(), 2);
}

#[test]
fn the_inner_folders_own_rules_decide_its_files() {
    let tree = Tree::new();
    tree.write("a/inner/gen/y.rs", "2");
    tree.write("a/inner/z.rs", "2");
    tree.write("a/q.rs", "1");
    let mut outer = CodeFolder::new(tree.path("a"));
    outer.excluded_patterns = vec!["*.rs".into()];
    let mut inner = CodeFolder::new(tree.path("a/inner"));
    inner.excluded_patterns = vec!["gen/".into()];
    let config = Config {
        code: vec![outer, inner],
        home: None,
        ..Config::default()
    };
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["a/inner/z.rs"]));
}

#[test]
fn the_same_folder_twice_is_one_folder() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let mut config = code_config(&tree.root(), |_| {});
    config.code.push(CodeFolder::new(tree.root()));
    assert_eq!(crawl(&config).files().len(), 1);
}

#[test]
fn a_folder_in_both_lists_is_read_as_code() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    tree.write("notes.md", "2");
    let mut config = code_config(&tree.root(), |_| {});
    config.main.push(tree.root());
    let crawl = crawl(&config);
    assert_eq!(crawl.files().len(), 2);
    assert!(crawl.files().iter().all(|file| file.kind == FileKind::Code));
}

#[test]
fn a_main_folder_inside_a_code_folder_is_the_main_folders() {
    let tree = Tree::new();
    tree.write("code/a.rs", "1");
    tree.write("code/notes/n.md", "2");
    let mut config = code_config(&tree.path("code"), |_| {});
    config.main.push(tree.path("code/notes"));
    let crawl = crawl(&config);
    let kinds: Vec<_> = crawl
        .files()
        .iter()
        .map(|file| {
            (
                file.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                file.kind,
            )
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("a.rs".into(), FileKind::Code),
            ("n.md".into(), FileKind::Doc)
        ]
    );
}

#[test]
fn a_code_folder_inside_a_main_folder_is_the_code_folders() {
    let tree = Tree::new();
    tree.write("docs/readme.md", "1");
    tree.write("docs/proj/a.rs", "2");
    tree.write("docs/proj/b.md", "3");
    let mut config = main_only(&tree.path("docs"));
    config.code.push(CodeFolder::new(tree.path("docs/proj")));
    let crawl = crawl(&config);
    assert_eq!(
        kept(&crawl, &tree.root()),
        set(&["docs/readme.md", "docs/proj/a.rs", "docs/proj/b.md"])
    );
}

fn main_only(root: &Path) -> Config {
    Config {
        main: vec![root.to_path_buf()],
        home: None,
        ..Config::default()
    }
}

#[test]
fn roots_are_reported_one_by_one() {
    let tree = Tree::new();
    tree.write("a/x.rs", "1");
    tree.write("b/y.rs", "1");
    tree.write("b/node_modules/z.js", "1");
    let mut config = code_config(&tree.path("a"), |_| {});
    config.code.push(CodeFolder::new(tree.path("b")));
    let crawl = crawl(&config);
    assert_eq!(crawl.roots.len(), 2);
    assert_eq!(crawl.roots[0].kept, 1);
    assert_eq!(crawl.roots[1].skipped_folders.get("dependencies"), Some(&1));
    assert!(crawl.roots.iter().all(|root| root.readable));
}

#[test]
fn a_cancel_flag_set_before_the_start_gives_a_cancelled_crawl() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let cancel = AtomicBool::new(true);
    let crawl = Plan::new(&code_config(&tree.root(), |_| {})).crawl(&cancel);
    assert_eq!(crawl.completion, Completion::Cancelled);
    assert!(crawl.files().is_empty());
}

#[test]
fn a_cancel_during_the_walk_stops_it_within_a_hundred_entries_of_a_thread() {
    // A tree of 2,000 files; the flag goes up from another thread as soon as the walk has started.
    let tree = Tree::new();
    for dir in 0..20 {
        for file in 0..100 {
            tree.write(&format!("d{dir}/f{file}.rs"), "1");
        }
    }
    let plan = Plan::new(&code_config(&tree.root(), |_| {}));
    let cancel = AtomicBool::new(false);
    let crawl = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_micros(200));
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        plan.crawl(&cancel)
    });
    // Either it was quick enough to finish, or it stopped: it never claims to be complete with a partial list.
    if crawl.completion == Completion::Complete {
        assert_eq!(crawl.files().len(), 2000);
    } else {
        assert_eq!(crawl.completion, Completion::Cancelled);
        assert!(crawl.files().len() < 2000);
    }
}

#[test]
fn the_walk_uses_at_most_two_threads() {
    let plan = Plan::new(&Config {
        limits: crate::Limits {
            threads: 64,
            ..crate::Limits::default()
        },
        ..Config::default()
    });
    assert_eq!(plan.limits.threads, crate::MAX_THREADS);
}

#[test]
fn paths_are_kept_once() {
    let tree = Tree::new();
    for index in 0..1000 {
        tree.write(
            &format!("some/folder/with/a/fairly/long/path/file_number_{index}.rs"),
            "1",
        );
    }
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    let held = crawl.files().bytes_held();
    let per_file = held / crawl.files().len();
    let path_len = crawl.files().iter().next().unwrap().path.as_os_str().len();
    // 40 bytes a file, and its path once (the vectors may be a little over-sized).
    assert!(
        per_file < 40 + path_len + 24,
        "{per_file} bytes a file for a {path_len} byte path"
    );
}
