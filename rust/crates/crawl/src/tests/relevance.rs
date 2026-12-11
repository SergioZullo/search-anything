//! `Relevance`: could a path matter, asked of thousands of paths without a walk.

use super::*;

fn plan_for(tree: &Tree) -> Plan {
    Plan::new(&code_config(&tree.root(), |_| {}))
}

#[test]
fn what_a_walk_keeps_matters() {
    let tree = Tree::new();
    tree.write("src/a.cs", "");
    tree.write("README.md", "");
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    assert!(relevance.relevant(&tree.path("src/a.cs")));
    assert!(relevance.relevant(&tree.path("README.md")));
}

#[test]
fn what_is_left_out_by_name_does_not() {
    let tree = Tree::new();
    for file in [
        "node_modules/x/a.js",
        "build/a.js",
        "app/obj/a.cs",
        ".git/HEAD",
        ".hidden/a.cs",
        "src/.hidden.cs",
        "photo.png",
        "src/b.min.js",
        "data.json",
        "Thing.app/Info.plist",
        "Thing.app/a.cs",
        "x.noindex/a.cs",
    ] {
        tree.write(file, "");
    }
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    for file in [
        "node_modules/x/a.js",
        "build/a.js",
        "app/obj/a.cs",
        ".git/HEAD",
        ".hidden/a.cs",
        "src/.hidden.cs",
        "photo.png",
        "src/b.min.js",
        "data.json",
        "Thing.app/Info.plist",
        "Thing.app/a.cs",
        "x.noindex/a.cs",
    ] {
        assert!(!relevance.relevant(&tree.path(file)), "{file}");
    }
}

#[test]
fn what_git_ignores_does_not_matter() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write(".gitignore", "gen/\n*.tmp.cs\n");
    tree.write("gen/a.cs", "");
    tree.write("b.tmp.cs", "");
    tree.write("c.cs", "");
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    assert!(!relevance.relevant(&tree.path("gen/a.cs")));
    assert!(!relevance.relevant(&tree.path("b.tmp.cs")));
    assert!(relevance.relevant(&tree.path("c.cs")));
}

#[test]
fn a_gitignore_changing_matters_and_the_rules_are_read_again() {
    let tree = Tree::new();
    tree.repo(".");
    tree.write("gen/a.cs", "");
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    assert!(relevance.relevant(&tree.path("gen/a.cs")));
    tree.write(".gitignore", "gen/\n");
    assert!(relevance.relevant(&tree.path(".gitignore")));
    assert!(!relevance.relevant(&tree.path("gen/a.cs")));
}

#[test]
fn project_and_ignore_files_matter_because_they_change_their_folder() {
    let tree = Tree::new();
    tree.write("app/App.csproj", "");
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    assert!(relevance.relevant(&tree.path("app/App.csproj")));
    assert!(relevance.relevant(&tree.path("app/packages.config")));
}

#[test]
fn a_path_that_is_gone_or_new_and_could_be_a_folder_is_conservative() {
    let tree = Tree::new();
    tree.dir("src");
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    assert!(relevance.relevant(&tree.path("src/gone.cs")));
    assert!(relevance.relevant(&tree.path("src/NewFolder")));
    assert!(!relevance.relevant(&tree.path("node_modules/NewFolder")));
}

#[test]
fn outside_every_chosen_folder_does_not_matter() {
    let tree = Tree::new();
    tree.dir("code");
    let plan = Plan::new(&code_config(&tree.path("code"), |_| {}));
    let relevance = plan.relevance();
    assert!(!relevance.relevant(&tree.path("other/a.cs")));
}

#[test]
fn the_cache_is_bounded() {
    let tree = Tree::new();
    tree.dir("code");
    let plan = Plan::new(&code_config(&tree.path("code"), |_| {}));
    let relevance = plan.relevance();
    for index in 0..40_000 {
        relevance.relevant(&tree.path(&format!("code/d{index}/a.cs")));
    }
    assert!(
        relevance.cached_folders() <= 16_384,
        "{}",
        relevance.cached_folders()
    );
}

#[test]
fn a_main_folder_text_file_matters() {
    let tree = Tree::new();
    tree.write("n.md", "");
    tree.write("p.png", "");
    let plan = Plan::new(&Config {
        main: vec![tree.root()],
        home: None,
        ..Config::default()
    });
    let relevance = plan.relevance();
    assert!(relevance.relevant(&tree.path("n.md")));
    assert!(!relevance.relevant(&tree.path("p.png")));
}

#[test]
fn bundled_and_generated_names_are_not_relevant_in_any_case() {
    let tree = Tree::new();
    for file in [
        "web/wwwroot/libs/a.js",
        "plugins/jquery-ui/a.js",
        "A.Generated.cs",
        "plugins/billing/a.js",
        "b.cs",
    ] {
        tree.write(file, "");
    }
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    for file in [
        "web/wwwroot/libs/a.js",
        "plugins/jquery-ui/a.js",
        "A.Generated.cs",
    ] {
        assert!(!relevance.relevant(&tree.path(file)), "{file}");
    }
    for file in ["plugins/billing/a.js", "b.cs"] {
        assert!(relevance.relevant(&tree.path(file)), "{file}");
    }
}

#[test]
fn a_bin_that_gains_build_output_is_noticed() {
    let tree = Tree::new();
    tree.write("App.csproj", "");
    tree.write("bin/run.sh", "");
    let plan = plan_for(&tree);
    let relevance = plan.relevance();
    assert!(relevance.relevant(&tree.path("bin/run.sh")));
    tree.write("bin/Debug/a.cs", "");
    // The change that makes `bin` build output is itself relevant: the files known there are gone now.
    assert!(relevance.relevant(&tree.path("bin/Debug")));
    assert!(!relevance.relevant(&tree.path("bin/run.sh")));
    assert!(!relevance.relevant(&tree.path("bin/Debug/a.cs")));
}
