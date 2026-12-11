//! The audit's findings: bundles and .NET folders, limits that must not lose files, lists that were too coarse.

use super::*;
use crate::{CodeFolder, Why, check_lines, compare};
use std::os::unix::fs::PermissionsExt;

fn kept_by_default(files: &[&str]) -> BTreeSet<String> {
    let tree = Tree::new();
    for file in files {
        tree.write(file, "x = 1\n");
    }
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_complete(&crawl);
    kept(&crawl, &tree.root())
}

fn kn(path: &Path, size: u64, mtime_ns: i64) -> Known {
    use std::os::unix::fs::MetadataExt;
    // The device of the nearest folder that is there: the file itself may be one that is gone.
    let device = path
        .ancestors()
        .find_map(|place| std::fs::metadata(place).ok())
        .map_or(1, |metadata| metadata.dev());
    Known {
        path: path.to_path_buf(),
        size,
        mtime_ns,
        device,
        inode: 1,
    }
}

// ---- C6: bundles -------------------------------------------------------------------------------------------------

#[test]
fn dotnet_project_folders_with_a_bundle_like_extension_are_read_in_code_folders() {
    let files = [
        "Acme.App/a.cs",
        "Acme.Plugin/b.cs",
        "Acme.Framework/c.cs",
        "X.Bundle/d.cs",
        "Acme.Xpc/e.cs",
    ];
    assert_eq!(kept_by_default(&files), set(&files));
}

#[test]
fn a_folder_that_looks_like_a_bundle_inside_is_left_out() {
    let kept = kept_by_default(&[
        "Real.app/Contents/Info.plist",
        "Real.app/Contents/x.swift",
        "Fw.framework/Versions/A/y.swift",
        "Plug.bundle/Info.plist",
        "Plug.bundle/z.swift",
        "src/ok.swift",
    ]);
    assert_eq!(kept, set(&["src/ok.swift"]));
}

#[test]
fn names_that_cannot_be_a_dotnet_project_stay_bundles_by_extension() {
    let kept = kept_by_default(&[
        "Foo.xcodeproj/p.swift",
        "Foo.xcworkspace/q.swift",
        "Foo.xcarchive/r.swift",
        "Foo.dSYM/s.swift",
        "Foo.photoslibrary/t.swift",
        "src/ok.swift",
    ]);
    assert_eq!(kept, set(&["src/ok.swift"]));
}

#[test]
fn main_folders_still_leave_out_every_package_extension() {
    let tree = Tree::new();
    for file in ["Acme.App/a.md", "notes/b.md"] {
        tree.write(file, "x\n");
    }
    let config = Config {
        main: vec![tree.root()],
        home: None,
        ..Config::default()
    };
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["notes/b.md"]));
}

// ---- C6: .NET folders ------------------------------------------------------------------------------------------

#[test]
fn bin_beside_a_project_file_that_holds_only_scripts_stays() {
    let files = ["App.csproj", "bin/run.sh", "bin/deploy.py", "src/a.cs"];
    assert_eq!(
        kept_by_default(&files),
        set(&["bin/run.sh", "bin/deploy.py", "src/a.cs"])
    );
}

#[test]
fn bin_beside_a_project_file_that_holds_build_output_goes() {
    let kept = kept_by_default(&["App.csproj", "bin/Debug/net8.0/gen.cs", "src/a.cs"]);
    assert_eq!(kept, set(&["src/a.cs"]));
    let kept = kept_by_default(&["App.csproj", "bin/App.dll", "bin/tool.py", "src/a.cs"]);
    assert_eq!(kept, set(&["src/a.cs"]));
    let kept = kept_by_default(&["App.csproj", "bin/release/gen.cs", "src/a.cs"]);
    assert_eq!(kept, set(&["src/a.cs"]));
}

#[test]
fn packages_of_a_javascript_monorepo_stay_beside_a_solution() {
    let files = [
        "x.sln",
        "packages/ui/index.ts",
        "packages/core/a.ts",
        "a.cs",
    ];
    assert_eq!(kept_by_default(&files), set(&files[1..]));
}

#[test]
fn a_nuget_packages_folder_goes() {
    for files in [
        vec![
            "x.sln",
            "packages/repositories.config",
            "packages/Foo/a.cs",
            "b.cs",
        ],
        vec!["x.sln", "packages/Newtonsoft.Json.13.0.1/lib/a.cs", "b.cs"],
        vec![
            "x.sln",
            "packages/Foo/Foo.1.0.0.nupkg",
            "packages/Foo/a.cs",
            "b.cs",
        ],
    ] {
        assert_eq!(kept_by_default(&files), set(&["b.cs"]), "{files:?}");
    }
}

// ---- C6: versioned file names ----------------------------------------------------------------------------------

