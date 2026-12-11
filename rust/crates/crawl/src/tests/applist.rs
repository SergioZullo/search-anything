//! The app-wide ignore list (`Config::excluded_patterns`), its checks and its explanations.

use super::*;
use crate::{
    Because, CountLimits, LineProblemKind, MAX_LINES, Preset, Problem, RuleList, check_lines,
    compare,
};
use std::time::Instant;

/// A config with one code folder (presets as given by `adjust`) and the app-wide `lines`.
fn code_with(root: &Path, lines: &[&str], adjust: impl FnOnce(&mut CodeFolder)) -> Config {
    let mut config = code_config(root, adjust);
    config.excluded_patterns = lines.iter().map(|line| (*line).to_owned()).collect();
    config
}

/// What a code folder keeps with the app-wide `lines` and no presets.
fn kept_code(files: &[&str], lines: &[&str]) -> BTreeSet<String> {
    let tree = Tree::new();
    for file in files {
        tree.write(file, "x = 1\n");
    }
    let crawl = crawl(&code_with(&tree.root(), lines, |folder| {
        folder.presets = Presets::none();
    }));
    assert_complete(&crawl);
    kept(&crawl, &tree.root())
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn a_folder_name_in_the_list_leaves_the_folder_out() {
    let kept = kept_code(
        &["node_modules/a.js", "src/a.js", "src/node_modules/b.js"],
        &["node_modules/"],
    );
    assert_eq!(kept, set(&["src/a.js"]));
}

#[test]
fn a_folder_pattern_with_two_stars_leaves_out_every_folder_of_that_name() {
    let kept = kept_code(
        &["bin/a.cs", "x/bin/b.cs", "x/y/bin/z/c.cs", "x/d.cs"],
        &["**/bin/"],
    );
    assert_eq!(kept, set(&["x/d.cs"]));
}

#[test]
fn a_file_pattern_leaves_out_matching_files_at_any_depth() {
    let kept = kept_code(
        &["A.Designer.cs", "x/y/B.Designer.cs", "C.cs"],
        &["*.Designer.cs"],
    );
    assert_eq!(kept, set(&["C.cs"]));
}

#[test]
fn an_anchored_pattern_is_relative_to_each_chosen_folder() {
    let tree = Tree::new();
    for file in [
        "a/docs/x.md",
        "a/sub/docs/y.md",
        "a/docs/deep/w.md",
        "b/docs/z.md",
        "b/other/v.md",
    ] {
        tree.write(file, "x\n");
    }
    let config = Config {
        main: vec![tree.path("a"), tree.path("b")],
        excluded_patterns: strings(&["/docs/*.md"]),
        home: None,
        ..Config::default()
    };
    let crawl = crawl(&config);
    assert_eq!(
        kept(&crawl, &tree.root()),
        set(&["a/sub/docs/y.md", "a/docs/deep/w.md", "b/other/v.md"])
    );
}

#[test]
fn it_applies_to_main_folders_and_everything_below() {
    let tree = Tree::new();
    for file in [
        "drafts/a.md",
        "drafts/x/y/b.md",
        "notes/c.md",
        "notes/d.tmp.md",
    ] {
        tree.write(file, "x\n");
    }
    let config = Config {
        main: vec![tree.root()],
        excluded_patterns: strings(&["drafts/", "*.tmp.md"]),
        home: None,
        ..Config::default()
    };
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["notes/c.md"]));
}

#[test]
fn a_bang_line_brings_back_a_folder_the_line_before_it_left_out_the_contents_of() {
    let kept = kept_code(
        &["tmp/a.cs", "tmp/keep/b.cs", "tmp/keep/deep/c.cs", "d.cs"],
        &["tmp/*", "!tmp/keep/"],
    );
    assert_eq!(kept, set(&["tmp/keep/b.cs", "tmp/keep/deep/c.cs", "d.cs"]));
}

#[test]
fn a_bare_bang_name_brings_back_a_file_everywhere() {
    let kept = kept_code(
        &["a.gen.cs", "x/keep/b.gen.cs", "x/c.gen.cs"],
        &["*.gen.cs", "!keep/"],
    );
    // `keep/` only names a folder: files directly in it stay left out by `*.gen.cs`.
    assert_eq!(kept, BTreeSet::new());
    let kept = kept_code(
        &["a.gen.cs", "x/keep.gen.cs", "x/c.gen.cs"],
        &["*.gen.cs", "!keep.gen.cs"],
    );
    assert_eq!(kept, set(&["x/keep.gen.cs"]));
}

#[test]
fn nothing_comes_back_below_a_folder_that_is_left_out() {
    let kept = kept_code(
        &["vend/a.cs", "vend/keep/b.cs", "z.cs"],
        &["vend/", "!vend/keep/"],
    );
    assert_eq!(kept, set(&["z.cs"]));
}

