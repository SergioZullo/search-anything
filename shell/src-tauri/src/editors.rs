//! The editors a code result opens in, at its line (the Mac app's CodeEditors.swift). On Windows and Linux each is found
//! by its command-line program, on PATH or where its installer puts it. On a Mac they are found by bundle identifier
//! through the system (a Mac app started from the Finder has PATH=/usr/bin:/bin:/usr/sbin:/sbin, where none of them is),
//! and told the line by the program inside their bundle, which is how each takes it. Visual Studio Code's own
//! `vscode://file/…` links would need no program, but they ask for a confirmation each time.
//!
//! Every open is made in two steps, so that the first can be tested without starting anything: `plan` says which
//! program is run with which arguments, and `launch::start` runs it. Paths come from the index and may start with "-" or
//! hold spaces, quotes and newlines: they are only ever one argument of their own in an array, never text for a shell.

use crate::mac::{self, App};
use std::path::{Path, PathBuf};

/// How an editor is told the line.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    /// `-g path:line`: Visual Studio Code and the editors built on it.
    Goto,
    /// `path:line`: Zed, Sublime Text.
    Suffix,
    /// `-nLINE path`: Notepad++.
    DashN,
    /// `+LINE path`: gedit.
    Plus,
    /// `--line LINE path`: JetBrains' IDEs.
    LineFlag,
    /// `-l LINE path`: Xcode's `xed`.
    Xed,
}

/// How an editor is started on a Mac, from its bundle.
#[derive(Clone, Copy, Debug)]
enum MacStart {
    /// A program inside the bundle (the first of these that is there), told the line in the editor's form.
    Inside(&'static [&'static str]),
    /// The program the bundle itself starts by (JetBrains' launcher is named after the IDE, in each version's own way).
    Executable,
    /// A program of the system's, which finds the app itself: Xcode's `/usr/bin/xed`.
    System(&'static str),
    /// A link the app handles (`<scheme>://open?url=file://<path>&line=<line>`), for apps with no command line.
    Link(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct MacApp {
    /// Its bundle identifiers (an app and its other editions).
    bundles: &'static [&'static str],
    start: MacStart,
}

pub struct Editor {
    pub id: &'static str,
    pub name: &'static str,
    /// Its program's names, looked for on PATH (and in Flatpak's and Snap's folders on Linux).
    programs: &'static [&'static str],
    /// Where its installers put the program on Windows when it may not be on PATH: below %LOCALAPPDATA% or
    /// %ProgramFiles%.
    windows: &'static [&'static str],
    form: Form,
    /// On a Mac.
    mac: Option<MacApp>,
}

impl PartialEq for Editor {
    fn eq(&self, other: &Editor) -> bool {
        self.id == other.id
    }
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Editor({})", self.id)
    }
}

