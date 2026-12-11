//! Where Search Anything keeps its data, and which model files it uses. The app has a data folder of its own on every
//! system. DigUp's (a different app, with a real index in it) is never written to: its Models folder may be read, when it
//! holds the whole model and ours doesn't, so that the 865 MB aren't fetched twice.

use std::path::{Path, PathBuf};

/// What the data folders depend on besides the environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
    Linux,
}

impl Os {
    pub const fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// The environment's part in them. An empty value counts as unset.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub home: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
}

impl Env {
    pub fn current() -> Env {
        let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        Env { home: var("HOME"), local_app_data: var("LOCALAPPDATA"), xdg_data_home: var("XDG_DATA_HOME") }
    }
}

/// The folder an app of this name keeps its data in: `~/Library/Application Support/<mac>` on a Mac,
/// `%LOCALAPPDATA%\<mac>` on Windows (the same name), `$XDG_DATA_HOME/<linux>` on Linux. None when the environment
/// doesn't say where (no HOME).
fn data_folder_named(os: Os, env: &Env, name: &str, linux_name: &str) -> Option<PathBuf> {
    match os {
        Os::Mac => env.home.as_ref().map(|home| home.join("Library").join("Application Support").join(name)),
        Os::Windows => env.local_app_data.as_ref().map(|local| local.join(name)),
        Os::Linux => env
            .xdg_data_home
            .clone()
            .or_else(|| env.home.as_ref().map(|home| home.join(".local").join("share")))
            .map(|data| data.join(linux_name)),
    }
}

/// Search Anything's data folder.
pub fn data_folder(os: Os, env: &Env) -> Option<PathBuf> {
    data_folder_named(os, env, "Search Anything", "search-anything")
}

/// DigUp's data folder (only its Models may be looked at).
pub fn digup_folder(os: Os, env: &Env) -> Option<PathBuf> {
    data_folder_named(os, env, "DigUp", "digup")
}

/// The index when none is asked for. On a Mac `.noindex` keeps Spotlight out of it.
pub fn default_index(os: Os, env: &Env) -> Option<PathBuf> {
    let name = if os == Os::Mac { "index.noindex" } else { "index" };
    data_folder(os, env).map(|data| data.join(name))
}

/// The model files the helper needs (`ModelFiles.text` and `.media` in Sources/DigUpKit): one with each name, whole,
/// is a file that was checked before it got its name.
pub const MODEL_FILES: [&str; 2] = ["embeddinggemma-2-Q8_0.gguf", "mmproj-embeddinggemma-2-Q8_0.gguf"];

/// Which folder the helpers read the model from, and where a download goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Models {
    pub folder: PathBuf,
    /// DigUp's own folder, read as it is: nothing is downloaded, and nothing is ever written there.
    pub borrowed: bool,
}

/// Both files are in `folder`.
pub fn models_complete(folder: &Path) -> bool {
    MODEL_FILES.iter().all(|name| folder.join(name).is_file())
}

/// `--models` (taken as it is, and downloaded to if it lacks files), else ours when it has both files, else DigUp's when
/// it has both (read-only), else ours (the download goes there).
pub fn choose_models(given: Option<PathBuf>, ours: &Path, digup: Option<&Path>) -> Models {
    if let Some(folder) = given {
        return Models { folder, borrowed: false };
    }
    if !models_complete(ours) {
        if let Some(theirs) = digup.filter(|folder| models_complete(folder)) {
            return Models { folder: theirs.to_path_buf(), borrowed: true };
        }
    }
    Models { folder: ours.to_path_buf(), borrowed: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        Env {
            home: Some("/home/me".into()),
            local_app_data: Some(r"C:\Users\me\AppData\Local".into()),
            xdg_data_home: None,
        }
    }

    #[test]
    fn a_mac_keeps_its_data_in_application_support_and_hides_the_index_from_spotlight() {
        assert_eq!(data_folder(Os::Mac, &env()), Some("/home/me/Library/Application Support/Search Anything".into()));
        assert_eq!(default_index(Os::Mac, &env()),
                   Some("/home/me/Library/Application Support/Search Anything/index.noindex".into()));
    }

    #[test]
    fn windows_keeps_its_data_below_local_app_data() {
        let index = default_index(Os::Windows, &env()).unwrap();
        assert_eq!(index, Path::new(r"C:\Users\me\AppData\Local").join("Search Anything").join("index"));
    }

    #[test]
    fn linux_follows_xdg_data_home_and_falls_back_to_the_home_folders_local_share() {
        assert_eq!(default_index(Os::Linux, &env()), Some("/home/me/.local/share/search-anything/index".into()));
        let with = Env { xdg_data_home: Some("/data".into()), ..env() };
        assert_eq!(default_index(Os::Linux, &with), Some("/data/search-anything/index".into()));
    }

    #[test]
    fn no_home_means_no_default_rather_than_a_guess() {
        let none = Env::default();
        assert_eq!(default_index(Os::Mac, &none), None);
        assert_eq!(default_index(Os::Windows, &none), None);
        assert_eq!(default_index(Os::Linux, &none), None);
    }

    #[test]
    fn digups_folders_are_the_ones_the_old_app_uses() {
        assert_eq!(digup_folder(Os::Mac, &env()), Some("/home/me/Library/Application Support/DigUp".into()));
        assert_eq!(digup_folder(Os::Linux, &env()), Some("/home/me/.local/share/digup".into()));
        assert_eq!(digup_folder(Os::Windows, &env()), Some(Path::new(r"C:\Users\me\AppData\Local").join("DigUp")));
    }

    fn temp(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("search-anything-places-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn fill(folder: &Path, files: &[&str]) {
        for name in files {
            std::fs::write(folder.join(name), "x").unwrap();
        }
    }

    #[test]
    fn models_given_on_the_command_line_win() {
        let (ours, theirs, given) = (temp("a-ours"), temp("a-theirs"), temp("a-given"));
        fill(&ours, &MODEL_FILES);
        fill(&theirs, &MODEL_FILES);
        let chosen = choose_models(Some(given.clone()), &ours, Some(&theirs));
        assert_eq!(chosen, Models { folder: given, borrowed: false });
    }

    #[test]
    fn our_models_are_used_when_both_files_are_there() {
        let (ours, theirs) = (temp("b-ours"), temp("b-theirs"));
        fill(&ours, &MODEL_FILES);
        fill(&theirs, &MODEL_FILES);
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: ours, borrowed: false });
    }

    #[test]
    fn digups_models_are_borrowed_when_ours_are_not_all_there_and_its_are() {
        let (ours, theirs) = (temp("c-ours"), temp("c-theirs"));
        fill(&ours, &MODEL_FILES[..1]);
        fill(&theirs, &MODEL_FILES);
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: theirs, borrowed: true });
    }

    #[test]
    fn the_download_goes_to_our_folder_when_neither_has_both_files() {
        let (ours, theirs) = (temp("d-ours"), temp("d-theirs"));
        fill(&theirs, &MODEL_FILES[1..]);
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: ours.clone(), borrowed: false });
        assert_eq!(choose_models(None, &ours, None), Models { folder: ours, borrowed: false });
    }
}
