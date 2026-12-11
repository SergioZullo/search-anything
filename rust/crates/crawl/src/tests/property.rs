//! `changes_for` must say about a path what a full walk says: random trees, random rules, every path in them (and
//! some that are not there).

use super::*;
use crate::CodeTypes;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const DIRS: &[&str] = &[
    "src",
    "bin",
    "obj",
    "lib",
    "vendor",
    "build",
    "a",
    "b",
    "node_modules",
    "gen",
    "deep",
    "Pods",
    "out",
    "keep",
    "x.noindex",
    "Thing.app",
    "X.xcodeproj",
    "packages",
    "wwwroot",
    "libs",
    "plugins",
    "jquery-ui",
    "billing",
    "Scripts",
];
const FILES: &[&str] = &[
    "x.cs",
    "y.py",
    "z.md",
    "w.json",
    "a.min.js",
    "Dockerfile",
    "k.g.cs",
    "notes.txt",
    ".hidden.cs",
    "README.md",
    "keep.py",
    "keep.cs",
    "Form.Designer.cs",
    "id_rsa.py",
    "App.csproj",
    "Info.plist",
    "x.sln",
    "repositories.config",
    "run.dll",
    "packages.config",
    "jquery-3.6.0.js",
    "X.Generated.cs",
    "Y.DESIGNER.cs",
];
const IGNORE_LINES: &[&str] = &[
    "bin/",
    "*.py",
    "/gen/",
    "!keep.py",
    "**/obj/",
    "lib/*",
    "!lib/keep.cs",
    "build",
    "*.md",
    "a/",
    "!x.cs",
    "/src/b/",
    "*.g.*",
    "deep/**/x.cs",
    "!node_modules/",
    "out/\n!out/keep.cs",
    "{a",
    "keep/",
];

fn grow(tree: &Tree, rng: &mut Rng, rel: &str, depth: usize) {
    let here = |name: &str| {
        if rel.is_empty() {
            name.to_owned()
        } else {
            format!("{rel}/{name}")
        }
    };
    for _ in 0..rng.below(4) {
        tree.write(&here(rng.pick(FILES)), "x = 1\n");
    }
    if rng.chance(25) {
        let mut text = String::new();
        for _ in 0..=rng.below(3) {
            text.push_str(rng.pick(IGNORE_LINES));
            text.push('\n');
        }
        tree.write(&here(".gitignore"), &text);
    }
    if !rel.is_empty() {
        if rng.chance(8) {
            tree.repo(rel);
        } else if rng.chance(4) {
            tree.submodule(rel);
        } else if rng.chance(3) {
            tree.write(
                &here("CACHEDIR.TAG"),
                "Signature: 8a477f597d28d172789f06886806bc55\n",
            );
        }
    }
    if depth < 3 {
        for _ in 0..=rng.below(3) {
            let name = rng.pick(DIRS);
            tree.dir(&here(name));
            grow(tree, rng, &here(name), depth + 1);
        }
    }
}

fn every_path(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        out.push(path.clone());
        if entry.file_type().unwrap().is_dir() {
            every_path(&path, out);
        }
    }
}

/// What `changes_for` should look at for `path`, as a person would say it.
fn scope_of(path: &Path, main: bool) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let dotnet = !main
        && (name == "packages.config"
            || [".sln", ".slnx", ".csproj", ".vbproj", ".fsproj", ".sqlproj"]
                .iter()
                .any(|ext| name.to_lowercase().ends_with(ext)));
    if name == ".gitignore"
        || name == ".git"
        || dotnet
        || (main && engine::kinds::is_project_root([name]))
    {
        return path.parent().unwrap().to_path_buf();
    }
    if path.ends_with(".git/info/exclude") {
        return path.ancestors().nth(3).unwrap().to_path_buf();
    }
    path.to_path_buf()
}