#[test]
fn a_versioned_name_is_a_library_only_when_the_version_ends_it_or_a_known_library_starts_it() {
    let kept = kept_by_default(&[
        "js/lesson-1.2-intro.js",
        "js/report-v1.2.js",
        "css/layout-2.x.css",
        "js/my-1.2-thing.css",
    ]);
    assert_eq!(
        kept,
        set(&[
            "js/lesson-1.2-intro.js",
            "js/report-v1.2.js",
            "css/layout-2.x.css",
            "js/my-1.2-thing.css"
        ])
    );
    let hidden = [
        "js/name-1.2.3.js",
        "js/name-1.2.3.min.js",
        "css/site-2.0.css",
        "js/jquery-ui-1.12.1.custom.js",
        "js/lodash-4.17.21.js",
    ];
    for file in hidden {
        assert!(kept_by_default(&[file]).is_empty(), "{file}");
    }
    assert_eq!(
        kept_by_default(&["js/lesson-1.2-intro.js"]),
        set(&["js/lesson-1.2-intro.js"])
    );
}

// ---- C1: too many unreadable places ----------------------------------------------------------------------------

struct Restore(PathBuf);
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

#[test]
fn more_unreadable_places_than_can_be_listed_make_the_whole_folder_unavailable() {
    let tree = Tree::new();
    tree.write("quiet/a.rs", "1");
    let before = known(&crawl(&code_config(&tree.root(), |_| {})));
    assert_eq!(before.len(), 1);
    let mut locked = Vec::new();
    for index in 0..10_100 {
        let dir = tree.dir(&format!("locked/d{index}"));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        locked.push(Restore(dir));
    }
    if std::fs::read_dir(&locked[0].0).is_ok() {
        return; // Running as a user who can read anything.
    }
    // The known file's folder is read, and its file is gone from it (it is deleted below).
    std::fs::remove_file(tree.path("quiet/a.rs")).unwrap();
    let now = crawl(&code_config(&tree.root(), |_| {}));
    assert!(now.is_complete());
    assert!(
        now.is_unavailable(&tree.path("quiet/a.rs")),
        "{}",
        now.unavailable.len()
    );
    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty(), "{:?}", changes.gone);
    assert_eq!(changes.kept_unavailable, 1);
}

#[test]
fn a_thread_that_meets_more_unreadable_places_than_it_may_list_says_so() {
    let mut one = crate::walk::Tally::default();
    for index in 0..10_001 {
        one.note_unavailable(crate::Unavailable {
            path: PathBuf::from(format!("/r/d{index}")),
            why: Why::Unreadable,
        });
    }
    let mut all = crate::walk::Tally::default();
    all.merge_for_test(one, Path::new("/r"));
    assert_eq!(all.unavailable.len(), 1);
    assert_eq!(all.unavailable[0].path, Path::new("/r"));
}

// ---- C2: files in the cloud ------------------------------------------------------------------------------------

#[test]
fn a_file_in_the_cloud_is_a_skip_that_remembers_what_it_was() {
    let plan = Plan::new(&code_config(Path::new("/code"), |_| {}));
    let run = crate::plan::RootRun::new(&plan, &plan.roots[0]);
    let stat = crate::fsinfo::Stat {
        entry: crate::fsinfo::Entry::Regular,
        size: 10,
        mtime_ns: 5,
        device: 1,
        inode: 2,
        dataless: true,
    };
    assert!(matches!(
        run.judge_stat(stat, "a.rs"),
        crate::plan::FileVerdict::InCloud(_)
    ));
}

#[test]
fn a_known_file_in_the_cloud_with_the_same_size_and_time_is_kept() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let mut now = crawl(&code_config(&tree.root(), |_| {}));
    let mut before = known(&now);
    let path = tree.path("evicted.rs");
    before.push(kn(&path, 10, 77));
    now.in_cloud.push(crate::walk::InCloud {
        path: path.clone(),
        size: 10,
        mtime_ns: 77,
    });
    let changes = compare(before.clone(), &now).unwrap();
    assert!(changes.gone.is_empty());
    assert_eq!(changes.kept_in_cloud, 1);
    // Another size or time: it changed in the cloud, so it is not the file the index has.
    now.in_cloud[0].mtime_ns = 78;
    let changes = compare(before, &now).unwrap();
    assert_eq!(names(&changes.gone, &tree.root()), set(&["evicted.rs"]));
}

// ---- C3: a root that suddenly lists nothing --------------------------------------------------------------------

fn known_files(root: &Path, count: usize) -> Vec<Known> {
    (0..count)
        .map(|index| kn(&root.join(format!("old/f{index}.rs")), 1, 1))
        .collect()
}

#[test]
fn most_of_a_roots_files_gone_at_once_is_suspicious_not_gone() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let now = crawl(&code_config(&tree.root(), |_| {}));
    let mut before = known_files(&tree.root(), 100);
    before.extend(known(&now));
    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty());
    assert_eq!(changes.suspicious.len(), 1);
    assert_eq!(changes.suspicious[0].root, tree.root());
    assert_eq!(changes.suspicious[0].files.len(), 100);
    assert_eq!(changes.suspicious[0].known, 101);
    let mut changes = changes;
    changes.confirm_suspicious();
    assert_eq!(changes.gone.len(), 100);
    assert!(changes.suspicious.is_empty());
}

