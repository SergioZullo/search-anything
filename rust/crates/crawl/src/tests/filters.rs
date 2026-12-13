//! Presets, patterns, git, types, names.

use super::*;
use crate::{ALL_PRESETS, CodeTypes, Preset, preset_info};

fn kept_with(files: &[&str], adjust: impl FnOnce(&mut CodeFolder)) -> BTreeSet<String> {
    let tree = Tree::new();
    for file in files {
        tree.write(file, "x = 1\n");
    }
    let crawl = crawl(&code_config(&tree.root(), adjust));
    assert_complete(&crawl);
    kept(&crawl, &tree.root())
}

/// One path the preset leaves out, for each of its patterns.
fn sample(preset: Preset) -> Vec<&'static str> {
    match preset {
        Preset::Dependencies => vec![
            "node_modules/a.js",
            "bower_components/a.js",
            "jspm_packages/a.js",
            "venv/a.py",
            "site-packages/a.py",
            "__pycache__/a.py",
            "Pods/a.swift",
            "Carthage/a.swift",
            "vendor/a.go",
            "Vendor/a.go",
            "vendored/a.go",
            "third_party/a.c",
            "third-party/a.c",
            "thirdparty/a.c",
            "3rdparty/a.c",
            "external/a.c",
            "extern/a.c",
            "deps/a.ex",
            "pkg/node_modules/a.js",
        ],
        Preset::BuildOutput => vec![
            "build/a.js",
            "Build/a.js",
            "dist/a.js",
            "out/a.js",
            "target/a.rs",
            "obj/a.cs",
            "coverage/a.js",
            "htmlcov/a.py",
            "generated/a.cs",
            "__generated__/a.ts",
            "wandb/a.py",
            "mlruns/a.py",
            "lightning_logs/a.py",
            "DerivedData/a.swift",
            "app/build/b.js",
        ],
        Preset::GeneratedCode => vec![
            "Form1.Designer.cs",
            "form1.designer.cs",
            "Page.g.cs",
            "Page.g.i.cs",
            "api.generated.ts",
            "Migrations/AppDbContextModelSnapshot.cs",
            "svc.pb.go",
            "svc.pb.cc",
            "svc.pb.h",
            "svc_pb2.py",
            "svc_pb2_grpc.py",
            "zz_generated.deepcopy.go",
        ],
        Preset::BundledLibraries => vec![
            "web/wwwroot/lib/x/a.js",
            "web/Scripts/jquery-3.6.0.js",
            "web/Scripts/jquery.validate.js",
            "web/Scripts/bootstrap.js",
            "web/Scripts/modernizr-2.8.3.js",
            "web/static/vendor/a.js",
            "web/assets/vendor/a.js",
            "web/public/lib/a.js",
            "web/js/lodash-4.17.21.js",
            "web/js/chart-2.9.css",
            "web/wwwroot/libs/x/a.js",
            "web/wwwroot/plugins/x/a.js",
            "web/plugins/jquery/a.js",
            "web/plugins/datatables-bs4/a.js",
        ],
        // These start with a dot: the walk leaves them out whatever the preset says (see the test below).
        Preset::EditorFolders => vec!["xcuserdata/a.swift"],
        Preset::MaybeSource => vec!["bin/run.sh", "packages/a/index.js", "lib/a.rb"],
    }
}

#[test]
fn every_preset_leaves_out_what_it_covers_when_on() {
    for preset in ALL_PRESETS {
        let files = sample(preset);
        let kept = kept_with(&files, |folder| folder.presets = only_presets(&[preset]));
        assert!(kept.is_empty(), "{preset:?} kept {kept:?}");
    }
}

#[test]
fn every_preset_leaves_nothing_out_when_off() {
    for preset in ALL_PRESETS {
        let mut seen = BTreeSet::new();
        // On a disk that ignores case, `Vendor` and `vendor` are one folder.
        let files: Vec<&str> = sample(preset)
            .into_iter()
            .filter(|file| seen.insert(file.to_lowercase()))
            .collect();
        let kept = kept_with(&files, |folder| folder.presets = Presets::none());
        let expected: BTreeSet<String> = files.iter().map(|file| (*file).to_owned()).collect();
        assert_eq!(kept, expected, "{preset:?}");
    }
}