/// The order is the order of "the first one installed" (Settings' default); new ones go at the end.
pub const EDITORS: &[Editor] = &[
    Editor { id: "vscode", name: "Visual Studio Code", programs: &["code", "com.visualstudio.code"],
             windows: &["Programs/Microsoft VS Code/bin/code.cmd", "Microsoft VS Code/bin/code.cmd"], form: Form::Goto,
             mac: Some(MacApp { bundles: &["com.microsoft.VSCode"], start: MacStart::Inside(&["Contents/Resources/app/bin/code"]) }) },
    Editor { id: "cursor", name: "Cursor", programs: &["cursor"],
             windows: &["Programs/cursor/resources/app/bin/cursor.cmd"], form: Form::Goto,
             mac: Some(MacApp { bundles: &["com.todesktop.230313mzl4w4u92"], start: MacStart::Inside(&["Contents/Resources/app/bin/cursor"]) }) },
    Editor { id: "windsurf", name: "Windsurf", programs: &["windsurf"], windows: &["Programs/Windsurf/bin/windsurf.cmd"],
             form: Form::Goto,
             mac: Some(MacApp { bundles: &["com.exafunction.windsurf"], start: MacStart::Inside(&["Contents/Resources/app/bin/windsurf"]) }) },
    Editor { id: "vscodium", name: "VSCodium", programs: &["codium", "com.vscodium.codium"],
             windows: &["Programs/VSCodium/bin/codium.cmd", "VSCodium/bin/codium.cmd"], form: Form::Goto,
             mac: Some(MacApp { bundles: &["com.vscodium"], start: MacStart::Inside(&["Contents/Resources/app/bin/codium"]) }) },
    Editor { id: "zed", name: "Zed", programs: &["zed", "zeditor", "dev.zed.Zed"], windows: &["Programs/Zed/bin/zed.exe"],
             form: Form::Suffix,
             mac: Some(MacApp { bundles: &["dev.zed.Zed"], start: MacStart::Inside(&["Contents/MacOS/cli"]) }) },
    Editor { id: "sublime", name: "Sublime Text", programs: &["subl", "com.sublimetext.three"],
             windows: &["Sublime Text/subl.exe", "Sublime Text 3/subl.exe"], form: Form::Suffix,
             mac: Some(MacApp { bundles: &["com.sublimetext.4", "com.sublimetext.3"],
                                start: MacStart::Inside(&["Contents/SharedSupport/bin/subl"]) }) },
    Editor { id: "notepad++", name: "Notepad++", programs: &["notepad++"], windows: &["Notepad++/notepad++.exe"],
             form: Form::DashN, mac: None },
    Editor { id: "gedit", name: "gedit", programs: &["gedit", "org.gnome.gedit"], windows: &[], form: Form::Plus, mac: None },
    Editor { id: "idea", name: "IntelliJ IDEA", programs: &["idea", "idea64"], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.intellij", "com.jetbrains.intellij.ce"], start: MacStart::Executable }) },
    Editor { id: "pycharm", name: "PyCharm", programs: &["pycharm", "pycharm64"], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.pycharm", "com.jetbrains.pycharm.ce"], start: MacStart::Executable }) },
    Editor { id: "webstorm", name: "WebStorm", programs: &["webstorm", "webstorm64"], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.WebStorm"], start: MacStart::Executable }) },
    Editor { id: "goland", name: "GoLand", programs: &["goland", "goland64"], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.goland"], start: MacStart::Executable }) },
    Editor { id: "clion", name: "CLion", programs: &["clion", "clion64"], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.CLion"], start: MacStart::Executable }) },
    Editor { id: "rustrover", name: "RustRover", programs: &["rustrover", "rustrover64"], windows: &[],
             form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.rustrover"], start: MacStart::Executable }) },
    Editor { id: "rider", name: "Rider", programs: &["rider", "rider64"], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.rider"], start: MacStart::Executable }) },
    // Added for the Mac (the Swift app's list, and Xcode): they have no program to look for elsewhere.
    Editor { id: "vscode-insiders", name: "VS Code Insiders", programs: &[], windows: &[], form: Form::Goto,
             mac: Some(MacApp { bundles: &["com.microsoft.VSCodeInsiders"],
                                start: MacStart::Inside(&["Contents/Resources/app/bin/code-insiders", "Contents/Resources/app/bin/code"]) }) },
    Editor { id: "zed-preview", name: "Zed Preview", programs: &[], windows: &[], form: Form::Suffix,
             mac: Some(MacApp { bundles: &["dev.zed.Zed-Preview"], start: MacStart::Inside(&["Contents/MacOS/cli"]) }) },
    Editor { id: "phpstorm", name: "PhpStorm", programs: &[], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.PhpStorm"], start: MacStart::Executable }) },
    Editor { id: "rubymine", name: "RubyMine", programs: &[], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.jetbrains.rubymine"], start: MacStart::Executable }) },
    Editor { id: "androidstudio", name: "Android Studio", programs: &[], windows: &[], form: Form::LineFlag,
             mac: Some(MacApp { bundles: &["com.google.android.studio"], start: MacStart::Executable }) },
    Editor { id: "xcode", name: "Xcode", programs: &[], windows: &[], form: Form::Xed,
             mac: Some(MacApp { bundles: &["com.apple.dt.Xcode"], start: MacStart::System("/usr/bin/xed") }) },
    Editor { id: "bbedit", name: "BBEdit", programs: &[], windows: &[], form: Form::Suffix,
             mac: Some(MacApp { bundles: &["com.barebones.bbedit"], start: MacStart::Link("x-bbedit") }) },
    Editor { id: "textmate", name: "TextMate", programs: &[], windows: &[], form: Form::Suffix,
             mac: Some(MacApp { bundles: &["com.macromates.TextMate"], start: MacStart::Link("txmt") }) },
];

/// An app that opens some file types but is not a code editor: it is never among Settings' code editors and never the
/// "first installed editor" code opens in. Found by bundle identifier (a Mac), opened with `open -a`, no line. Another
/// app is added to the table the same way.
pub struct Companion {
    pub id: &'static str,
    pub name: &'static str,
    /// Its bundle identifier.
    bundle: &'static str,
    /// The extensions it gets its own "Open in" action for (lowercase).
    direct: &'static [&'static str],
    /// The extensions it is offered for only inside "Open With".
    also: &'static [&'static str],
}

pub const COMPANIONS: &[Companion] = &[Companion {
    id: "eazymd",
    name: "EazyMD",
    bundle: "dev.eazymd.app",
    direct: &["md", "markdown", "mdown", "mdwn", "mdx"],
    also: &["txt", "text", "csv", "tsv"],
}];

impl Companion {
    fn offered_for(&self, path: &str) -> bool {
        crate::settings::extension_of(path).is_some_and(|key| self.direct.contains(&key.as_str()) || self.also.contains(&key.as_str()))
    }

    fn direct_for(&self, path: &str) -> bool {
        crate::settings::extension_of(path).is_some_and(|key| self.direct.contains(&key.as_str()))
    }

    /// As the pages get it: its id, its name, its bundle.
    fn app(&self, bundle: PathBuf) -> App {
        App { id: self.id.to_string(), name: self.name.to_string(), path: bundle.display().to_string(), own: true }
    }
}

/// Where a companion app is, when it's installed (by bundle identifier, never by a fixed path).
pub fn companion_bundle(id: &str, bundle_for: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    COMPANIONS.iter().find(|companion| companion.id == id).and_then(|companion| bundle_for(companion.bundle))
}

/// The companion that has its own action for this file (Markdown: "Open in EazyMD"), when it's installed.
pub fn direct_app(path: &str, bundle_for: &dyn Fn(&str) -> Option<PathBuf>) -> Option<App> {
    COMPANIONS.iter().filter(|companion| companion.direct_for(path)).find_map(|companion| Some(companion.app(bundle_for(companion.bundle)?)))
}

/// `apps` (the system's list for `path`) with the installed companions offered for it, each once: one the system lists
/// already keeps its place and takes the companion's id (what "always use this app" stores).
pub fn with_companions(mut apps: Vec<App>, path: &str, bundle_for: &dyn Fn(&str) -> Option<PathBuf>) -> Vec<App> {
    for companion in COMPANIONS.iter().filter(|companion| companion.offered_for(path)) {
        let Some(bundle) = bundle_for(companion.bundle) else { continue };
        let there = bundle.display().to_string();
        match apps.iter_mut().find(|app| app.path == there) {
            Some(listed) => {
                listed.id = companion.id.to_string();
                listed.own = true;
            }
            None => apps.push(companion.app(bundle)),
        }
    }
    apps
}

/// `apps` with the code editors found on this computer, for a code file (the editors Settings lists): one the system
/// lists already keeps its place and takes the editor's id (an editor is opened at the line by its own program, and
/// "always use this app" keeps the id); the others come after. On Windows and Linux the system lists nothing, so these
/// are all there is.
pub fn with_editors(mut apps: Vec<App>, installed: &[Found]) -> Vec<App> {
    for found in installed {
        let place = match &found.place {
            Place::Bundle(path) | Place::Program(path) => path.display().to_string(),
        };
        match apps.iter_mut().find(|app| app.path == place) {
            Some(listed) => {
                listed.id = found.editor.id.to_string();
                listed.own = true;
            }
            None => apps.push(App { id: found.editor.id.into(), name: found.editor.name.into(), path: place, own: true }),
        }
    }
    apps
}

/// A path as an argument that can't be taken for an option.
fn operand(path: &str) -> String {
    if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_string()
    }
}

/// `path` as a URL's path: everything but letters, digits and `-._~/` as %XX, so that no space, quote, newline, `&` or
/// `#` of a file name ends a part of the link early.
fn percent_encoded(path: &str) -> String {
    let mut text = String::new();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            text.push(byte as char);
        } else {
            text.push_str(&format!("%{byte:02X}"));
        }
    }
    text
}

/// What to run: a program and its arguments, one array entry per argument.
#[derive(Clone, Debug, PartialEq)]
pub struct Start {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// The system's `open`, with the app named: it opens the file in that app, at its start. A path that starts with "-"
/// is made relative so that it isn't an option.
const OPEN: &str = "/usr/bin/open";

fn open_in_app(bundle: &Path, path: &str) -> Start {
    Start { program: OPEN.into(), args: vec!["-a".into(), bundle.display().to_string(), operand(path)] }
}

impl Editor {
    /// Its program, when it's installed: in `folders` (`program_folders()`), or where its installer puts it.
    fn program(&self, folders: &[PathBuf]) -> Option<PathBuf> {
        if let Some(found) = self.programs.iter().find_map(|name| find(name, folders)) {
            return Some(found);
        }
        if cfg!(windows) {
            let bases: Vec<PathBuf> = ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"]
                .iter()
                .filter_map(|variable| std::env::var_os(variable).map(PathBuf::from))
                .collect();
            return self.windows.iter().flat_map(|below| bases.iter().map(move |base| base.join(below))).find(|path| path.is_file());
        }
        None
    }

    /// What its program is given to open `path` at `line` (from 1).
    fn arguments(&self, path: &str, line: u32) -> Vec<String> {
        let path = operand(path);
        match self.form {
            Form::Goto => vec!["-g".into(), format!("{path}:{line}")],
            Form::Suffix => vec![format!("{path}:{line}")],
            Form::DashN => vec![format!("-n{line}"), path],
            Form::Plus => vec![format!("+{line}"), path],
            Form::LineFlag => vec!["--line".into(), line.to_string(), path],
            Form::Xed => vec!["-l".into(), line.to_string(), path],
        }
    }
}

/// Where an installed editor was found.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// Its command-line program (Windows, Linux).
    Program(PathBuf),
    /// Its app bundle (a Mac).
    Bundle(PathBuf),
}

/// An editor that's installed.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub editor: &'static Editor,
    pub place: Place,
}

impl Found {
    /// What to run to open `path` at `line` (from 1), or at its start when there's none. A bundle whose program isn't
    /// there (an edition that lacks it) just opens the file in the app.
    pub fn plan(&self, path: &str, line: Option<u32>) -> Start {
        match &self.place {
            Place::Program(program) => {
                let args = match line {
                    Some(line) => self.editor.arguments(path, line),
                    None => vec![operand(path)],
                };
                Start { program: program.clone(), args }
            }
            Place::Bundle(bundle) => self.plan_in(bundle, path, line).unwrap_or_else(|| open_in_app(bundle, path)),
        }
    }

    fn plan_in(&self, bundle: &Path, path: &str, line: Option<u32>) -> Option<Start> {
        let line = line?;
        let start = self.editor.mac?.start;
        let program = match start {
            MacStart::Inside(names) => names.iter().map(|name| bundle.join(name)).find(|program| runnable(program))?,
            MacStart::Executable => bundle_executable(bundle).filter(|program| runnable(program))?,
            MacStart::System(program) => Some(PathBuf::from(program)).filter(|program| runnable(program))?,
            MacStart::Link(scheme) => {
                let link = format!("{scheme}://open?url=file://{}&line={line}", percent_encoded(path));
                return Some(Start { program: OPEN.into(), args: vec![link] });
            }
        };
        Some(Start { program, args: self.editor.arguments(path, line) })
    }

    /// Opens `path` (at `line`, if there is one) without waiting for the editor.
    pub fn open(&self, path: &str, line: Option<u32>) -> std::io::Result<()> {
        let plan = self.plan(path, line);
        crate::launch::start(&plan.program, &plan.args)
    }
}

/// The program a bundle starts by: what the system says (Info.plist's CFBundleExecutable) when that is there, else the
/// only file in Contents/MacOS.
fn bundle_executable(bundle: &Path) -> Option<PathBuf> {
    if let Some(program) = mac::executable_of(bundle).filter(|program| runnable(program)) {
        return Some(program);
    }
    let mut files = std::fs::read_dir(bundle.join("Contents/MacOS")).ok()?.filter_map(Result::ok).map(|entry| entry.path());
    let (first, second) = (files.next(), files.next());
    first.filter(|_| second.is_none())
}

/// The editors installed, in the list's order.
pub fn installed() -> Vec<Found> {
    if cfg!(target_os = "macos") {
        found_by_bundle(&mac::bundle_for_id)
    } else {
        installed_in(&program_folders())
    }
}

fn installed_in(folders: &[PathBuf]) -> Vec<Found> {
    EDITORS
        .iter()
        .filter_map(|editor| editor.program(folders).map(|program| Found { editor, place: Place::Program(program) }))
        .collect()
}

/// On a Mac: the editors whose bundle identifier `bundle_for` finds, in the list's order.
fn found_by_bundle(bundle_for: &dyn Fn(&str) -> Option<PathBuf>) -> Vec<Found> {
    EDITORS
        .iter()
        .filter_map(|editor| {
            let bundle = editor.mac?.bundles.iter().find_map(|id| bundle_for(id))?;
            Some(Found { editor, place: Place::Bundle(bundle) })
        })
        .collect()
}

/// The editor code opens in: the one chosen (`choice`: an id) if it's installed, else the first installed; none for
/// "default" (the file's default app) or when none is.
pub fn chosen(choice: &str) -> Option<Found> {
    chosen_of(choice, installed())
}

fn chosen_of(choice: &str, mut found: Vec<Found>) -> Option<Found> {
    if choice == "default" {
        return None;
    }
    let at = found.iter().position(|found| found.editor.id == choice).unwrap_or(0);
    (!found.is_empty()).then(|| found.swap_remove(at))
}

/// One way to open a file, tried in the order `ways` gives.
#[derive(Clone, Debug, PartialEq)]
pub enum Way {
    Editor(Found),
    /// An app's bundle (a Mac).
    App(PathBuf),
    /// The system's default for the file.
    System,
}

/// What `open_path` and `open_code` try, in order, for a file with this extension: the app chosen for the type (`choice`,
/// an editor's id or an app's bundle; skipped when it's gone), then for code (`code_editor`: Settings' choice) the
/// editor chosen, then the system's default, which is always last. A companion app's id (`eazymd`) is looked up by
/// `bundle_for`; one that is gone is skipped like any app.
pub fn ways(choice: Option<&str>, code_editor: Option<&str>, installed: &[Found], app_is_there: &dyn Fn(&Path) -> bool,
            bundle_for: &dyn Fn(&str) -> Option<PathBuf>) -> Vec<Way> {
    let mut ways = Vec::new();
    if let Some(choice) = choice {
        if let Some(found) = installed.iter().find(|found| found.editor.id == choice) {
            ways.push(Way::Editor(found.clone()));
        } else if let Some(bundle) = companion_bundle(choice, bundle_for) {
            ways.push(Way::App(bundle));
        } else if app_is_there(Path::new(choice)) {
            ways.push(Way::App(PathBuf::from(choice)));
        }
    }
    if let Some(found) = code_editor.and_then(|choice| chosen_of(choice, installed.to_vec())) {
        ways.push(Way::Editor(found));
    }
    ways.dedup();
    ways.push(Way::System);
    ways
}

/// An app bundle that is still there.
pub fn app_is_there(path: &Path) -> bool {
    cfg!(target_os = "macos") && path.extension().is_some_and(|extension| extension == "app") && path.is_dir()
}

/// Starts a way other than `Way::System` (the caller's: it needs the app's handle).
pub fn start(way: &Way, path: &str, line: Option<u32>) -> std::io::Result<()> {
    match way {
        Way::Editor(found) => found.open(path, line),
        Way::App(bundle) => {
            let plan = open_in_app(bundle, path);
            // `open -a` that fails (the app is gone, it can't open this) says so by its exit code.
            crate::launch::start_checked(&plan.program, &plan.args)
        }
        Way::System => Ok(()),
    }
}

/// What "Open With" opens a file with.
#[derive(Debug, PartialEq)]
pub enum Target {
    Editor(Found),
    App(PathBuf),
}

/// `app` from a page: the id of an installed editor, or the id or the path of one of `apps` (what `apps_for` gave for
/// this file). Anything else is refused: it is never run. An app that is an installed editor opens as that editor, at
/// the line.
pub fn resolve_app(app: &str, installed: &[Found], apps: &[App]) -> Option<Target> {
    if let Some(found) = installed.iter().find(|found| found.editor.id == app) {
        return Some(Target::Editor(found.clone()));
    }
    let listed = apps.iter().find(|listed| listed.id == app || listed.path == app)?;
    let bundle = PathBuf::from(&listed.path);
    match installed.iter().find(|found| found.place == Place::Bundle(bundle.clone())) {
        Some(found) => Some(Target::Editor(found.clone())),
        None => Some(Target::App(bundle)),
    }
}

/// Whether a page may make `app` the choice for a file type: the id of an installed code editor or companion app, or an app
/// the system lists for a file of that type (`listed`, from `apps_for` on a file of the type). An app folder found on disk
/// is not enough: this is what gets run when a file of that type is opened.
pub fn may_choose(app: &str, installed: &[Found], listed: &[App], bundle_for: &dyn Fn(&str) -> Option<PathBuf>) -> bool {
    installed.iter().any(|found| found.editor.id == app)
        || companion_bundle(app, bundle_for).is_some()
        || listed.iter().any(|listed| listed.id == app || listed.path == app)
}

/// Opens `path` the way `target` says.
pub fn open_target(target: &Target, path: &str, line: Option<u32>) -> std::io::Result<()> {
    match target {
        Target::Editor(found) => found.open(path, line),
        Target::App(bundle) => start(&Way::App(bundle.clone()), path, line),
    }
}

/// Where programs are: PATH, and on Linux the folders a desktop session's PATH may lack (~/.local/bin, Snap's,
/// Flatpak's).
pub fn program_folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    if cfg!(target_os = "linux") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            folders.push(home.join(".local/bin"));
            folders.push(home.join(".local/share/flatpak/exports/bin"));
        }
        folders.push("/snap/bin".into());
        folders.push("/var/lib/flatpak/exports/bin".into());
    }
    folders
}

