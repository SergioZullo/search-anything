//! `compare`: new, changed, gone, moved, unchanged.

use super::*;
use crate::{Incomplete, compare};

fn kn(path: &Path, size: u64, mtime_ns: i64, device: u64, inode: u64) -> Known {
    Known {
        path: path.to_path_buf(),
        size,
        mtime_ns,
        device,
        inode,
    }
}

fn run(tree: &Tree) -> Crawl {
    crawl(&code_config(&tree.root(), |_| {}))
}

#[test]
fn a_first_crawl_is_all_new() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    tree.write("b.rs", "2");
    let crawl = run(&tree);
    let changes = compare(Vec::new(), &crawl).unwrap();
    assert_eq!(changes.new.len(), 2);
    assert_eq!(changes.unchanged, 0);
    assert!(changes.gone.is_empty() && changes.changed.is_empty() && changes.moved.is_empty());
}

#[test]
fn nothing_changed_is_all_unchanged() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let first = run(&tree);
    let changes = compare(known(&first), &run(&tree)).unwrap();
    assert_eq!(changes.unchanged, 1);
    assert!(changes.new.is_empty() && changes.changed.is_empty() && changes.gone.is_empty());
}

#[test]
fn a_new_size_is_a_change() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let before = known(&run(&tree));
    tree.write("a.rs", "longer");
    let changes = compare(before, &run(&tree)).unwrap();
    assert_eq!((changes.changed.len(), changes.unchanged), (1, 0));
}

#[test]
fn a_time_less_than_a_millisecond_apart_on_the_same_file_is_not_a_change() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let now = run(&tree);
    for shift in [-999_999i64, -1, 1, 999_999] {
        let mut before = known(&now);
        before[0].mtime_ns += shift;
        let changes = compare(before, &now).unwrap();
        assert_eq!(
            (changes.unchanged, changes.changed.len()),
            (1, 0),
            "{shift}"
        );
    }
}

#[test]
fn a_millisecond_or_more_is_a_change() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let now = run(&tree);
    for shift in [-1_000_000i64, 1_000_000, 5_000_000_000] {
        let mut before = known(&now);
        before[0].mtime_ns += shift;
        assert_eq!(compare(before, &now).unwrap().changed.len(), 1, "{shift}");
    }
}

#[test]
fn a_small_time_difference_with_another_inode_is_a_change() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let now = run(&tree);
    let mut before = known(&now);
    before[0].mtime_ns += 1;
    before[0].inode += 1;
    assert_eq!(compare(before, &now).unwrap().changed.len(), 1);
}

#[test]
fn a_file_that_went_is_gone() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    tree.write("b.rs", "2");
    let before = known(&run(&tree));
    std::fs::remove_file(tree.path("b.rs")).unwrap();
    let changes = compare(before, &run(&tree)).unwrap();
    assert_eq!(names(&changes.gone, &tree.root()), set(&["b.rs"]));
    assert_eq!(changes.unchanged, 1);
}

#[test]
fn a_file_that_is_now_left_out_is_gone() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    tree.write("vendor/b.rs", "2");
    let before = known(&crawl(&code_config(&tree.root(), |folder| {
        folder.presets = Presets::none()
    })));
    assert_eq!(before.len(), 2);
    let changes = compare(before, &run(&tree)).unwrap();
    assert_eq!(names(&changes.gone, &tree.root()), set(&["vendor/b.rs"]));
}

#[test]
fn a_renamed_file_is_moved_not_new_and_gone() {
    let tree = Tree::new();
    tree.write("old/a.rs", "same");
    tree.write("keep.rs", "k");
    let before = known(&run(&tree));
    std::fs::create_dir_all(tree.path("new")).unwrap();
    std::fs::rename(tree.path("old/a.rs"), tree.path("new/b.rs")).unwrap();
    let now = run(&tree);
    let changes = compare(before, &now).unwrap();
    assert_eq!(changes.moved.len(), 1);
    assert_eq!(changes.moved[0].from, tree.path("old/a.rs"));
    assert_eq!(
        now.file(changes.moved[0].to).unwrap().path,
        tree.path("new/b.rs")
    );
    assert!(changes.new.is_empty());
    assert!(changes.gone.is_empty());
}

#[test]
fn a_moved_file_that_was_also_edited_is_new_and_gone() {
    let tree = Tree::new();
    tree.write("a.rs", "same");
    let before = known(&run(&tree));
    std::fs::rename(tree.path("a.rs"), tree.path("b.rs")).unwrap();
    tree.write("b.rs", "different now");
    let changes = compare(before, &run(&tree)).unwrap();
    assert!(changes.moved.is_empty());
    assert_eq!(changes.new.len(), 1);
    assert_eq!(changes.gone.len(), 1);
}

#[test]
fn a_hard_link_is_new_not_a_move() {
    let tree = Tree::new();
    tree.write("a.rs", "same");
    let before = known(&run(&tree));
    std::fs::hard_link(tree.path("a.rs"), tree.path("link.rs")).unwrap();
    let changes = compare(before, &run(&tree)).unwrap();
    assert!(changes.moved.is_empty());
    assert_eq!(changes.new.len(), 1);
    assert!(changes.gone.is_empty());
}

#[test]
fn two_moved_files_with_the_same_look_each_find_their_own() {
    let tree = Tree::new();
    tree.write("a/x.rs", "same");
    tree.write("a/y.rs", "same");
    let before = known(&run(&tree));
    std::fs::rename(tree.path("a"), tree.path("b")).unwrap();
    let changes = compare(before, &run(&tree)).unwrap();
    assert_eq!(changes.moved.len(), 2);
    assert!(changes.new.is_empty() && changes.gone.is_empty());
}

#[test]
fn a_cancelled_crawl_gives_no_change_set() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let before = known(&run(&tree));
    let cancel = AtomicBool::new(true);
    let crawl = Plan::new(&code_config(&tree.root(), |_| {})).crawl(&cancel);
    assert_eq!(crawl.completion, Completion::Cancelled);
    assert_eq!(
        compare(before, &crawl).unwrap_err(),
        Incomplete(Completion::Cancelled)
    );
}

#[test]
fn a_crawl_cut_off_at_the_limit_gives_no_change_set() {
    let tree = Tree::new();
    for index in 0..5 {
        tree.write(&format!("f{index}.rs"), "1");
    }
    let mut config = code_config(&tree.root(), |_| {});
    config.limits.max_files = 3;
    let crawl = crawl(&config);
    assert_eq!(crawl.completion, Completion::TooMany);
    assert_eq!(crawl.files().len(), 3);
    assert!(compare(Vec::new(), &crawl).is_err());
}

#[test]
fn a_file_with_a_different_kind_of_path_is_found_by_its_exact_path() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let crawl = run(&tree);
    let device = crawl.files().iter().next().unwrap().device;
    let other = vec![kn(&tree.path("a.rs.bak"), 1, 1, device, 1)];
    let changes = compare(other, &crawl).unwrap();
    assert_eq!(changes.gone.len(), 1);
    assert_eq!(changes.new.len(), 1);
}