#[test]
fn a_preset_names_itself_as_the_reason() {
    let tree = Tree::new();
    tree.write("node_modules/a.js", "");
    tree.write("Form.Designer.cs", "");
    let config = code_config(&tree.root(), |folder| {
        folder.presets = only_presets(&[Preset::Dependencies, Preset::GeneratedCode]);
    });
    let crawl = crawl(&config);
    assert_eq!(
        crawl
            .skipped_folders
            .get(preset_info(Preset::Dependencies).reason),
        Some(&1)
    );
    assert_eq!(
        crawl.skipped.get(preset_info(Preset::GeneratedCode).reason),
        Some(&1)
    );
}

#[test]
fn default_presets_leave_out_what_swift_leaves_out() {
    let kept = kept_with(
        &[
            "src/a.cs",
            "node_modules/x.js",
            "vendor/y.go",
            "build/z.js",
            "bin/run.sh",
            "obj/o.cs",
            "packages/p.js",
        ],
        |_| {},
    );
    assert_eq!(kept, set(&["src/a.cs", "bin/run.sh", "packages/p.js"]));
}

#[test]
fn hidden_folders_and_files_are_never_walked() {
    let kept = kept_with(
        &[
            ".vs/a.cs",
            ".idea/b.cs",
            ".github/c.yml",
            ".env.cs",
            "src/.hidden.cs",
            "src/ok.cs",
        ],
        |_| {},
    );
    assert_eq!(kept, set(&["src/ok.cs"]));
}

#[test]
fn patterns_work_as_in_gitignore() {
    let files = [
        "a/bin/x.cs",
        "bin/y.cs",
        "src/keep.cs",
        "src/drop.tmp.cs",
        "docs/a.md",
        "a/docs/b.md",
        "gen/g.cs",
        "src/gen/h.cs",
    ];
    let kept = kept_with(&files, |folder| {
        folder.presets = Presets::none();
        folder.excluded_patterns = vec![
            "**/bin/".into(),
            "*.tmp.cs".into(),
            "/docs/".into(),
            "/gen/".into(),
        ];
    });
    assert_eq!(kept, set(&["src/keep.cs", "a/docs/b.md", "src/gen/h.cs"]));
}

#[test]
fn a_pattern_with_a_negation_brings_a_file_back() {
    let kept = kept_with(&["a.log.md", "keep.log.md", "b.cs"], |folder| {
        folder.presets = Presets::none();
        folder.excluded_patterns = vec!["*.log.md".into(), "!keep.log.md".into()];
    });
    assert_eq!(kept, set(&["keep.log.md", "b.cs"]));
}

#[test]
fn a_negation_can_undo_a_preset() {
    let kept = kept_with(&["vendor/a.go", "build/b.js"], |folder| {
        folder.excluded_patterns = vec!["!vendor/".into()];
    });
    assert_eq!(kept, set(&["vendor/a.go"]));
}

#[test]
fn a_negation_cannot_bring_back_a_file_inside_a_folder_left_out() {
    let kept = kept_with(&["out_dir/keep.cs", "other/a.cs"], |folder| {
        folder.presets = Presets::none();
        folder.excluded_patterns = vec!["out_dir/".into(), "!out_dir/keep.cs".into()];
    });
    assert_eq!(kept, set(&["other/a.cs"]));
}

#[test]
fn an_invalid_pattern_is_named_and_the_others_work() {
    let tree = Tree::new();
    tree.write("a.tmp.cs", "");
    tree.write("b.cs", "");
    let config = code_config(&tree.root(), |folder| {
        folder.excluded_patterns = vec!["{a".into(), "*.tmp.cs".into()];
    });
    let crawl = crawl(&config);
    assert_eq!(kept(&crawl, &tree.root()), set(&["b.cs"]));
    let problem = crawl
        .problems
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(problem.len(), 1);
    assert!(problem[0].contains("\"{a\""), "{problem:?}");
}

#[test]
fn excluded_folders_apply_inside_their_code_folder_only() {
    let tree = Tree::new();
    tree.write("a/x.cs", "");
    tree.write("b/y.cs", "");
    let elsewhere = tempfile::tempdir().unwrap();
    let config = code_config(&tree.root(), |folder| {
        folder.excluded_folders = vec![tree.path("a"), elsewhere.path().join("b")];
    });
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["b/y.cs"]));
}