/// `name` as a program in one of `folders` (with Windows' .exe, .cmd and .bat).
pub fn find(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"].iter().map(|extension| format!("{name}.{extension}")).collect()
    } else {
        vec![name.to_string()]
    };
    folders.iter().flat_map(|folder| names.iter().map(move |name| folder.join(name))).find(|path| runnable(path))
}

#[cfg(unix)]
fn runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runnable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(id: &str) -> &'static Editor {
        EDITORS.iter().find(|editor| editor.id == id).unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("search-anything-editors-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A program file the system would run.
    #[cfg(unix)]
    fn program_at(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn found(id: &str, place: Place) -> Found {
        Found { editor: editor(id), place }
    }

    #[test]
    fn each_editor_is_told_the_line_its_way() {
        let path = "/home/me/code/my app/main.rs";
        assert_eq!(editor("vscode").arguments(path, 12), ["-g", "/home/me/code/my app/main.rs:12"]);
        assert_eq!(editor("zed").arguments(path, 12), ["/home/me/code/my app/main.rs:12"]);
        assert_eq!(editor("sublime").arguments(path, 1), ["/home/me/code/my app/main.rs:1"]);
        assert_eq!(editor("notepad++").arguments(path, 7), ["-n7", path]);
        assert_eq!(editor("gedit").arguments(path, 7), ["+7", path]);
        assert_eq!(editor("pycharm").arguments(path, 7), ["--line", "7", path]);
        assert_eq!(editor("rider").arguments(path, 7), ["--line", "7", path]);
        assert_eq!(editor("xcode").arguments(path, 7), ["-l", "7", path]);
    }

    #[test]
    fn a_path_is_one_argument_whatever_is_in_it() {
        let hostile = ["-x", "--line", "-n5 evil", "a b/c.rs", "it's \"quoted\"", "two\nlines.rs", "$(touch x)", "semi;colon"];
        for editor in EDITORS {
            for path in hostile {
                let args = editor.arguments(path, 3);
                let safe = if path.starts_with('-') { format!("./{path}") } else { path.to_string() };
                assert!(args.iter().any(|arg| arg.contains(&safe)), "{} lost {path:?}: {args:?}", editor.id);
                // Nothing that starts with "-" came from the path.
                assert!(args.iter().filter(|arg| arg.starts_with('-')).all(|arg| ["-g", "--line", "-l"].contains(&arg.as_str()) || arg.starts_with("-n")),
                        "{} {path:?}: {args:?}", editor.id);
                assert_eq!(args.iter().filter(|arg| arg.contains(&safe)).count(), 1, "{} {path:?}", editor.id);
            }
        }
    }

    #[test]
    fn a_path_that_starts_with_a_dash_is_made_relative_so_it_is_no_option() {
        assert_eq!(editor("pycharm").arguments("-x", 2), ["--line", "2", "./-x"]);
        assert_eq!(editor("gedit").arguments("-x", 2), ["+2", "./-x"]);
        assert_eq!(editor("zed").arguments("-x", 2), ["./-x:2"]);
    }

    #[test]
    fn ids_and_bundle_identifiers_are_unique() {
        let mut ids: Vec<&str> = EDITORS.iter().map(|editor| editor.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), EDITORS.len());
        let mut bundles: Vec<&str> = EDITORS.iter().filter_map(|editor| editor.mac).flat_map(|mac| mac.bundles.iter().copied()).collect();
        let count = bundles.len();
        bundles.sort();
        bundles.dedup();
        assert_eq!(bundles.len(), count);
    }

    #[test]
    fn the_editors_the_mac_app_lists_are_all_here() {
        // Sources/DigUpApp/CodeEditors.swift's bundle identifiers, and Rider.
        let swift = ["dev.zed.Zed", "dev.zed.Zed-Preview", "com.todesktop.230313mzl4w4u92", "com.microsoft.VSCode",
                     "com.microsoft.VSCodeInsiders", "com.exafunction.windsurf", "com.vscodium", "com.sublimetext.4",
                     "com.sublimetext.3", "com.jetbrains.pycharm", "com.jetbrains.pycharm.ce", "com.jetbrains.intellij",
                     "com.jetbrains.intellij.ce", "com.jetbrains.WebStorm", "com.jetbrains.CLion", "com.jetbrains.goland",
                     "com.jetbrains.rustrover", "com.jetbrains.PhpStorm", "com.jetbrains.rubymine",
                     "com.google.android.studio", "com.apple.dt.Xcode", "com.barebones.bbedit", "com.macromates.TextMate",
                     "com.jetbrains.rider"];
        let known: Vec<&str> = EDITORS.iter().filter_map(|editor| editor.mac).flat_map(|mac| mac.bundles.iter().copied()).collect();
        for id in swift {
            assert!(known.contains(&id), "{id} is missing");
        }
    }

    #[cfg(unix)]
    #[test]
    fn found_on_path_and_chosen() {
        let folder = temp("path");
        for name in ["subl", "codium"] {
            program_at(&folder.join(name));
        }
        std::fs::write(folder.join("zed"), "not runnable").unwrap();
        let folders = [folder.clone()];
        assert_eq!(editor("sublime").program(&folders), Some(folder.join("subl")));
        assert_eq!(editor("zed").program(&folders), None);
        let ids = |choice: &str| chosen_of(choice, installed_in(&folders)).map(|found| found.editor.id);
        // The first installed in the list's order, unless another installed one is chosen.
        assert_eq!(ids(""), Some("vscodium"));
        assert_eq!(ids("sublime"), Some("sublime"));
        assert_eq!(ids("zed"), Some("vscodium"));
        assert_eq!(ids("default"), None);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_mac_finds_editors_by_bundle_identifier_whatever_its_path_is() {
        let installed = |id: &str| match id {
            "com.microsoft.VSCode" => Some(PathBuf::from("/Applications/Visual Studio Code.app")),
            "com.jetbrains.rider" => Some(PathBuf::from("/Applications/Rider.app")),
            "com.jetbrains.WebStorm" => Some(PathBuf::from("/Applications/WebStorm.app")),
            "com.apple.dt.Xcode" => Some(PathBuf::from("/Applications/Xcode.app")),
            "com.jetbrains.pycharm.ce" => Some(PathBuf::from("/Applications/PyCharm CE.app")),
            _ => None,
        };
        let found = found_by_bundle(&installed);
        let ids: Vec<&str> = found.iter().map(|found| found.editor.id).collect();
        assert_eq!(ids, ["vscode", "pycharm", "webstorm", "rider", "xcode"]);
        assert_eq!(found[1].place, Place::Bundle("/Applications/PyCharm CE.app".into()));
    }

    #[cfg(unix)]
    #[test]
    fn vs_code_is_started_by_the_program_in_its_bundle() {
        let bundle = temp("vscode").join("Visual Studio Code.app");
        program_at(&bundle.join("Contents/Resources/app/bin/code"));
        let plan = found("vscode", Place::Bundle(bundle.clone())).plan("/Users/me/my code/main.rs", Some(12));
        assert_eq!(plan, Start { program: bundle.join("Contents/Resources/app/bin/code"),
                                 args: vec!["-g".into(), "/Users/me/my code/main.rs:12".into()] });
    }

    #[cfg(unix)]
    #[test]
    fn a_jetbrains_ide_is_started_by_its_bundles_own_program() {
        // No Info.plist here, and a program named differently from the bundle, so that only the bundle's one program tells.
        let bundle = temp("rider").join("Some IDE.app");
        program_at(&bundle.join("Contents/MacOS/launcher"));
        let plan = found("rider", Place::Bundle(bundle.clone())).plan("/Users/me/a.cs", Some(7));
        assert_eq!(plan, Start { program: bundle.join("Contents/MacOS/launcher"),
                                 args: vec!["--line".into(), "7".into(), "/Users/me/a.cs".into()] });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn xcode_is_started_by_xed_with_a_dash_l() {
        let plan = found("xcode", Place::Bundle("/Applications/Xcode.app".into())).plan("/Users/me/a.swift", Some(9));
        assert_eq!(plan, Start { program: "/usr/bin/xed".into(), args: vec!["-l".into(), "9".into(), "/Users/me/a.swift".into()] });
    }

    #[cfg(unix)]
    #[test]
    fn zed_and_sublime_take_path_and_line_from_their_bundles() {
        let folder = temp("zed");
        let (zed, sublime) = (folder.join("Zed.app"), folder.join("Sublime Text.app"));
        program_at(&zed.join("Contents/MacOS/cli"));
        program_at(&sublime.join("Contents/SharedSupport/bin/subl"));
        assert_eq!(found("zed", Place::Bundle(zed.clone())).plan("/a b.rs", Some(3)),
                   Start { program: zed.join("Contents/MacOS/cli"), args: vec!["/a b.rs:3".into()] });
        assert_eq!(found("sublime", Place::Bundle(sublime.clone())).plan("/a.rs", Some(1)),
                   Start { program: sublime.join("Contents/SharedSupport/bin/subl"), args: vec!["/a.rs:1".into()] });
    }

    #[test]
    fn an_app_with_no_command_line_is_given_a_link_with_the_path_escaped() {
        let plan = found("textmate", Place::Bundle("/Applications/TextMate.app".into())).plan("/Users/me/a b&c#d.rs", Some(4));
        assert_eq!(plan, Start { program: OPEN.into(),
                                 args: vec!["txmt://open?url=file:///Users/me/a%20b%26c%23d.rs&line=4".into()] });
    }

    #[test]
    fn a_bundle_without_its_program_or_a_line_just_opens_the_file_in_the_app() {
        let bundle = PathBuf::from("/nowhere/Visual Studio Code.app");
        let plain = Start { program: OPEN.into(), args: vec!["-a".into(), bundle.display().to_string(), "/Users/me/a.rs".into()] };
        assert_eq!(found("vscode", Place::Bundle(bundle.clone())).plan("/Users/me/a.rs", Some(5)), plain);
        assert_eq!(found("vscode", Place::Bundle(bundle)).plan("/Users/me/a.rs", None), plain);
    }

    #[test]
    fn a_hostile_path_stays_one_argument_of_open() {
        let bundle = PathBuf::from("/nowhere/X.app");
        for path in ["-W", "a b", "it's \"q\"", "line\nbreak"] {
            let plan = found("textmate", Place::Bundle(bundle.clone())).plan(path, None);
            assert_eq!(plan.args.len(), 3, "{path:?}");
            assert_eq!(plan.args[2], if path.starts_with('-') { format!("./{path}") } else { path.to_string() });
        }
    }

    #[test]
    fn a_program_found_on_path_with_no_line_is_given_the_path_alone() {
        let plan = found("gedit", Place::Program("/usr/bin/gedit".into())).plan("-n", None);
        assert_eq!(plan.args, ["./-n"]);
    }

    fn no_bundle(_: &str) -> Option<PathBuf> {
        None
    }

    fn there(_: &Path) -> bool {
        true
    }

    fn gone(_: &Path) -> bool {
        false
    }

    fn installed_two() -> Vec<Found> {
        vec![found("vscode", Place::Bundle("/Applications/VS Code.app".into())), found("rider", Place::Bundle("/Applications/Rider.app".into()))]
    }

    #[test]
    fn a_file_opens_in_the_app_chosen_for_its_type_then_the_chosen_editor_then_the_system() {
        let ways = ways(Some("/Applications/Preview.app"), Some("rider"), &installed_two(), &there, &no_bundle);
        assert_eq!(ways, [Way::App("/Applications/Preview.app".into()), Way::Editor(installed_two()[1].clone()), Way::System]);
    }

    #[test]
    fn an_editor_chosen_for_the_type_comes_before_the_code_editor() {
        let ways = ways(Some("rider"), Some("vscode"), &installed_two(), &gone, &no_bundle);
        assert_eq!(ways, [Way::Editor(installed_two()[1].clone()), Way::Editor(installed_two()[0].clone()), Way::System]);
    }

    #[test]
    fn a_chosen_app_that_has_gone_is_skipped_not_failed() {
        assert_eq!(ways(Some("/Applications/Gone.app"), Some("rider"), &installed_two(), &gone, &no_bundle),
                   [Way::Editor(installed_two()[1].clone()), Way::System]);
        assert_eq!(ways(Some("/Applications/Gone.app"), None, &installed_two(), &gone, &no_bundle), [Way::System]);
    }

    #[test]
    fn with_no_choice_a_file_opens_in_the_system_default_and_code_in_the_first_editor() {
        assert_eq!(ways(None, None, &installed_two(), &there, &no_bundle), [Way::System]);
        assert_eq!(ways(None, Some(""), &installed_two(), &there, &no_bundle), [Way::Editor(installed_two()[0].clone()), Way::System]);
        assert_eq!(ways(None, Some("default"), &installed_two(), &there, &no_bundle), [Way::System]);
        assert_eq!(ways(None, Some("rider"), &[], &there, &no_bundle), [Way::System]);
    }

    #[test]
    fn the_same_way_is_not_tried_twice() {
        assert_eq!(ways(Some("rider"), Some("rider"), &installed_two(), &gone, &no_bundle),
                   [Way::Editor(installed_two()[1].clone()), Way::System]);
    }

    fn listed() -> Vec<App> {
        vec![
            App { id: "com.apple.Preview".into(), name: "Preview".into(), path: "/System/Applications/Preview.app".into(), own: false },
            App { id: "com.jetbrains.rider".into(), name: "Rider".into(), path: "/Applications/Rider.app".into(), own: false },
        ]
    }

    #[test]
    fn open_with_refuses_an_app_nobody_listed() {
        let installed = installed_two();
        for unknown in ["/bin/sh", "/Applications/Evil.app", "rm", "", "../Preview.app", "com.apple.Safari", "xcode"] {
            assert_eq!(resolve_app(unknown, &installed, &listed()), None, "{unknown:?}");
        }
    }

    #[test]
    fn open_with_takes_an_installed_editors_id_or_a_listed_apps_id_or_path() {
        let installed = installed_two();
        assert_eq!(resolve_app("vscode", &installed, &[]), Some(Target::Editor(installed[0].clone())));
        let preview = Some(Target::App("/System/Applications/Preview.app".into()));
        assert_eq!(resolve_app("com.apple.Preview", &installed, &listed()), preview);
        assert_eq!(resolve_app("/System/Applications/Preview.app", &installed, &listed()), preview);
    }

    #[test]
    fn a_listed_app_that_is_an_installed_editor_opens_as_that_editor() {
        let installed = installed_two();
        assert_eq!(resolve_app("com.jetbrains.rider", &installed, &listed()), Some(Target::Editor(installed[1].clone())));
    }

    #[test]
    fn a_type_may_be_given_an_installed_editor_a_companion_or_a_listed_app_and_nothing_else() {
        let installed = installed_two();
        let found = |id: &str| (id == "dev.eazymd.app").then(|| PathBuf::from("/Applications/EazyMD.app"));
        let none = |_: &str| None;
        assert!(may_choose("vscode", &installed, &[], &none));
        assert!(may_choose("eazymd", &[], &[], &found));
        assert!(!may_choose("eazymd", &[], &[], &none), "a companion that isn't installed");
        assert!(may_choose("com.apple.Preview", &[], &listed(), &none));
        assert!(may_choose("/Applications/Preview.app", &[], &listed(), &none) || listed().iter().all(|app| app.path != "/Applications/Preview.app"));
        // An app folder that is on disk but that the system doesn't list for this type is not a choice.
        assert!(!may_choose("/Applications/Evil.app", &installed, &listed(), &none));
        assert!(!may_choose("/System/Applications/Calculator.app", &[], &[], &none));
    }

    #[test]
    fn code_editors_are_added_to_the_list_for_a_code_file_each_once() {
        // Rider is listed by the system already (and keeps its place, taking its editor id); VS Code is not.
        let merged = with_editors(listed(), &installed_two());
        assert_eq!(ids(&merged), ["com.apple.Preview", "rider", "vscode"]);
        assert!(merged[1].own && merged[2].own && !merged[0].own);
        assert_eq!(merged[2].path, "/Applications/VS Code.app");
    }

    #[test]
    fn a_list_with_no_editors_is_as_it_was() {
        assert_eq!(with_editors(listed(), &[]), listed());
    }

    fn eazymd_installed(id: &str) -> Option<PathBuf> {
        (id == "dev.eazymd.app").then(|| PathBuf::from("/Applications/EazyMD.app"))
    }

    fn ids(apps: &[App]) -> Vec<&str> {
        apps.iter().map(|app| app.id.as_str()).collect()
    }

    #[test]
    fn eazymd_is_found_by_bundle_identifier_and_not_found_when_absent() {
        assert_eq!(companion_bundle("eazymd", &eazymd_installed), Some(PathBuf::from("/Applications/EazyMD.app")));
        assert_eq!(companion_bundle("eazymd", &no_bundle), None);
        assert_eq!(direct_app("/n/a.md", &no_bundle), None);
        assert_eq!(with_companions(listed(), "/n/a.md", &no_bundle), listed());
    }

    #[test]
    fn eazymd_has_its_own_action_for_markdown_in_any_case_and_only_in_open_with_for_text_and_csv() {
        for path in ["/n/a.md", "/n/a.MDX", "/n/a.markdown", "/n/a.mdown", "/n/a.mdwn"] {
            assert_eq!(direct_app(path, &eazymd_installed).map(|app| app.id), Some("eazymd".to_string()), "{path}");
        }
        for path in ["/n/a.txt", "/n/a.csv", "/n/a.TSV", "/n/a.cs"] {
            assert_eq!(direct_app(path, &eazymd_installed), None, "{path}");
        }
        assert!(ids(&with_companions(listed(), "/n/a.txt", &eazymd_installed)).contains(&"eazymd"));
        assert!(ids(&with_companions(listed(), "/n/a.csv", &eazymd_installed)).contains(&"eazymd"));
    }

    #[test]
    fn eazymd_is_offered_for_md_and_mdx_but_not_for_cs() {
        assert!(ids(&with_companions(listed(), "/n/a.md", &eazymd_installed)).contains(&"eazymd"));
        assert!(ids(&with_companions(listed(), "/n/b.MDX", &eazymd_installed)).contains(&"eazymd"));
        assert!(!ids(&with_companions(listed(), "/n/c.cs", &eazymd_installed)).contains(&"eazymd"));
    }

    #[test]
    fn eazymd_is_listed_once_even_when_the_system_lists_it_too() {
        let mut system = listed();
        system.insert(1, App { id: "dev.eazymd.app".into(), name: "EazyMD".into(), path: "/Applications/EazyMD.app".into(), own: false });
        let merged = with_companions(system, "/n/a.md", &eazymd_installed);
        assert_eq!(ids(&merged), ["com.apple.Preview", "eazymd", "com.jetbrains.rider"]);
    }

    #[test]
    fn eazymd_is_not_a_code_editor() {
        assert!(EDITORS.iter().all(|editor| editor.id != "eazymd"));
        assert!(EDITORS.iter().filter_map(|editor| editor.mac).flat_map(|mac| mac.bundles.iter()).all(|bundle| *bundle != "dev.eazymd.app"));
        assert!(found_by_bundle(&eazymd_installed).is_empty());
        assert!(chosen_of("eazymd", found_by_bundle(&eazymd_installed)).is_none());
    }

    #[test]
    fn open_with_takes_eazymd_by_its_id_and_opens_it_with_open_dash_a_and_no_line() {
        let apps = with_companions(listed(), "/n/a.md", &eazymd_installed);
        assert_eq!(resolve_app("eazymd", &installed_two(), &apps), Some(Target::App("/Applications/EazyMD.app".into())));
        // Not offered for this file, so not run.
        assert_eq!(resolve_app("eazymd", &installed_two(), &with_companions(listed(), "/n/a.cs", &eazymd_installed)), None);
        let Some(Target::App(bundle)) = resolve_app("eazymd", &installed_two(), &apps) else { panic!("not resolved") };
        assert_eq!(open_in_app(&bundle, "-odd.md"),
                   Start { program: OPEN.into(), args: vec!["-a".into(), "/Applications/EazyMD.app".into(), "./-odd.md".into()] });
    }

    #[test]
    fn a_type_that_always_opens_in_eazymd_does_so_while_it_is_there_and_falls_back_when_it_is_gone() {
        assert_eq!(ways(Some("eazymd"), None, &[], &gone, &eazymd_installed), [Way::App("/Applications/EazyMD.app".into()), Way::System]);
        assert_eq!(ways(Some("eazymd"), None, &[], &gone, &no_bundle), [Way::System]);
        // A code file's editor is not displaced by it.
        assert_eq!(ways(Some("eazymd"), Some("rider"), &installed_two(), &gone, &no_bundle), [Way::Editor(installed_two()[1].clone()), Way::System]);
    }

    /// What this computer has, found the way the app finds it: run by hand under a Finder's PATH,
    /// `PATH=/usr/bin:/bin:/usr/sbin:/sbin <test binary> --ignored --nocapture`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "reads this Mac's apps; run by hand"]
    fn which_editors_this_mac_has() {
        println!("PATH={}", std::env::var("PATH").unwrap_or_default());
        println!("(on a Mac the editors are found by bundle identifier; PATH isn't read)");
        for found in installed() {
            let plan = found.plan("/tmp/example file.rs", Some(3));
            println!("found {} ({}): {:?}\n    would run: {} {:?} (program there: {})", found.editor.id, found.editor.name,
                     found.place, plan.program.display(), plan.args, plan.program.exists());
        }
    }
}
