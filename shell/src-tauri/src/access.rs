//! Whether a chosen folder can be read, and why not: the system refusing is told apart from a folder that is gone, because
//! the first has a way out (the person allows it in System Settings) and the second has not.
//!
//! Only folders the person chose or added are ever asked about. Reading a protected folder (Documents, Desktop,
//! Downloads, a removable disk) makes macOS ask the person for it, so a folder nobody picked is never opened here.

use serde_json::{json, Value};
use std::io::ErrorKind;
use std::path::Path;

/// What opening a folder to list it gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Readable,
    /// The system said no (EPERM or EACCES on the folder itself): a privacy setting, or the folder's own permissions.
    Refused,
    /// Not there (a disk that isn't connected, a folder that was removed), or not a folder.
    Missing,
    /// Anything else (an input or output error).
    Unreadable,
}

impl Access {
    pub fn name(self) -> &'static str {
        match self {
            Access::Readable => "readable",
            Access::Refused => "refused",
            Access::Missing => "missing",
            Access::Unreadable => "unreadable",
        }
    }
}

/// How an error from listing a folder is told: Rust's `PermissionDenied` is both EPERM (what macOS answers when the
/// privacy setting says no) and EACCES (the folder's own mode).
pub fn of_error(kind: ErrorKind) -> Access {
    match kind {
        ErrorKind::PermissionDenied => Access::Refused,
        ErrorKind::NotFound | ErrorKind::NotADirectory => Access::Missing,
        _ => Access::Unreadable,
    }
}

/// Opens `folder` to list it (nothing is read from it).
pub fn probe(folder: &Path) -> Access {
    match std::fs::read_dir(folder) {
        Ok(_) => Access::Readable,
        Err(error) => of_error(error.kind()),
    }
}

/// System Settings, Privacy & Security, Files & Folders: where Documents, Desktop, Downloads, removable and network
/// volumes are allowed per app.
pub const FILES_AND_FOLDERS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";
/// … Full Disk Access: for what Files & Folders doesn't list (the rest of the disk).
pub const FULL_DISK: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

/// The pane that lets `folder` be read: Files & Folders for the places macOS asks about one folder at a time (Documents,
/// Desktop and Downloads of a home folder, other volumes), Full Disk Access for everything else. None off a Mac.
pub fn pane_for(folder: &str) -> Option<&'static str> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let normal = folder.replace('\\', "/");
    let asked_one_by_one = normal.starts_with("/Volumes/")
        || normal.strip_prefix("/Users/").is_some_and(|rest| {
            let mut parts = rest.splitn(3, '/');
            let (_user, place) = (parts.next(), parts.next());
            matches!(place, Some("Documents" | "Desktop" | "Downloads"))
        });
    Some(if asked_one_by_one {
        FILES_AND_FOLDERS
    } else {
        FULL_DISK
    })
}

/// What Settings and setup are told of each folder: `[{folder, state, pane}]`, `pane` only for a refused one.
pub fn report(folders: &[String]) -> Vec<Value> {
    folders
        .iter()
        .map(|folder| {
            let access = probe(Path::new(folder));
            json!({
                "folder": folder,
                "state": access.name(),
                "pane": (access == Access::Refused).then(|| pane_for(folder)).flatten(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let folder =
            std::env::temp_dir().join(format!("digup-access-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Whether this process can't list a folder whose mode is 000 (root can; then there is nothing to refuse).
    #[cfg(unix)]
    fn mode_000_is_refused(folder: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::read_dir(folder).is_err()
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_permission_is_refused_not_missing() {
        use std::os::unix::fs::PermissionsExt;
        let folder = scratch("refused");
        if mode_000_is_refused(&folder) {
            assert_eq!(probe(&folder), Access::Refused);
        }
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_folder_that_can_be_listed_is_readable() {
        let folder = scratch("readable");
        assert_eq!(probe(&folder), Access::Readable);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_folder_that_is_gone_is_missing_not_refused() {
        let folder = scratch("gone");
        let path = folder.join("not-there");
        assert_eq!(probe(&path), Access::Missing);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_file_is_not_a_folder_that_can_be_listed() {
        let folder = scratch("file");
        let file = folder.join("note.txt");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(probe(&file), Access::Missing);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn both_permission_errnos_are_a_refusal() {
        // EPERM (macOS's privacy answer) and EACCES (the folder's mode) are the same kind to Rust.
        assert_eq!(
            of_error(std::io::Error::from_raw_os_error(1).kind()),
            Access::Refused
        );
        assert_eq!(
            of_error(std::io::Error::from_raw_os_error(13).kind()),
            Access::Refused
        );
        assert_eq!(
            of_error(std::io::Error::from_raw_os_error(5).kind()),
            Access::Unreadable
        );
    }

    #[test]
    fn the_report_names_a_pane_only_for_a_refused_folder() {
        let folder = scratch("report");
        let readable = folder.display().to_string();
        let report = report(&[readable]);
        assert_eq!(report[0]["state"], "readable");
        assert!(report[0]["pane"].is_null());
        let _ = std::fs::remove_dir_all(folder);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn documents_desktop_downloads_and_volumes_are_files_and_folders_the_rest_is_full_disk() {
        for folder in [
            "/Users/ann/Documents",
            "/Users/ann/Desktop/work",
            "/Users/ann/Downloads",
            "/Volumes/Backup/notes",
        ] {
            assert_eq!(pane_for(folder), Some(FILES_AND_FOLDERS), "{folder}");
        }
        for folder in [
            "/Users/ann/Library/Mail",
            "/Users/ann/Documentsold",
            "/Users/ann",
            "/opt/shared",
        ] {
            assert_eq!(pane_for(folder), Some(FULL_DISK), "{folder}");
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn there_is_no_pane_to_open_off_a_mac() {
        assert_eq!(pane_for("/home/ann/Documents"), None);
    }
}
