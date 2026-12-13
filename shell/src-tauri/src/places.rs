//! Where RayDex keeps its data. The app has a data folder of its own on every system. DigUp's (a different app, with a real
//! index in it) is never written to: its Models folder is only read, at start, so that a model it holds can be linked or
//! copied into ours (`models::adopt_from`) instead of fetched twice.

use std::path::PathBuf;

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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
}