#[test]
fn a_chosen_folder_inside_an_excluded_one_is_read_whole() {
    let tree = Tree::new();
    tree.write("a/x.cs", "");
    tree.write("a/inner/y.cs", "");
    let mut config = code_config(&tree.root(), |folder| {
        folder.excluded_folders = vec![tree.path("a")]
    });
    config.code.push(CodeFolder::new(tree.path("a/inner")));
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["a/inner/y.cs"]));
}

#[test]
fn preset_names_match_in_the_case_written_on_any_disk() {
    // Swift's name lists are exact (`vendor` and `Vendor` are both listed): a folder called `BUILD` is read.
    let tree = Tree::new();
    tree.write("BUILD/a.cs", "");
    tree.write("Src/c.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["BUILD/a.cs", "Src/c.cs"]));
}

#[test]
fn a_pattern_in_another_case_follows_the_disk() {
    let tree = Tree::new();
    tree.write("Docs/a.md", "");
    tree.write("src/b.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |folder| {
        folder.presets = Presets::none();
        folder.excluded_patterns = vec!["docs/".into()];
    }));
    let expected = if crate::fsinfo::ignores_case(&tree.root()) {
        set(&["src/b.cs"])
    } else {
        set(&["Docs/a.md", "src/b.cs"])
    };
    assert_eq!(kept(&crawl, &tree.root()), expected);
}

#[test]
fn composed_and_decomposed_names_are_the_same_name_in_a_pattern() {
    let tree = Tree::new();
    tree.write("cafe\u{301}/a.cs", ""); // e + combining acute, as an older HFS+ would write it
    tree.write("ok/b.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |folder| {
        folder.presets = Presets::none();
        folder.excluded_patterns = vec!["caf\u{e9}/".into()]; // the composed é
    }));
    assert_eq!(kept(&crawl, &tree.root()), set(&["ok/b.cs"]));
}

#[test]
fn a_gitignore_written_composed_matches_a_decomposed_name() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "caf\u{e9}.cs\n");
    tree.write("cafe\u{301}.cs", "");
    tree.write("b.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["b.cs"]));
}

#[test]
fn types_restrict_to_a_chosen_list() {
    let files = [
        "a.cs",
        "b.CS",
        "c.py",
        "Dockerfile",
        "Dockerfile.dev",
        "d.md",
        "e.csx",
    ];
    for chosen in [vec![".cs"], vec!["cs"], vec!["CS"], vec!["*.cs"]] {
        let kept = kept_with(&files, |folder| {
            folder.types = CodeTypes::Only(chosen.iter().map(|item| (*item).to_owned()).collect());
        });
        assert_eq!(kept, set(&["a.cs", "b.CS"]), "{chosen:?}");
    }
    let kept = kept_with(&files, |folder| {
        folder.types = CodeTypes::Only(vec!["Dockerfile".into(), "py".into()]);
    });
    assert_eq!(kept, set(&["c.py", "Dockerfile", "Dockerfile.dev"]));
}

#[test]
fn the_engines_own_rules_come_first() {
    let kept = kept_with(
        &[
            "a.min.js",
            "LICENSE.md",
            "id_rsa.py",
            "data.json",
            "photo.jpg",
            "ok.js",
            "creds.pem",
        ],
        |_| {},
    );
    assert_eq!(kept, set(&["ok.js"]));
}

#[test]
fn skips_are_counted_by_reason() {
    let tree = Tree::new();
    for file in ["a.min.js", "b.min.js", "data.json", "ok.js", "n/x.js"] {
        tree.write(file, "");
    }
    tree.write("big.cs", &"a".repeat((1 << 20) + 1));
    tree.write("node_modules/a.js", "");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(crawl.skipped.get("minified"), Some(&2));
    assert_eq!(crawl.skipped.get("data file"), Some(&1));
    assert_eq!(crawl.skipped.get("too big to be written by hand"), Some(&1));
    assert_eq!(crawl.skipped_folders.get("dependencies"), Some(&1));
    assert_eq!(crawl.roots[0].kept, 2);
}

#[test]
fn a_notebook_may_be_bigger_than_code() {
    let tree = Tree::new();
    tree.write("a.ipynb", &"a".repeat(2 << 20));
    tree.write("b.py", &"a".repeat(2 << 20));
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["a.ipynb"]));
}

