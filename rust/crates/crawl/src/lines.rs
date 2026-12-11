//! The ignore lists: lines of `.gitignore` text, checked and explained.

use crate::fsinfo::{self, Entry, composed, composed_str, lstat};
use crate::plan::{DirVerdict, NameVerdict, Plan, RootRun};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::path::{Path, PathBuf};

/// The most lines a list can have; the lines after it are not used. A thousand-line list is a big one.
pub const MAX_LINES: usize = 10_000;

/// What is wrong with one line of a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineProblemKind {
    /// Not a valid pattern: the line is left out of the list.
    Invalid {
        /// What is wrong with it.
        message: String,
    },
    /// A `!` line that can never work: a line before it leaves out a folder above it, and as in git nothing below a
    /// left-out folder comes back.
    NeverBroughtBack {
        /// The folder that is left out (relative to the chosen folder).
        under: String,
    },
    /// The list is longer than [`crate::MAX_LINES`]: this line and the ones after it are not used.
    TooMany,
}

/// A line of a list that has a problem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineProblem {
    /// Which line, counting from 1 in the text as written.
    pub line: usize,
    /// The line.
    pub text: String,
    /// What is wrong.
    pub kind: LineProblemKind,
}

/// One line of a list that is a pattern (not blank, not a comment).
#[derive(Clone, Debug)]
pub(crate) struct Line {
    /// Counting from 1 in the text as written, comments and blank lines included.
    pub number: usize,
    /// As written, without the line end.
    pub text: String,
    /// What is matched: the text in the form file names have on disk (composed).
    pub pattern: String,
}

/// The lines of the list, in order. Each entry may hold several (pasted text), with `\n` or `\r\n` ends; a line end
/// at the very end of an entry ends its last line and does not start another. Stops after
/// [`MAX_LINES`] and one more, which is how a list that is too long is told.
fn split(list: &[String]) -> Vec<(usize, &str)> {
    list.iter()
        .flat_map(|entry| entry.strip_suffix('\n').unwrap_or(entry).split('\n'))
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .enumerate()
        .map(|(index, line)| (index + 1, line))
        .take(MAX_LINES + 1)
        .collect()
}

/// Blank or a comment: git reads neither. A line of spaces only is blank, as in git.
fn is_noise(text: &str) -> bool {
    text.trim().is_empty() || text.starts_with('#')
}

/// The patterns of the list, numbered. A list longer than [`MAX_LINES`] is cut there.
pub(crate) fn numbered(list: &[String]) -> Vec<Line> {
    split(list)
        .into_iter()
        .filter(|(number, text)| *number <= MAX_LINES && !is_noise(text))
        .map(|(number, text)| Line {
            number,
            text: text.to_owned(),
            pattern: composed_str(text).into_owned(),
        })
        .collect()
}

/// A `[` that is never closed. Git's matcher gives up on such a pattern and it matches nothing (not even a file with
/// that name); the `ignore` crate reads it as plain text, so lines like this are left out before it sees them.
pub(crate) fn has_unclosed_class(pattern: &str) -> bool {
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '[' => {
                let mut j = i + 1;
                if matches!(chars.get(j), Some('!' | '^')) {
                    j += 1;
                }
                // A `]` straight after the opening is a letter of the class.
                if chars.get(j) == Some(&']') {
                    j += 1;
                }
                loop {
                    match chars.get(j) {
                        None => return true,
                        Some('\\') => j += 2,
                        Some('[') if chars.get(j + 1) == Some(&':') => {
                            match chars[j + 2..]
                                .windows(2)
                                .position(|pair| pair == [':', ']'])
                            {
                                Some(end) => j += end + 4,
                                None => j += 1,
                            }
                        }
                        Some(']') => break,
                        Some(_) => j += 1,
                    }
                }
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    false
}

/// The patterns that work, as one matcher below `root`. Lines that are not valid are left out (`check_lines` names them).
pub(crate) fn compile(lines: &[Line], root: &Path, case_insensitive: bool) -> Option<Gitignore> {
    if lines.is_empty() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(root);
    builder.case_insensitive(case_insensitive).ok()?;
    let mut any = false;
    for line in lines {
        any |= !has_unclosed_class(&line.pattern) && builder.add_line(None, &line.pattern).is_ok();
    }
    if any { builder.build().ok() } else { None }
}

/// How many `!` lines are looked at for the "can never work" hint: each costs a pass over the lines before it.
const MAX_HINTED: usize = 100;

/// The folders a `!` pattern names above itself while the names have no wildcard: `docs/keep/x` is `docs` and
/// `docs/keep`. A pattern without a slash in it (apart from a trailing one) names none.
fn literal_folders(pattern: &str) -> Vec<String> {
    let body = pattern.trim_start_matches('/').trim_end_matches('/');
    let parts: Vec<&str> = body.split('/').collect();
    let mut folders = Vec::new();
    let mut prefix = String::new();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        if part.is_empty() || part.contains(['*', '?', '[', '{', '\\']) {
            break;
        }
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        folders.push(prefix.clone());
    }
    folders
}

