//! What the Mac knows about apps: where an app is by its bundle identifier, and which apps can open a file (the system's
//! own list, the one Finder's "Open With" shows). Elsewhere there is nothing to ask: no apps are listed.
//!
//! Every question here is a read-only query to NSWorkspace, NSBundle and NSURL. objc2 marks the classes that must be
//! used on the main thread (it asks for a `MainThreadMarker`), and none of these does, so they may be asked from any
//! thread; each is made inside an autorelease pool, which a thread of ours that AppKit didn't start doesn't have. No
//! `unsafe` is needed: objc2's bindings for them are safe.

use serde::Serialize;
use std::path::{Path, PathBuf};

/// The most apps `apps_for` gives: the list is for a menu.
pub const MOST_APPS: usize = 30;

/// An app that can open a file, as the pages get it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct App {
    /// Its bundle identifier ("com.apple.Preview"), or its path when it has none.
    pub id: String,
    pub name: String,
    /// Its bundle ("/System/Applications/Preview.app").
    pub path: String,
    /// `id` is one of ours (a code editor's, or a companion app's in editors.rs), not a bundle identifier: that is what
    /// "always use this app" keeps for the type, so that the choice survives the app being moved.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
}

impl App {
    /// An app's name as the Finder shows it: its folder's name without ".app".
    pub fn named_by(path: &Path) -> String {
        path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// The default first (the system's own choice for the file), the rest as the system lists them, each path once, at most
/// `MOST_APPS`. Cut here, before any bundle is opened to read its name and identifier: a file type with hundreds of apps
/// would otherwise load every one of their bundles for a menu of thirty.
pub fn ordered(default: Option<PathBuf>, others: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in default.into_iter().chain(others) {
        if paths.len() == MOST_APPS {
            break;
        }
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

#[cfg(target_os = "macos")]
mod system {
    use super::App;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSString, NSURL};
    use std::path::{Path, PathBuf};

    fn path_of(url: &NSURL) -> Option<PathBuf> {
        url.path().map(|path| PathBuf::from(path.to_string()))
    }

    fn url_of(path: &Path) -> Retained<NSURL> {
        NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
    }

    pub fn bundle_for_id(id: &str) -> Option<PathBuf> {
        autoreleasepool(|_| {
            let found = NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&NSString::from_str(id));
            found.and_then(|url| path_of(&url))
        })
    }

    pub fn executable_of(bundle: &Path) -> Option<PathBuf> {
        autoreleasepool(|_| NSBundle::bundleWithURL(&url_of(bundle)).and_then(|bundle| bundle.executableURL()).and_then(|url| path_of(&url)))
    }

    fn app_at(path: PathBuf) -> App {
        let id = autoreleasepool(|_| {
            NSBundle::bundleWithURL(&url_of(&path)).and_then(|bundle| bundle.bundleIdentifier()).map(|id| id.to_string())
        });
        App { id: id.unwrap_or_else(|| path.display().to_string()), name: App::named_by(&path), path: path.display().to_string(), own: false }
    }

    pub fn apps_for(file: &Path) -> Vec<App> {
        autoreleasepool(|_| {
            let workspace = NSWorkspace::sharedWorkspace();
            let url = url_of(file);
            let default = workspace.URLForApplicationToOpenURL(&url).and_then(|url| path_of(&url));
            let others = workspace.URLsForApplicationsToOpenURL(&url).iter().filter_map(|url| path_of(&url)).collect();
            super::ordered(default, others).into_iter().map(app_at).collect()
        })
    }
}

/// Where the app with this bundle identifier is, if it's installed.
#[cfg(target_os = "macos")]
pub fn bundle_for_id(id: &str) -> Option<PathBuf> {
    system::bundle_for_id(id)
}

#[cfg(not(target_os = "macos"))]
pub fn bundle_for_id(_id: &str) -> Option<PathBuf> {
    None
}

/// The program an app bundle is started by (its Info.plist's CFBundleExecutable), when the system can tell.
#[cfg(target_os = "macos")]
pub fn executable_of(bundle: &Path) -> Option<PathBuf> {
    system::executable_of(bundle)
}

#[cfg(not(target_os = "macos"))]
pub fn executable_of(_bundle: &Path) -> Option<PathBuf> {
    None
}

/// The apps the system can open `file` with, its default first; none on Windows and Linux.
#[cfg(target_os = "macos")]
pub fn apps_for(file: &Path) -> Vec<App> {
    system::apps_for(file)
}

#[cfg(not(target_os = "macos"))]
pub fn apps_for(_file: &Path) -> Vec<App> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> PathBuf {
        PathBuf::from(format!("/Applications/{name}.app"))
    }

    #[test]
    fn the_default_comes_first_and_every_app_once() {
        let apps = ordered(Some(app("Preview")), vec![app("Safari"), app("Preview"), app("Safari"), app("Xcode")]);
        assert_eq!(apps, [app("Preview"), app("Safari"), app("Xcode")]);
    }

    #[test]
    fn a_file_with_no_default_still_lists_the_others() {
        assert_eq!(ordered(None, vec![app("Safari")]), vec![app("Safari")]);
    }

    #[test]
    fn at_most_thirty_apps_are_kept_before_any_is_read() {
        let many: Vec<PathBuf> = (0..45).map(|number| app(&format!("App{number}"))).collect();
        let apps = ordered(None, many);
        assert_eq!(apps.len(), MOST_APPS);
        assert_eq!(apps[0], app("App0"));
        assert_eq!(apps[MOST_APPS - 1], app("App29"));
    }

    #[test]
    fn an_apps_name_is_its_folders_without_the_extension() {
        assert_eq!(App::named_by(Path::new("/Applications/Visual Studio Code.app")), "Visual Studio Code");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_knows_where_finder_is_and_which_apps_open_a_text_file() {
        assert_eq!(bundle_for_id("com.apple.finder"), Some(PathBuf::from("/System/Library/CoreServices/Finder.app")));
        assert_eq!(bundle_for_id("no.such.bundle.identifier"), None);
        let apps = apps_for(Path::new("/etc/hosts"));
        assert!(!apps.is_empty() && apps.len() <= MOST_APPS);
        assert!(apps.iter().all(|app| Path::new(&app.path).is_dir() && !app.name.is_empty()));
    }
}