#[test]
fn a_pattern_with_two_stars_after_a_folder_leaves_out_all_below_it() {
    let kept = kept_code(
        &["build/a.cs", "build/sub/deep/b.cs", "src/build.cs", "c.cs"],
        &["build/**"],
    );
    assert_eq!(kept, set(&["src/build.cs", "c.cs"]));
}

#[test]
fn a_folder_several_levels_down_is_found() {
    let kept = kept_code(
        &[
            "a/b/c/d/e/x.tmp.cs",
            "a/b/c/d/e/keep.cs",
            "a/b/c/gen/z.cs",
            "a/b/c/y.cs",
        ],
        &["*.tmp.cs", "**/gen/"],
    );
    assert_eq!(kept, set(&["a/b/c/d/e/keep.cs", "a/b/c/y.cs"]));
}

#[test]
fn comments_blank_lines_crlf_and_trailing_spaces_of_pasted_text_are_read_as_git_reads_them() {
    // One entry holds a whole pasted text with Windows line ends; another has a trailing space after a name.
    let lines = [
        "# generated things\r\n\r\n*.gen.cs  \r\nlib/\r\n   \r\n",
        "tools/ ",
        "# not a pattern: *.cs",
    ];
    let kept = kept_code(
        &["a.gen.cs", "lib/b.cs", "tools/t.cs", "c.cs", "d.py"],
        &lines,
    );
    assert_eq!(kept, set(&["c.cs", "d.py"]));
}

#[test]
fn a_list_of_a_thousand_lines_works_and_is_quick() {
    let tree = Tree::new();
    for file in [
        "d0/z.cs",
        "d500/a.cs",
        "d999/b.cs",
        "keep/c.cs",
        "x.zz7.cs",
        "x.zz600.cs",
        "y.cs",
    ] {
        tree.write(file, "x\n");
    }
    let mut lines: Vec<String> = (0..500).map(|i| format!("d{i}/")).collect();
    lines.extend((500..1000).map(|i| format!("*.zz{i}.cs")));
    lines.push("d999/".into());
    lines.push("!d999/".into());
    let mut config = code_config(&tree.root(), |folder| folder.presets = Presets::none());
    config.excluded_patterns = lines;
    let start = Instant::now();
    let crawl = crawl(&config);
    let took = start.elapsed();
    // `d0/` and `*.zz600.cs` are in the list; `d500/` and `*.zz7.cs` are not; `d999/` is left out and brought back.
    assert_eq!(
        kept(&crawl, &tree.root()),
        set(&["d500/a.cs", "d999/b.cs", "keep/c.cs", "x.zz7.cs", "y.cs"])
    );
    assert!(took.as_secs() < 5, "{took:?}");
}

#[test]
fn the_folders_own_list_comes_after_the_app_list_and_has_the_last_word() {
    let tree = Tree::new();
    for file in ["a.gen.cs", "keep.gen.cs", "b.cs"] {
        tree.write(file, "x\n");
    }
    let config = code_with(&tree.root(), &["*.gen.cs"], |folder| {
        folder.presets = Presets::none();
        folder.excluded_patterns = vec!["!keep.gen.cs".into()];
    });
    assert_eq!(
        kept(&crawl(&config), &tree.root()),
        set(&["keep.gen.cs", "b.cs"])
    );
    // And the other way round: the folder's line leaves out what the app list brought back.
    let config = code_with(&tree.root(), &["!b.cs"], |folder| {
        folder.presets = Presets::none();
        folder.excluded_patterns = vec!["b.cs".into()];
    });
    assert_eq!(
        kept(&crawl(&config), &tree.root()),
        set(&["a.gen.cs", "keep.gen.cs"])
    );
}

#[test]
fn either_list_can_bring_back_what_a_preset_leaves_out() {
    let tree = Tree::new();
    for file in ["node_modules/a.js", "vendor/b.go", "src/c.go"] {
        tree.write(file, "x\n");
    }
    let config = code_with(&tree.root(), &["!node_modules/"], |folder| {
        folder.excluded_patterns = vec!["!vendor/".into()];
    });
    assert_eq!(
        kept(&crawl(&config), &tree.root()),
        set(&["node_modules/a.js", "vendor/b.go", "src/c.go"])
    );
}

#[test]
fn a_bang_line_does_not_bring_back_what_the_repositorys_gitignore_ignores() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "x.cs\n");
    tree.write("x.cs", "1");
    tree.write("y.cs", "1");
    let config = code_with(&tree.root(), &["!x.cs"], |_| {});
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["y.cs"]));
    let config = code_with(&tree.root(), &["!x.cs"], |folder| {
        folder.respect_gitignore = false
    });
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["x.cs", "y.cs"]));
}