fn check(plan: &Plan, base: &Path, root: &Path, main: bool, seed: u64) {
    let full = plan.crawl(&NEVER);
    assert!(full.is_complete());
    let everything = known(&full);
    // Anything the walk keeps could matter to the watcher.
    let relevance = plan.relevance();
    for file in full.files().iter() {
        assert!(
            relevance.relevant(file.path),
            "seed {seed}: kept {:?} is not relevant",
            file.path.strip_prefix(base)
        );
    }
    let mut paths = Vec::new();
    every_path(root, &mut paths);
    // Places that are not there: below a real folder, below a file, outside everything.
    let mut ghosts = Vec::new();
    for path in paths.iter().step_by(7) {
        ghosts.push(path.join("ghost/new.cs"));
        ghosts.push(path.with_file_name("ghost.cs"));
    }
    ghosts.push(base.join("elsewhere/a.cs"));
    paths.extend(ghosts);
    paths.push(root.to_path_buf());
    for path in paths {
        let scope = scope_of(&path, main);
        let under = |known: &&Known| known.path.starts_with(&scope);
        let expected: BTreeSet<PathBuf> = everything
            .iter()
            .filter(under)
            .map(|known| known.path.clone())
            .collect();
        let delta = plan
            .changes_for(
                std::slice::from_ref(&path),
                |asked| {
                    assert_eq!(asked, scope, "seed {seed}: asked about {asked:?}");
                    everything
                        .iter()
                        .filter(|known| known.path.starts_with(asked))
                        .cloned()
                        .collect()
                },
                &NEVER,
            )
            .unwrap();
        let actual: BTreeSet<PathBuf> = delta
            .crawl
            .files()
            .iter()
            .map(|file| file.path.to_path_buf())
            .collect();
        assert_eq!(
            actual
                .iter()
                .map(|p| p.strip_prefix(base).unwrap().to_owned())
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|p| p.strip_prefix(base).unwrap().to_owned())
                .collect::<Vec<_>>(),
            "seed {seed}: path {:?}",
            path.strip_prefix(base).unwrap_or(&path)
        );
        assert!(
            delta.changes.gone.is_empty()
                && delta.changes.new.is_empty()
                && delta.changes.changed.is_empty()
        );
        assert_eq!(delta.changes.unchanged, expected.len());
    }
}

#[test]
fn changes_for_agrees_with_a_full_walk_on_random_code_trees() {
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let tree = Tree::new();
        let base = tree.root();
        // Half the time the chosen folder is inside a repository with a `.gitignore` of its own.
        if rng.chance(50) {
            tree.repo(".");
            tree.write(
                ".gitignore",
                &format!("{}\n{}\n", rng.pick(IGNORE_LINES), rng.pick(IGNORE_LINES)),
            );
        }
        tree.dir("work");
        grow(&tree, &mut rng, "work", 0);
        let root = tree.path("work");
        let config = code_config(&root, |folder| {
            for preset in crate::ALL_PRESETS {
                folder.presets.set(preset, rng.chance(50));
            }
            for _ in 0..rng.below(3) {
                folder
                    .excluded_patterns
                    .push(rng.pick(IGNORE_LINES).to_owned());
            }
            if rng.chance(30) {
                folder.types =
                    CodeTypes::Only(vec!["cs".into(), ".PY".into(), "Dockerfile".into()]);
            }
            folder.respect_gitignore = rng.chance(85);
            if rng.chance(30) {
                folder.excluded_folders.push(root.join("src"));
            }
        });
        let mut config = config;
        config.excluded_patterns = app_list(&mut rng);
        check(&Plan::new(&config), &base, &root, false, seed);
    }
}

/// The app-wide list of a random config: up to three lines of the same pool as the folders' own.
fn app_list(rng: &mut Rng) -> Vec<String> {
    (0..rng.below(4))
        .map(|_| rng.pick(IGNORE_LINES).to_owned())
        .collect()
}

