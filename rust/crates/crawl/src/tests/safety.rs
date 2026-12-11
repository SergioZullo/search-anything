//! A place that can't be read must never make its files gone. The most important property of the crate.

use super::*;
use crate::{Why, compare};
use std::os::unix::fs::PermissionsExt;

/// Puts a folder's permissions back when the test ends, so the scratch folder can be removed.
struct Restore(PathBuf);

impl Drop for Restore {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

#[test]
fn a_folder_that_cannot_be_read_keeps_its_files() {
    let tree = Tree::new();
    tree.write("open/a.rs", "1");
    tree.write("locked/b.rs", "2");
    tree.write("locked/deep/c.rs", "3");
    let before = known(&crawl(&code_config(&tree.root(), |_| {})));
    assert_eq!(before.len(), 3);

    let _restore = Restore(tree.path("locked"));
    std::fs::set_permissions(tree.path("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(tree.path("locked")).is_ok() {
        return; // Running as a user who can read anything (root).
    }
    let now = crawl(&code_config(&tree.root(), |_| {}));
    assert!(now.is_complete());
    assert_eq!(now.unavailable.len(), 1);
    assert_eq!(now.unavailable[0].path, tree.path("locked"));
    assert_eq!(kept(&now, &tree.root()), set(&["open/a.rs"]));

    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty(), "{:?}", changes.gone);
    assert_eq!(changes.kept_unavailable, 2);
    assert_eq!(changes.unchanged, 1);
}

#[test]
fn a_root_that_is_missing_keeps_its_files() {
    let tree = Tree::new();
    let root = tree.dir("disk");
    tree.write("disk/a.rs", "1");
    tree.write("disk/b.rs", "2");
    let before = known(&crawl(&code_config(&root, |_| {})));
    std::fs::remove_dir_all(&root).unwrap();
    let now = crawl(&code_config(&root, |_| {}));
    assert_eq!(
        now.unavailable,
        vec![crate::Unavailable {
            path: root.clone(),
            why: Why::Missing
        }]
    );
    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty());
    assert_eq!(changes.kept_unavailable, 2);
}

#[test]
fn a_root_that_became_a_file_keeps_its_files() {
    let tree = Tree::new();
    let root = tree.dir("disk");
    tree.write("disk/a.rs", "1");
    let before = known(&crawl(&code_config(&root, |_| {})));
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::write(&root, "not a folder").unwrap();
    let now = crawl(&code_config(&root, |_| {}));
    assert_eq!(now.unavailable[0].why, Why::NotAFolder);
    assert!(compare(before, &now).unwrap().gone.is_empty());
}

#[test]
fn an_unmounted_disk_that_leaves_an_empty_folder_keeps_its_files() {
    // The mount point stays behind as an empty folder: it can be read, and holds nothing. What was known there lived on
    // another device, one that is not in the crawl at all.
    let tree = Tree::new();
    let root = tree.dir("Volumes/Disk");
    let now = crawl(&code_config(&root, |_| {}));
    assert!(now.is_complete());
    let here = std::fs::metadata(&root)
        .map(|m| crate::fsinfo::stat_of(&m).device)
        .unwrap();
    let before = vec![Known {
        path: root.join("a.rs"),
        size: 1,
        mtime_ns: 1,
        device: here.wrapping_add(7), // the disk's own device number
        inode: 5,
    }];
    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty());
    assert_eq!(changes.kept_unavailable, 1);
}

#[test]
fn a_file_really_deleted_on_a_device_that_is_there_is_gone() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let now = crawl(&code_config(&tree.root(), |_| {}));
    let device = now.files().iter().next().unwrap().device;
    let before = vec![Known {
        path: tree.path("deleted.rs"),
        size: 1,
        mtime_ns: 1,
        device,
        inode: 99,
    }];
    assert_eq!(compare(before, &now).unwrap().gone.len(), 1);
}

#[test]
fn a_cancelled_crawl_never_says_gone() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let before = known(&crawl(&code_config(&tree.root(), |_| {})));
    let cancel = AtomicBool::new(true);
    let now = Plan::new(&code_config(&tree.root(), |_| {})).crawl(&cancel);
    assert!(compare(before, &now).is_err());
}

#[test]
fn changes_for_a_path_in_an_unreadable_folder_keeps_what_is_known() {
    let tree = Tree::new();
    tree.write("locked/b.rs", "2");
    let plan = Plan::new(&code_config(&tree.root(), |_| {}));
    let before = known(&plan.crawl(&NEVER));
    let _restore = Restore(tree.path("locked"));
    std::fs::set_permissions(tree.path("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(tree.path("locked")).is_ok() {
        return;
    }
    let delta = plan
        .changes_for(&[tree.path("locked")], |_| before.clone(), &NEVER)
        .unwrap();
    assert!(delta.changes.gone.is_empty());
    assert_eq!(delta.crawl.unavailable.len(), 1);
}

#[test]
fn changes_for_a_path_in_a_missing_root_keeps_what_is_known() {
    let tree = Tree::new();
    let root = tree.dir("disk");
    tree.write("disk/a.rs", "1");
    let plan = Plan::new(&code_config(&root, |_| {}));
    let before = known(&plan.crawl(&NEVER));
    std::fs::remove_dir_all(&root).unwrap();
    let delta = plan
        .changes_for(&[root.join("a.rs")], |_| before.clone(), &NEVER)
        .unwrap();
    assert!(delta.changes.gone.is_empty());
    assert_eq!(delta.crawl.unavailable[0].why, Why::Missing);
}

#[test]
fn a_file_that_cannot_be_looked_at_is_unavailable_not_gone() {
    // The folder lists but does not let anyone look inside: no `x` permission. The names are there, lstat says no.
    let tree = Tree::new();
    tree.write("d/a.rs", "1");
    let before = known(&crawl(&code_config(&tree.root(), |_| {})));
    let _restore = Restore(tree.path("d"));
    std::fs::set_permissions(tree.path("d"), std::fs::Permissions::from_mode(0o444)).unwrap();
    if std::fs::symlink_metadata(tree.path("d/a.rs")).is_ok() {
        return; // Root, or a disk that doesn't check.
    }
    let now = crawl(&code_config(&tree.root(), |_| {}));
    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty(), "{:?}", changes.gone);
    assert_eq!(changes.kept_unavailable, 1);
}