#[test]
fn what_the_list_leaves_out_stays_out_whatever_a_gitignore_says() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "!a.tmp.cs\n!sub/\n");
    for file in ["a.tmp.cs", "sub/b.cs", "c.cs"] {
        tree.write(file, "1");
    }
    let config = code_with(&tree.root(), &["*.tmp.cs", "sub/"], |_| {});
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["c.cs"]));
}

#[test]
fn it_has_its_own_reason_in_the_crawl_and_the_count() {
    let tree = Tree::new();
    for file in ["a.gen.cs", "drafts/b.cs", "drafts/c.cs", "d.cs", "e.tmp.cs"] {
        tree.write(file, "x\n");
    }
    let config = code_with(&tree.root(), &["*.gen.cs", "drafts/"], |folder| {
        folder.excluded_patterns = vec!["*.tmp.cs".into()];
    });
    let plan = Plan::new(&config);
    let crawl = plan.crawl(&NEVER);
    assert_eq!(crawl.skipped.get("your ignore list"), Some(&1));
    assert_eq!(crawl.skipped_folders.get("your ignore list"), Some(&1));
    assert_eq!(crawl.skipped.get("excluded by pattern"), Some(&1));
    let report = plan.count(CountLimits::default(), &NEVER);
    let root = &report.roots[0];
    assert_eq!(root.kept, 1);
    assert_eq!(root.removed["your ignore list"].files, 3);
    assert_eq!(root.removed["excluded by pattern"].files, 1);
}

#[test]
fn a_new_pattern_makes_the_files_it_covers_gone_never_unavailable() {
    let tree = Tree::new();
    for file in ["a.gen.cs", "drafts/b.cs", "c.cs"] {
        tree.write(file, "x\n");
    }
    let before = known(&crawl(&code_config(&tree.root(), |_| {})));
    assert_eq!(before.len(), 3);
    let after = crawl(&code_with(&tree.root(), &["*.gen.cs", "drafts/"], |_| {}));
    let changes = compare(before, &after).unwrap();
    assert_eq!(
        names(&changes.gone, &tree.root()),
        set(&["a.gen.cs", "drafts/b.cs"])
    );
    assert_eq!(changes.unchanged, 1);
    assert_eq!(changes.kept_unavailable, 0);
    assert!(after.unavailable.is_empty());
}

#[test]
fn the_watcher_does_not_care_about_what_the_list_leaves_out() {
    let tree = Tree::new();
    for file in ["a.gen.cs", "drafts/b.cs", "src/c.cs"] {
        tree.write(file, "x\n");
    }
    let plan = Plan::new(&code_with(&tree.root(), &["*.gen.cs", "drafts/"], |_| {}));
    let relevance = plan.relevance();
    assert!(!relevance.relevant(&tree.path("a.gen.cs")));
    assert!(!relevance.relevant(&tree.path("drafts/b.cs")));
    assert!(!relevance.relevant(&tree.path("drafts/new/deep.cs")));
    assert!(relevance.relevant(&tree.path("src/c.cs")));
    // The same for a main folder.
    let config = Config {
        main: vec![tree.root()],
        excluded_patterns: strings(&["drafts/", "*.tmp.md"]),
        home: None,
        ..Config::default()
    };
    let plan = Plan::new(&config);
    let relevance = plan.relevance();
    assert!(!relevance.relevant(&tree.path("drafts/b.md")));
    assert!(!relevance.relevant(&tree.path("x.tmp.md")));
    assert!(relevance.relevant(&tree.path("x.md")));
}

#[test]
fn changes_for_a_file_the_list_now_leaves_out_says_gone() {
    let tree = Tree::new();
    tree.write("a.gen.cs", "x");
    tree.write("c.cs", "x");
    let before = known(&crawl(&code_config(&tree.root(), |_| {})));
    let plan = Plan::new(&code_with(&tree.root(), &["*.gen.cs"], |_| {}));
    let paths = [
        tree.path("a.gen.cs"),
        tree.path("c.cs"),
        tree.path("new.gen.cs"),
    ];
    tree.write("new.gen.cs", "x");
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
    assert_eq!(names(&delta.changes.gone, &tree.root()), set(&["a.gen.cs"]));
    assert!(delta.changes.new.is_empty());
    assert_eq!(delta.changes.unchanged, 1);
}