const MAIN_DIRS: &[&str] = &[
    "notes",
    "proj",
    "sub",
    "node_modules",
    "x.noindex",
    "repo",
    "App.xcodeproj",
    "deep",
];
const MAIN_IGNORE_LINES: &[&str] = &[
    "*.md",
    "notes/",
    "**/sub/",
    "deep/**",
    "!README.md",
    "/proj/*.txt",
    "b.txt",
];
const MAIN_FILES: &[&str] = &[
    "a.md",
    "b.txt",
    "c.docx",
    "d.py",
    "package.json",
    "README.md",
    "Cargo.toml",
    ".hidden.md",
];

fn grow_main(tree: &Tree, rng: &mut Rng, rel: &str, depth: usize) {
    let here = |name: &str| {
        if rel.is_empty() {
            name.to_owned()
        } else {
            format!("{rel}/{name}")
        }
    };
    for _ in 0..rng.below(4) {
        tree.write(&here(rng.pick(MAIN_FILES)), "x\n");
    }
    if !rel.is_empty() && rng.chance(10) {
        tree.repo(rel);
    }
    if depth < 3 {
        for _ in 0..=rng.below(3) {
            let name = rng.pick(MAIN_DIRS);
            tree.dir(&here(name));
            grow_main(tree, rng, &here(name), depth + 1);
        }
    }
}

#[test]
fn changes_for_agrees_with_a_full_walk_on_random_main_trees() {
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        let tree = Tree::new();
        tree.dir("work");
        grow_main(&tree, &mut rng, "work", 0);
        let root = tree.path("work");
        let config = Config {
            main: vec![root.clone()],
            excluded_patterns: (0..rng.below(3))
                .map(|_| rng.pick(MAIN_IGNORE_LINES).to_owned())
                .collect(),
            home: None,
            ..Config::default()
        };
        check(&Plan::new(&config), &tree.root(), &root, true, seed);
    }
}

#[test]
fn changes_for_agrees_with_a_full_walk_with_two_folders_one_inside_the_other() {
    for seed in 1..=30u64 {
        let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407) | 1);
        let tree = Tree::new();
        tree.dir("work");
        grow(&tree, &mut rng, "work", 0);
        tree.dir("work/inner");
        grow(&tree, &mut rng, "work/inner", 1);
        let root = tree.path("work");
        let mut outer = CodeFolder::new(&root);
        outer
            .excluded_patterns
            .push(rng.pick(IGNORE_LINES).to_owned());
        let mut inner = CodeFolder::new(root.join("inner"));
        inner
            .excluded_patterns
            .push(rng.pick(IGNORE_LINES).to_owned());
        let config = Config {
            code: vec![outer, inner],
            excluded_patterns: app_list(&mut rng),
            home: None,
            ..Config::default()
        };
        check(&Plan::new(&config), &tree.root(), &root, false, seed);
    }
}

#[test]
fn the_random_trees_are_not_vacuous() {
    // Some trees keep files, some leave files out by each reason: the comparison above has something to compare.
    let mut kept_total = 0;
    let mut reasons = BTreeSet::new();
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let tree = Tree::new();
        if rng.chance(50) {
            tree.repo(".");
            tree.write(
                ".gitignore",
                &format!("{}\n{}\n", rng.pick(IGNORE_LINES), rng.pick(IGNORE_LINES)),
            );
        }
        tree.dir("work");
        grow(&tree, &mut rng, "work", 0);
        let mut config = code_config(&tree.path("work"), |_| {});
        config.excluded_patterns = app_list(&mut rng);
        let crawl = crawl(&config);
        kept_total += crawl.files().len();
        reasons.extend(
            crawl
                .skipped
                .keys()
                .chain(crawl.skipped_folders.keys())
                .copied(),
        );
    }
    assert!(kept_total > 100, "{kept_total}");
    for reason in [
        "ignored by git",
        "dependencies",
        "build output",
        "minified",
        "submodule or worktree",
        "cache folder",
        "app or bundle",
        "generated code",
        "bundled web library",
        "your ignore list",
    ] {
        assert!(
            reasons.contains(reason),
            "never saw: {reason}; saw {reasons:?}"
        );
    }
}
