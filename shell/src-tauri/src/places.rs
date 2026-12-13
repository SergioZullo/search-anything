//! Where RayDex keeps its data, and which model files it uses. The app has a data folder of its own on every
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

/// RayDex's data folder.
pub fn data_folder(os: Os, env: &Env) -> Option<PathBuf> {
    data_folder_named(os, env, "RayDex", "raydex")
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

/// The name of the file the app leaves in its own models folder when the person has made a choice about the models there
/// (switched one, deleted one): the folder is theirs from then on, empty or not.
pub const CHOSEN_MARK: &str = ".chosen";

/// Our folder has been used for the search model: a search half in it, whole (by size), or a part of one, or the mark of a
/// choice. DigUp's is not looked at again then, however much of ours is gone since. The descriptions' model, a stray
/// `.DS_Store` and the like don't count: they say nothing about which folder the search model is read from.
fn has_been_used(folder: &Path) -> bool {
    if folder.join(CHOSEN_MARK).is_file() {
        return true;
    }
    crate::models::SEARCH_HALVES.into_iter().map(crate::models::pin).any(|pin| {
        crate::models::present(folder, pin).is_some() || folder.join(format!("{}.part", pin.file)).is_file()
    })
}

/// Leaves the mark of a choice in `ours` (made if it isn't there).
pub fn mark_chosen(ours: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(ours)?;
    std::fs::write(ours.join(CHOSEN_MARK), b"")
}

/// `--models` (taken as it is, and downloaded to if it lacks files), else ours when it has both files, else DigUp's when
/// it has both (read-only) and ours has never been used, else ours (the download goes there). Ours is not given up for
/// DigUp's because a file of it was deleted: the person's own folder stays theirs.
pub fn choose_models(given: Option<PathBuf>, ours: &Path, digup: Option<&Path>) -> Models {
    if let Some(folder) = given {
        return Models { folder, borrowed: false };
    }
    if !models_complete(ours) && !has_been_used(ours) {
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
        assert_eq!(data_folder(Os::Mac, &env()), Some("/home/me/Library/Application Support/RayDex".into()));
        assert_eq!(default_index(Os::Mac, &env()),
                   Some("/home/me/Library/Application Support/RayDex/index.noindex".into()));
    }

    #[test]
    fn windows_keeps_its_data_below_local_app_data() {
        let index = default_index(Os::Windows, &env()).unwrap();
        assert_eq!(index, Path::new(r"C:\Users\me\AppData\Local").join("RayDex").join("index"));
    }

    #[test]
    fn linux_follows_xdg_data_home_and_falls_back_to_the_home_folders_local_share() {
        assert_eq!(default_index(Os::Linux, &env()), Some("/home/me/.local/share/raydex/index".into()));
        let with = Env { xdg_data_home: Some("/data".into()), ..env() };
        assert_eq!(default_index(Os::Linux, &with), Some("/data/raydex/index".into()));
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

    /// The files, each as long as the pinned model of that name (sparse): whole by size, as `has_been_used` looks.
    fn fill(folder: &Path, files: &[&str]) {
        for name in files {
            let bytes = crate::models::TABLE.iter().find(|pin| pin.file == *name).map_or(1, |pin| pin.bytes);
            std::fs::File::create(folder.join(name)).unwrap().set_len(bytes).unwrap();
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
        fill(&theirs, &MODEL_FILES);
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: theirs, borrowed: true });
    }

    #[test]
    fn a_half_deleted_from_ours_does_not_hand_the_folder_to_digup() {
        // Own folder complete and DigUp's complete; the pictures half is deleted from ours and the app starts again.
        let (ours, theirs) = (temp("e-ours"), temp("e-theirs"));
        fill(&ours, &MODEL_FILES);
        fill(&theirs, &MODEL_FILES);
        std::fs::remove_file(ours.join(MODEL_FILES[1])).unwrap();
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: ours.clone(), borrowed: false });
        // Both deleted: the mark of the choice keeps it ours.
        std::fs::remove_file(ours.join(MODEL_FILES[0])).unwrap();
        mark_chosen(&ours).unwrap();
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: ours, borrowed: false });
    }

    #[test]
    fn a_borrowing_install_stays_borrowing_whatever_else_is_in_ours() {
        let (ours, theirs) = (temp("g-ours"), temp("g-theirs"));
        fill(&theirs, &MODEL_FILES);
        // The descriptions' model (an earlier version put it in ours), a dotfile, a temporary copy: none is the search model.
        std::fs::write(ours.join(".DS_Store"), "x").unwrap();
        fill(&ours, &["Qwen3.5-2B-Q4_K_M.gguf"]);
        std::fs::write(ours.join("Qwen3.5-2B-Q4_K_M.gguf.part"), "x").unwrap();
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: theirs, borrowed: true });
    }

    #[test]
    fn a_part_of_a_download_in_ours_keeps_it_ours() {
        let (ours, theirs) = (temp("f-ours"), temp("f-theirs"));
        fill(&theirs, &MODEL_FILES);
        std::fs::write(ours.join("embeddinggemma-2-Q8_0.gguf.part"), b"x").unwrap();
        assert!(!choose_models(None, &ours, Some(&theirs)).borrowed);
    }

    #[test]
    fn the_download_goes_to_our_folder_when_neither_has_both_files() {
        let (ours, theirs) = (temp("d-ours"), temp("d-theirs"));
        fill(&theirs, &MODEL_FILES[1..]);
        assert_eq!(choose_models(None, &ours, Some(&theirs)), Models { folder: ours.clone(), borrowed: false });
        assert_eq!(choose_models(None, &ours, None), Models { folder: ours, borrowed: false });
    }
}