#[test]
fn a_line_that_is_no_good_is_named_with_its_line_and_the_rest_works() {
    let tree = Tree::new();
    tree.write("a.tmp", "x");
    let plan = Plan::new(&code_with(
        &tree.root(),
        &["# comment\n\n{a", "*.tmp.cs"],
        |_| {},
    ));
    let problems = plan.problems();
    assert_eq!(problems.len(), 1, "{problems:?}");
    match &problems[0] {
        Problem::Pattern {
            folder: None,
            problem,
        } => {
            assert_eq!(problem.line, 3);
            assert_eq!(problem.text, "{a");
            assert!(matches!(problem.kind, LineProblemKind::Invalid { .. }));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn check_lines_numbers_the_lines_of_the_text_as_written() {
    let problems = check_lines(&strings(&["# c\r\n\r\n{a\r\n", "ok", "{b"]));
    assert_eq!(
        problems
            .iter()
            .map(|p| (p.line, p.text.as_str()))
            .collect::<Vec<_>>(),
        vec![(3, "{a"), (5, "{b")]
    );
    assert!(check_lines(&strings(&["*.cs", "!a.cs", "# x", ""])).is_empty());
}

#[test]
fn a_bang_line_that_can_never_work_is_pointed_out() {
    let problems = check_lines(&strings(&[
        "docs/",
        "x/",
        "!docs/keep/",
        "!x/*.md",
        "!other/keep/",
        "!*.md",
        "!keep/",
    ]));
    let hints: Vec<(usize, &LineProblemKind)> =
        problems.iter().map(|p| (p.line, &p.kind)).collect();
    assert_eq!(hints.len(), 2, "{hints:?}");
    assert_eq!((hints[0].0, hints[1].0), (3, 4));
    assert_eq!(
        hints[0].1,
        &LineProblemKind::NeverBroughtBack {
            under: "docs".into()
        }
    );
}

#[test]
fn a_bang_line_after_a_line_that_brings_the_folder_back_is_fine() {
    assert!(check_lines(&strings(&["docs/", "!docs/", "!docs/keep/"])).is_empty());
    assert!(check_lines(&strings(&["docs/*", "!docs/keep/"])).is_empty());
}

#[test]
fn a_list_that_is_too_long_says_where_it_stops() {
    let lines: Vec<String> = (0..MAX_LINES + 5).map(|i| format!("d{i}/")).collect();
    let problems = check_lines(&lines);
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].line, MAX_LINES + 1);
    assert_eq!(problems[0].kind, LineProblemKind::TooMany);
}

#[test]
fn explain_names_the_list_and_the_line() {
    let tree = Tree::new();
    for file in [
        "a.gen.cs",
        "drafts/x/b.cs",
        "c.cs",
        "d.tmp.cs",
        "node_modules/e.js",
        "g.cs",
        "h.cs",
    ] {
        tree.write(file, "x\n");
    }
    let plan = Plan::new(&code_with(
        &tree.root(),
        &["# first", "*.gen.cs", "drafts/", "!g.cs", "g.cs"],
        |folder| folder.excluded_patterns = vec!["*.tmp.cs".into(), "!h.cs".into()],
    ));
    let rule = |path: &str| match plan.explain(&tree.path(path)).unwrap() {
        crate::Explanation {
            left_out,
            because: Some(Because::Rule(rule)),
        } => (left_out, rule),
        other => panic!("{path}: {other:?}"),
    };
    let (left_out, found) = rule("a.gen.cs");
    assert!(left_out);
    assert_eq!(
        (found.list, found.line, found.pattern.as_str()),
        (RuleList::AppWide, Some(2), "*.gen.cs")
    );
    // A folder above decides.
    let (left_out, found) = rule("drafts/x/b.cs");
    assert!(left_out);
    assert_eq!((found.list, found.line), (RuleList::AppWide, Some(3)));
    assert_eq!(found.at, tree.path("drafts"));
    let (left_out, found) = rule("d.tmp.cs");
    assert!(left_out);
    assert_eq!((found.list, found.line), (RuleList::Folder, Some(1)));
    let (left_out, found) = rule("node_modules/e.js");
    assert!(left_out);
    assert_eq!((found.list, found.line), (RuleList::Preset, None));
    // The last matching line wins: `g.cs` after `!g.cs` leaves it out.
    let (left_out, found) = rule("g.cs");
    assert!(left_out);
    assert_eq!(found.line, Some(5));
    let (left_out, found) = rule("h.cs");
    assert!(!left_out);
    assert!(found.brings_back);
    assert_eq!((found.list, found.line), (RuleList::Folder, Some(2)));
    // Nothing says anything about it.
    let kept = plan.explain(&tree.path("c.cs")).unwrap();
    assert_eq!((kept.left_out, kept.because), (false, None));
}

#[test]
fn explain_says_what_else_decided_and_none_for_a_place_outside() {
    let tree = Tree::new();
    tree.write(".hidden/a.cs", "x");
    tree.write("c.cs", "x");
    let plan = Plan::new(&code_with(&tree.root(), &[], |_| {}));
    let hidden = plan.explain(&tree.path(".hidden/a.cs")).unwrap();
    assert!(hidden.left_out);
    assert_eq!(hidden.because, Some(Because::Other("hidden folder")));
    assert!(
        plan.explain(Path::new("/definitely/elsewhere/a.cs"))
            .is_none()
    );
    let _ = Preset::Dependencies;
}