/// Checks the lines of a list, for the settings page: a line that is not a valid pattern, a `!` line that can never
/// work (a line before it leaves out a folder above it; this looks at the first [`MAX_HINTED`] `!` lines and at
/// folders named without wildcards, and not at the presets), and a list that is too long.
pub fn check_lines(list: &[String]) -> Vec<LineProblem> {
    let mut problems = Vec::new();
    let mut builder = GitignoreBuilder::new("/");
    let mut hinted = 0;
    for (number, text) in split(list) {
        if number > MAX_LINES {
            problems.push(LineProblem {
                line: number,
                text: text.to_owned(),
                kind: LineProblemKind::TooMany,
            });
            break;
        }
        if is_noise(text) {
            continue;
        }
        let pattern = composed_str(text);
        if let Some(rest) = pattern.strip_prefix('!')
            && hinted < MAX_HINTED
        {
            hinted += 1;
            let folders = literal_folders(rest);
            if !folders.is_empty()
                && let Ok(before) = builder.build()
                && let Some(under) = folders
                    .into_iter()
                    .find(|folder| before.matched(Path::new(folder), true).is_ignore())
            {
                problems.push(LineProblem {
                    line: number,
                    text: text.to_owned(),
                    kind: LineProblemKind::NeverBroughtBack { under },
                });
            }
        }
        if has_unclosed_class(&pattern) {
            problems.push(LineProblem {
                line: number,
                text: text.to_owned(),
                kind: LineProblemKind::Invalid {
                    message: "a [ is never closed, so it matches nothing".to_owned(),
                },
            });
        } else if let Err(error) = builder.add_line(None, &pattern) {
            problems.push(LineProblem {
                line: number,
                text: text.to_owned(),
                kind: LineProblemKind::Invalid {
                    message: error.to_string(),
                },
            });
        }
        if problems.len() >= MAX_PROBLEMS {
            break;
        }
    }
    problems
}

/// At most this many problems are reported for a list: a pasted file of nonsense is one problem, not a thousand.
const MAX_PROBLEMS: usize = 100;

/// Which list a rule is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleList {
    /// A preset.
    Preset,
    /// The app-wide list.
    AppWide,
    /// The code folder's own list.
    Folder,
}

/// The line that decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Its list.
    pub list: RuleList,
    /// Its line in the list (none for a preset).
    pub line: Option<usize>,
    /// The pattern.
    pub pattern: String,
    /// The folder or file it matched: the path asked about, or a folder above it.
    pub at: PathBuf,
    /// A `!` line.
    pub brings_back: bool,
}

/// What decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Because {
    /// A line of a list or a preset.
    Rule(Rule),
    /// Something else the walk says: a name it skips, git, a type not chosen.
    Other(&'static str),
}

/// Why a path is left out or kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explanation {
    /// A crawl leaves it out.
    pub left_out: bool,
    /// What decided. None when nothing says anything about it.
    pub because: Option<Because>,
}

/// The last line of `lines` that says anything about `path`: with one line at a time, so the answer is the line git
/// would call the deciding one (the last that matches).
fn line_of<'a>(
    lines: &'a [Line],
    root: &Path,
    case_insensitive: bool,
    path: &Path,
    is_dir: bool,
) -> Option<&'a Line> {
    lines.iter().rev().find(|line| {
        compile(std::slice::from_ref(line), root, case_insensitive)
            .is_some_and(|one| !one.matched(path, is_dir).is_none())
    })
}

impl Plan {
    /// Which rule decides about `path` (a file or a folder), for the settings page: the line and its list, or what else
    /// the walk goes by (a name it skips, git, a type not chosen). A folder above that is left out decides for what is
    /// below it. None when `path` is in none of the chosen folders.
    ///
    /// Reads the disk the way a crawl does (a `.gitignore` is read, the file's kind is looked at), and costs a pass over
    /// the lines of the lists for each folder from the chosen one down: for the settings page, not for the watcher.
    pub fn explain(&self, path: &Path) -> Option<Explanation> {
        let root = &self.roots[self.owner(path)?];
        let run = RootRun::new(self, root);
        let relative = path.strip_prefix(&root.path).ok()?;
        let parts: Vec<_> = relative.components().collect();
        let case_insensitive = fsinfo::ignores_case(&root.path);
        let top = composed(&root.path).into_owned();
        let mut at = root.path.clone();
        let mut brought_back = None;
        for (index, part) in parts.iter().enumerate() {
            let last = index + 1 == parts.len();
            at.push(part);
            let is_dir = !last || lstat(&at).is_ok_and(|stat| stat.entry == Entry::Folder);
            let Some(name) = part.as_os_str().to_str() else {
                return Some(Explanation {
                    left_out: true,
                    because: Some(Because::Other("name isn't text")),
                });
            };
            if let Some(decider) = run.deciding(&at, is_dir) {
                let line = match decider.list {
                    RuleList::Preset => None,
                    RuleList::Folder => line_of(
                        &root.patterns,
                        &top,
                        case_insensitive,
                        &composed(&at),
                        is_dir,
                    ),
                    RuleList::AppWide => {
                        line_of(&root.app, &top, case_insensitive, &composed(&at), is_dir)
                    }
                };
                let rule = Rule {
                    list: decider.list,
                    line: line.map(|line| line.number),
                    pattern: line.map_or(decider.glob.clone(), |line| line.text.clone()),
                    at: at.clone(),
                    brings_back: !decider.ignore,
                };
                if decider.ignore {
                    return Some(Explanation {
                        left_out: true,
                        because: Some(Because::Rule(rule)),
                    });
                }
                if last {
                    brought_back = Some(rule);
                }
            }
            let other = if is_dir {
                match run.dir_verdict(&at, name) {
                    DirVerdict::Prune(reason) => Some(reason),
                    DirVerdict::Enter => None,
                }
            } else {
                match run.name_verdict(at.parent().unwrap_or(&root.path), &at, name) {
                    NameVerdict::Skip(reason) => Some(reason),
                    NameVerdict::OtherType => Some("other type"),
                    NameVerdict::Candidate(_) => None,
                }
            };
            if let Some(reason) = other {
                return Some(Explanation {
                    left_out: true,
                    because: Some(Because::Other(reason)),
                });
            }
        }
        Some(Explanation {
            left_out: false,
            because: brought_back.map(Because::Rule),
        })
    }
}