#[test]
fn a_file_is_what_lstat_says() {
    let tree = Tree::new();
    tree.write("a.rs", "fn main() {}\n");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    let file = crawl.files().iter().next().unwrap();
    let metadata = std::fs::metadata(tree.path("a.rs")).unwrap();
    assert_eq!(file.size, metadata.len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(file.inode, metadata.ino());
        assert_eq!(file.device, metadata.dev());
        assert_eq!(
            file.mtime_ns,
            metadata.mtime() * 1_000_000_000 + metadata.mtime_nsec()
        );
    }
    assert_eq!(file.kind, engine::kinds::FileKind::Code);
}

// Git

#[test]
fn a_gitignore_above_the_chosen_folder_applies() {
    let tree = Tree::new();
    tree.repo("repo");
    tree.write("repo/.gitignore", "gen/\n*.log.md\n");
    tree.write("repo/app/gen/a.cs", "");
    tree.write("repo/app/b.cs", "");
    tree.write("repo/app/c.log.md", "");
    let root = tree.path("repo/app");
    let crawl = crawl(&code_config(&root, |_| {}));
    assert_eq!(kept(&crawl, &root), set(&["b.cs"]));
}

#[test]
fn a_gitignore_above_the_repository_does_not_apply() {
    let tree = Tree::new();
    tree.write(".gitignore", "*.cs\n");
    tree.repo("repo");
    tree.write("repo/a.cs", "");
    let root = tree.path("repo");
    assert_eq!(
        kept(&crawl(&code_config(&root, |_| {})), &root),
        set(&["a.cs"])
    );
}

#[test]
fn outside_a_repository_no_gitignore_applies() {
    let tree = Tree::new();
    tree.write(".gitignore", "*.cs\n");
    tree.write("a.cs", "");
    assert_eq!(
        kept(&crawl(&code_config(&tree.root(), |_| {})), &tree.root()),
        set(&["a.cs"])
    );
}

#[test]
fn respect_gitignore_off_reads_ignored_files() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "*.cs\n");
    tree.write("a.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |folder| {
        folder.respect_gitignore = false
    }));
    assert_eq!(kept(&crawl, &tree.root()), set(&["a.cs"]));
}

#[test]
fn git_exclude_applies_and_a_gitignore_beats_it() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".git/info/exclude", "*.tmp.cs\nscratch/\n");
    tree.write(".gitignore", "!keep.tmp.cs\n");
    for file in ["a.tmp.cs", "keep.tmp.cs", "scratch/x.cs", "ok.cs"] {
        tree.write(file, "");
    }
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["keep.tmp.cs", "ok.cs"]));
    assert_eq!(crawl.skipped_folders.get("ignored by git"), Some(&1));
}

#[test]
fn a_deeper_gitignore_decides_and_negation_works_below() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "*.log.md\n");
    tree.write("keep/.gitignore", "!important.log.md\n");
    for file in [
        "keep/important.log.md",
        "keep/other.log.md",
        "x.log.md",
        "keep/a.cs",
    ] {
        tree.write(file, "");
    }
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(
        kept(&crawl, &tree.root()),
        set(&["keep/important.log.md", "keep/a.cs"])
    );
}

#[test]
fn the_global_git_configuration_is_never_read() {
    // A global excludes file would make `*.cs` ignored everywhere; pointing git's own variables at one changes nothing.
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".config/git")).unwrap();
    std::fs::write(home.path().join(".config/git/ignore"), "*.cs\n").unwrap();
    let tree = Tree::new();
    tree.repo(".");
    tree.write("a.cs", "");
    let config = Config {
        home: Some(home.path().to_path_buf()),
        ..code_config(&tree.root(), |_| {})
    };
    assert_eq!(kept(&crawl(&config), &tree.root()), set(&["a.cs"]));
}

#[test]
fn a_repository_inside_another_is_read_on_its_own_terms() {
    let tree = Tree::new();
    tree.repo("outer");
    tree.write("outer/.gitignore", "inner/\n*.md\n");
    tree.repo("outer/inner");
    tree.write("outer/inner/.gitignore", "secret.cs\n");
    for file in [
        "outer/o.cs",
        "outer/n.md",
        "outer/inner/a.cs",
        "outer/inner/secret.cs",
        "outer/inner/i.md",
    ] {
        tree.write(file, "");
    }
    let root = tree.path("outer");
    let crawl = crawl(&code_config(&root, |_| {}));
    // The outer `.gitignore` names `inner/` and `*.md`, but says nothing about a repository inside it.
    assert_eq!(
        kept(&crawl, &root),
        set(&["o.cs", "inner/a.cs", "inner/i.md"])
    );
}