#[test]
fn a_few_files_gone_is_gone() {
    let tree = Tree::new();
    tree.write("a.rs", "1");
    let now = crawl(&code_config(&tree.root(), |_| {}));
    let mut before = known_files(&tree.root(), 30); // Under 50 known in all.
    before.extend(known(&now));
    let changes = compare(before, &now).unwrap();
    assert_eq!(changes.gone.len(), 30);
    assert!(changes.suspicious.is_empty());
}

#[test]
fn a_root_with_known_files_and_none_now_is_suspicious_however_few() {
    let tree = Tree::new();
    tree.dir("empty");
    let now = crawl(&code_config(&tree.path("empty"), |_| {}));
    let before: Vec<Known> = (0..3)
        .map(|index| kn(&tree.path(format!("empty/f{index}.rs").as_str()), 1, 1))
        .collect();
    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty());
    assert_eq!(changes.suspicious[0].files.len(), 3);
}

#[test]
fn one_suspicious_root_does_not_hold_back_another() {
    let tree = Tree::new();
    tree.write("a/x.rs", "1");
    tree.write("b/y.rs", "1");
    let mut a = CodeFolder::new(tree.path("a"));
    a.presets = Presets::none();
    let b = CodeFolder::new(tree.path("b"));
    let config = Config {
        code: vec![a, b],
        home: None,
        ..Config::default()
    };
    let now = crawl(&config);
    let mut before = known(&now);
    before.extend((0..100).map(|i| kn(&tree.path(format!("a/old{i}.rs").as_str()), 1, 1)));
    before.push(kn(&tree.path("b/old.rs"), 1, 1));
    let changes = compare(before, &now).unwrap();
    assert_eq!(changes.suspicious.len(), 1);
    assert_eq!(changes.suspicious[0].root, tree.path("a"));
    assert_eq!(names(&changes.gone, &tree.root()), set(&["b/old.rs"]));
}

#[test]
fn the_watcher_is_not_slowed_by_it() {
    let tree = Tree::new();
    tree.write("keep.rs", "1");
    let plan = Plan::new(&code_config(&tree.root(), |_| {}));
    let before = known_files(&tree.root(), 100);
    let delta = plan
        .changes_for(
            &[tree.path("old")],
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
    assert_eq!(delta.changes.gone.len(), 100);
    assert!(delta.changes.suspicious.is_empty());
}

// ---- C4: a main folder is cut while it is collected ------------------------------------------------------------

#[test]
fn a_main_folder_stops_collecting_at_the_limit() {
    let tree = Tree::new();
    for index in 0..3000 {
        tree.write(&format!("d{}/n{index}.md", index % 30), "x\n");
    }
    let config = Config {
        main: vec![tree.root()],
        limits: crate::Limits {
            max_files: 10,
            ..crate::Limits::default()
        },
        home: None,
        ..Config::default()
    };
    let crawl = crawl(&config);
    assert_eq!(crawl.completion, crate::Completion::TooMany);
    assert!(crawl.entries_checked < 1500, "{}", crawl.entries_checked);
}

// ---- C5: below the depth limit ---------------------------------------------------------------------------------

#[test]
fn what_is_below_the_depth_limit_is_unavailable_not_nothing() {
    let tree = Tree::new();
    let deep = "d/".repeat(crate::MAX_DEPTH + 2);
    let file = format!("{deep}bottom.rs");
    tree.write(&file, "1");
    tree.write("top.rs", "1");
    let before = vec![kn(&tree.path(&file), 1, 1)];
    let now = crawl(&code_config(&tree.root(), |_| {}));
    assert!(now.is_complete());
    assert!(
        now.unavailable
            .iter()
            .any(|place| place.why == Why::TooDeep),
        "{:?}",
        now.unavailable.len()
    );
    let changes = compare(before, &now).unwrap();
    assert!(changes.gone.is_empty());
    assert_eq!(changes.kept_unavailable, 1);
}

// ---- Git details -----------------------------------------------------------------------------------------------

#[test]
fn a_byte_order_mark_does_not_hide_the_first_line_of_a_gitignore() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "\u{feff}x.cs\ny.cs\n");
    for file in ["x.cs", "y.cs", "z.cs"] {
        tree.write(file, "1");
    }
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["z.cs"]));
}

#[test]
fn a_broken_pattern_matches_nothing_as_in_git() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "[a.rs\n");
    for file in ["[a.rs", "a.rs", "b.rs"] {
        tree.write(file, "1");
    }
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["[a.rs", "a.rs", "b.rs"]));
}

#[test]
fn a_pattern_with_an_unclosed_bracket_is_named_and_matches_nothing() {
    let problems = check_lines(&strings(&["[a.rs", "a[]", "[]a]", "x\\[", "[[:alpha:]]"]));
    assert_eq!(
        problems.iter().map(|p| p.line).collect::<Vec<_>>(),
        vec![1, 2],
        "{problems:?}"
    );
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}