#[test]
fn a_submodule_or_worktree_is_left_out() {
    let tree = Tree::new();
    tree.repo("main");
    tree.submodule("main/modules/dep");
    tree.write("main/modules/dep/a.cs", "");
    tree.write("main/b.cs", "");
    let root = tree.path("main");
    let crawl = crawl(&code_config(&root, |_| {}));
    assert_eq!(kept(&crawl, &root), set(&["b.cs"]));
    assert_eq!(crawl.skipped_folders.get("submodule or worktree"), Some(&1));
}

#[test]
fn a_chosen_folder_that_is_a_submodule_is_read() {
    let tree = Tree::new();
    let root = tree.submodule("dep");
    tree.write("dep/a.cs", "");
    assert_eq!(
        kept(&crawl(&code_config(&root, |_| {})), &root),
        set(&["a.cs"])
    );
}

#[test]
fn an_oversized_gitignore_is_counted_not_read() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", &format!("{}\n*.cs\n", "#".repeat(70 * 1024)));
    tree.write("a.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(crawl.ignore_files_too_big, 1);
    assert_eq!(kept(&crawl, &tree.root()), set(&["a.cs"]));
}

// What a walk touches

#[test]
fn a_symlink_is_not_followed_and_a_loop_ends() {
    let tree = Tree::new();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.cs"), "").unwrap();
    tree.write("a.cs", "");
    std::os::unix::fs::symlink(tree.root(), tree.path("loop")).unwrap();
    std::os::unix::fs::symlink(outside.path(), tree.path("out")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.cs"), tree.path("link.cs")).unwrap();
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["a.cs"]));
    assert_eq!(crawl.skipped.get("link or special file"), Some(&1));
}

#[test]
fn a_chosen_folder_that_is_a_link_is_walked() {
    let tree = Tree::new();
    tree.write("real/a.cs", "");
    std::os::unix::fs::symlink(tree.path("real"), tree.path("alias")).unwrap();
    let root = tree.path("alias");
    let crawl = crawl(&code_config(&root, |_| {}));
    assert_eq!(kept(&crawl, &root), set(&["a.cs"]));
}

#[test]
fn a_name_that_is_not_text_is_left_out_and_counted() {
    use std::os::unix::ffi::OsStrExt;
    let tree = Tree::new();
    tree.write("a.cs", "");
    let odd = tree
        .path("x")
        .with_file_name(std::ffi::OsStr::from_bytes(b"bad\xff.cs"));
    if std::fs::write(&odd, "").is_err() {
        return; // This disk (APFS) does not take names that are not text.
    }
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["a.cs"]));
    assert_eq!(crawl.skipped.get("name isn't text"), Some(&1));
}

#[test]
fn a_cache_folder_is_left_out() {
    let tree = Tree::new();
    tree.write(
        "cache/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    tree.write("cache/a.cs", "");
    tree.write("b.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["b.cs"]));
}

#[test]
fn bundles_are_left_out() {
    let tree = Tree::new();
    tree.write("Thing.app/Contents/Info.plist", "");
    tree.write("Thing.app/Contents/a.cs", "");
    tree.write("Lib.framework/Versions/a.cs", "");
    tree.write("App.dSYM/Contents/c.cs", "");
    tree.write("b.cs", "");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(kept(&crawl, &tree.root()), set(&["b.cs"]));
    assert_eq!(crawl.skipped_folders.get("app or bundle"), Some(&3));
}

#[test]
fn library_under_home_is_left_out() {
    let home = Tree::new();
    home.write("Library/a.cs", "");
    home.write("Code/b.cs", "");
    let mut config = code_config(&home.root(), |_| {});
    config.home = Some(home.root());
    assert_eq!(kept(&crawl(&config), &home.root()), set(&["Code/b.cs"]));
}

// Main folders

fn main_config(root: &Path) -> Config {
    Config {
        main: vec![root.to_path_buf()],
        home: None,
        ..Config::default()
    }
}

#[test]
fn main_folders_give_plain_text_only() {
    let tree = Tree::new();
    for file in [
        "n.txt",
        "n.md",
        "p.typ",
        "w.docx",
        "c.py",
        "i.png",
        "sub/deep.markdown",
        ".hidden.txt",
    ] {
        tree.write(file, "x");
    }
    let crawl = crawl(&main_config(&tree.root()));
    assert_eq!(
        kept(&crawl, &tree.root()),
        set(&["n.txt", "n.md", "p.typ", "sub/deep.markdown"])
    );
    assert_eq!(crawl.skipped.get("read by the other engine"), Some(&1));
    assert_eq!(crawl.skipped.get("code or data file"), Some(&1));
}

#[test]
fn a_main_folder_gives_pdfs_only_when_pdf_is_a_chosen_type() {
    let tree = Tree::new();
    for file in ["a.pdf", "b.PDF", "n.md", "c.pdfx"] {
        tree.write(file, "x");
    }
    let without = crawl(&main_config(&tree.root()));
    assert_eq!(kept(&without, &tree.root()), set(&["n.md"]));
    // As before this type existed: a PDF is not a type this engine reads, it is not even counted as skipped.
    assert_eq!(without.skipped.get("read by the other engine"), None);
    let mut config = main_config(&tree.root());
    config.main_types.push(crate::PDF_TYPE.to_owned());
    let with = crawl(&config);
    assert_eq!(kept(&with, &tree.root()), set(&["a.pdf", "b.PDF", "n.md"]));
}

#[test]
fn main_folders_skip_developer_folders_and_noindex() {
    let tree = Tree::new();
    for file in [
        "node_modules/a.md",
        "x.noindex/a.md",
        "vendor/b.md",
        "ok.md",
    ] {
        tree.write(file, "x");
    }
    let crawl = crawl(&main_config(&tree.root()));
    // `vendor` is only a code folders' rule.
    assert_eq!(kept(&crawl, &tree.root()), set(&["ok.md", "vendor/b.md"]));
}

#[test]
fn text_inside_a_code_project_is_not_a_main_folders_to_read() {
    let tree = Tree::new();
    tree.write("notes/a.md", "x");
    tree.write("proj/package.json", "{}");
    tree.write("proj/README.md", "x");
    tree.write("proj/docs/deep.md", "x");
    tree.write("repo/.git/HEAD", "ref");
    tree.write("repo/b.md", "x");
    tree.write("top.md", "x");
    tree.write("package.json", "{}"); // the chosen folder itself is read whatever it holds
    let crawl = crawl(&main_config(&tree.root()));
    assert_eq!(kept(&crawl, &tree.root()), set(&["notes/a.md", "top.md"]));
    assert_eq!(crawl.skipped.get("inside a code project"), Some(&3));
}

#[test]
fn main_text_has_no_size_limit_unless_one_is_set() {
    let tree = Tree::new();
    tree.write("big.txt", &"a".repeat(3 << 20));
    assert_eq!(
        kept(&crawl(&main_config(&tree.root())), &tree.root()),
        set(&["big.txt"])
    );
    let mut config = main_config(&tree.root());
    config.limits.max_text_bytes = Some(1 << 20);
    assert!(kept(&crawl(&config), &tree.root()).is_empty());
}

#[test]
fn generated_code_goes_and_hand_written_code_beside_it_stays() {
    let kept = kept_with(
        &[
            "Data/Migrations/20240101120000_AddOrders.cs",
            "Data/Migrations/20240101120000_AddOrders.Designer.cs",
            "Data/Migrations/AppDbContextModelSnapshot.cs",
            "Forms/Main.Designer.cs",
            "Forms/Main.cs",
            "api/svc.pb.go",
            "api/svc.go",
            "Pages/Index.g.cs",
            "Pages/Index.cs",
        ],
        |_| {},
    );
    assert_eq!(
        kept,
        set(&[
            "Data/Migrations/20240101120000_AddOrders.cs",
            "Forms/Main.cs",
            "api/svc.go",
            "Pages/Index.cs"
        ])
    );
}

#[test]
fn a_persons_own_file_named_like_a_library_stays() {
    let kept = kept_with(
        &[
            "src/bootstrap.ts",
            "src/jquery-helpers.js",
            "src/lib/jquery-wrapper.ts",
            "src/moment-utils.js",
            "web/Scripts/jquery-3.6.0.js",
            "web/wwwroot/lib/jquery/jquery.js",
            "src/chart-2.9.js",
            "src/app.bundle.js",
        ],
        |_| {},
    );
    assert_eq!(
        kept,
        set(&[
            "src/bootstrap.ts",
            "src/jquery-helpers.js",
            "src/lib/jquery-wrapper.ts",
            "src/moment-utils.js",
            "src/app.bundle.js"
        ])
    );
}

#[test]
fn generated_and_bundled_presets_can_be_switched_off() {
    let kept = kept_with(&["a.Designer.cs", "web/wwwroot/lib/x.js"], |folder| {
        folder.presets.generated_code = false;
        folder.presets.bundled_libraries = false;
    });
    assert_eq!(kept.len(), 2);
}

const PROJECT_FILES: &[&str] = &[
    "App.sln",
    "App.slnx",
    "App.csproj",
    "App.vbproj",
    "App.fsproj",
    "App.sqlproj",
    "packages.config",
    "APP.CSPROJ",
];

#[test]
fn dotnet_folders_are_left_out_beside_a_project_file() {
    for project in PROJECT_FILES {
        let kept = kept_with(
            &[
                &format!("app/{project}"),
                "app/bin/Debug/run.js",
                "app/obj/o.js",
                "app/packages/p.js",
                "app/packages/repositories.config",
                "app/src/a.cs",
                "other/bin/run.sh",
                "other/packages/q.js",
                "other/lib/l.rb",
            ],
            |_| {},
        );
        assert_eq!(
            kept,
            set(&[
                "app/src/a.cs",
                "other/bin/run.sh",
                "other/packages/q.js",
                "other/lib/l.rb"
            ]),
            "{project}"
        );
    }
}

#[test]
fn a_project_file_somewhere_else_changes_nothing() {
    let kept = kept_with(
        &["App.csproj", "app/bin/run.sh", "app/packages/p.js"],
        |_| {},
    );
    assert_eq!(kept, set(&["app/bin/run.sh", "app/packages/p.js"]));
}

#[test]
fn the_dotnet_rule_belongs_to_build_output() {
    let off = kept_with(&["app/App.csproj", "app/bin/Debug/run.sh"], |folder| {
        folder.presets.build_output = false
    });
    assert_eq!(off, set(&["app/bin/Debug/run.sh"]));
    let mine = kept_with(&["app/App.csproj", "app/bin/Debug/run.sh"], |folder| {
        folder.excluded_patterns = vec!["!bin/".into()]
    });
    assert_eq!(mine, set(&["app/bin/Debug/run.sh"]));
}

#[test]
fn the_dotnet_rule_is_named_build_output() {
    let tree = Tree::new();
    tree.write("app/App.csproj", "");
    tree.write("app/bin/Debug/run.sh", "");
    let crawl = crawl(&code_config(&tree.root(), |_| {}));
    assert_eq!(crawl.skipped_folders.get("build output"), Some(&1));
}

#[test]
fn a_project_file_appearing_or_going_changes_its_sibling_folders() {
    let tree = Tree::new();
    tree.write("app/bin/Debug/run.sh", "1");
    tree.write("app/src/a.cs", "1");
    let plan = Plan::new(&code_config(&tree.root(), |_| {}));
    let before = known(&plan.crawl(&NEVER));
    assert_eq!(before.len(), 2);
    let project = tree.write("app/App.csproj", "");
    let delta = plan
        .changes_for(
            std::slice::from_ref(&project),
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
    assert_eq!(
        names(&delta.changes.gone, &tree.root()),
        set(&["app/bin/Debug/run.sh"])
    );
    // and going again brings it back
    let with = known(&plan.crawl(&NEVER));
    std::fs::remove_file(&project).unwrap();
    let delta = plan
        .changes_for(
            &[project],
            |scope| {
                with.iter()
                    .filter(|k| k.path.starts_with(scope))
                    .cloned()
                    .collect()
            },
            &NEVER,
        )
        .unwrap();
    assert_eq!(delta.changes.new.len(), 1);
}

#[test]
fn file_patterns_of_the_two_presets_match_in_any_letter_case() {
    let kept = kept_with(
        &[
            "A.Generated.cs",
            "B.GENERATED.cs",
            "c.generated.cs",
            "D.DESIGNER.CS",
            "E.G.CS",
            "F.Pb.Go",
            "G_PB2.PY",
            "ModelSnapshot.CS",
            "web/Scripts/JQuery-3.6.0.js",
            "web/Scripts/BOOTSTRAP.js",
            "web/WWWROOT/LIB/x.js",
            "keep/Generator.cs",
        ],
        |_| {},
    );
    assert_eq!(kept, set(&["keep/Generator.cs"]));
}

#[test]
fn folder_names_swift_skips_keep_their_exact_case() {
    let kept = kept_with(
        &["BUILD/a.cs", "Obj/b.cs", "VENDOR/c.cs", "Dist/d.cs"],
        |_| {},
    );
    assert_eq!(kept.len(), 4);
}

#[test]
fn well_known_libraries_in_wwwroot_and_plugins_go() {
    let hidden = [
        "web/wwwroot/libs/a/x.js",
        "web/wwwroot/plugins/mine/x.js",
        "web/WWWROOT/Plugins/x.js",
        "plugins/jquery/a.js",
        "plugins/jquery-ui/a.js",
        "plugins/jquery.knob/a.js",
        "plugins/jquery-validation/a.js",
        "web/plugins/chart.js/a.js",
        "plugins/Chart.js-2.9/a.js",
        "plugins/bs-custom-file-input/a.js",
        "plugins/bs-stepper/a.js",
        "plugins/datatables/a.js",
        "plugins/datatables-bs4/a.js",
        "plugins/select2/a.js",
        "plugins/select2-bootstrap4-theme/a.js",
        "plugins/fontawesome-free/a.js",
        "plugins/moment/a.js",
        "plugins/tinymce/a.js",
        "plugins/ckeditor/a.js",
        "plugins/kendo-ui/a.js",
        "plugins/FullCalendar/a.js",
        "plugins/ion-rangeslider/a.js",
        "plugins/flag-icon-css/a.js",
        "plugins/pace-progress/a.js",
        "plugins/overlayscrollbars/a.js",
        "plugins/sweetalert2-theme-bootstrap-4/a.js",
        "plugins/tempusdominus-bootstrap-4/a.js",
        "plugins/icheck-bootstrap/a.js",
        "plugins/uplot/a.js",
        "plugins/sparklines/a.js",
        "plugins/raphael/a.js",
        "plugins/jszip/a.js",
        "plugins/pdfmake/a.js",
        "plugins/popper/a.js",
        "plugins/toastr/a.js",
        "plugins/inputmask/a.js",
        "plugins/dropzone/a.js",
        "plugins/daterangepicker/a.js",
        "plugins/jqvmap/a.js",
        "plugins/ekko-lightbox/a.js",
        "plugins/filterizr/a.js",
        "plugins/summernote/a.js",
        "plugins/codemirror/a.js",
        "plugins/flot/a.js",
        "plugins/flot-old/a.js",
    ];
    for file in hidden {
        assert!(kept_with(&[file], |_| {}).is_empty(), "{file}");
    }
}

#[test]
fn a_persons_own_plugin_folder_stays() {
    let files = [
        "plugins/billing/a.js",
        "plugins/jqueryish/a.js",
        "plugins/momentum/a.js",
        "plugins/my-jquery/a.js",
        "plugins/Auth/a.ts",
        "plugins/chartjs-wrapper-ours/a.js",
        "src/plugins/payments/a.cs",
        "plugins/flotsam/a.js",
        "plugins/bsx/a.js",
        "plugins/kendoish/a.js",
    ];
    assert_eq!(
        kept_with(&files, |_| {}),
        files.iter().map(|f| (*f).to_owned()).collect()
    );
}

#[test]
fn the_new_library_shapes_go_with_the_preset() {
    let off = kept_with(
        &[
            "web/wwwroot/libs/a.js",
            "plugins/jquery/b.js",
            "A.Generated.cs",
        ],
        |folder| {
            folder.presets.bundled_libraries = false;
            folder.presets.generated_code = false;
        },
    );
    assert_eq!(off.len(), 3);
}

#[test]
fn changes_for_a_new_library_folder_or_generated_file_says_nothing_new() {
    let tree = Tree::new();
    tree.write("src/a.cs", "1");
    let plan = Plan::new(&code_config(&tree.root(), |_| {}));
    let before = known(&plan.crawl(&NEVER));
    let paths = [
        tree.write("web/plugins/jquery-ui/a.js", "1"),
        tree.write("web/wwwroot/libs/x.js", "1"),
        tree.write("Form.Generated.cs", "1"),
        tree.write("web/plugins/billing/b.js", "1"),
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
    assert_eq!(
        names(
            &delta
                .changes
                .new
                .iter()
                .map(|id| delta.crawl.file(*id).unwrap().path.to_path_buf())
                .collect::<Vec<_>>(),
            &tree.root()
        ),
        set(&["web/plugins/billing/b.js"])
    );
}
