//! The pictures of PDF pages for the previews (`search-service`'s `render` op): a page of a file the Rust engine reads,
//! made by the PDF reader (`docworker::run_render`), kept as a JPEG file in `<index>/previews`, and answered with its path
//! as Swift's render op does (`{"image": path}`; the shell lets the web view read that folder and nothing else).
//!
//! What is kept is bounded in count and bytes, and the files that are let go are deleted, so the folder never outgrows the
//! numbers below. The folder is emptied of earlier files the first time it is used in a run: they belong to a process that
//! has ended, and nothing refers to them.

use crate::docworker::{self, Config};
use crate::error::{Error, Result};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The pictures kept at most: as many as the panel and the window keep paths of (`RENDER_LIMIT` in shell/ui/results.js).
pub const MAX_PICTURES: usize = 256;

/// The bytes of pictures kept at most. A page of text is 135 KB at 2048 pixels, 46 KB at 1024 and 6 KB at 300 (measured,
/// DECISIONS.md), so 64 MiB holds 256 pictures of any of those many times over; the oldest go first.
pub const MAX_PICTURE_BYTES: u64 = 64 << 20;

/// The side of a picture when none is asked for (Swift's `SearchService.render`).
const DEFAULT_PIXELS: u32 = 1024;

/// What was made for one question: the file, the page and the size, and when the PDF last changed (a changed file is a
/// new picture).
#[derive(PartialEq, Eq)]
struct Key {
    path: String,
    modified: Option<std::time::SystemTime>,
    length: u64,
    page: u32,
    pixels: u32,
}

/// The pictures made in this run.
pub struct Pictures {
    folder: PathBuf,
    kept: VecDeque<(Key, PathBuf, u64)>,
    bytes: u64,
    swept: bool,
    made: u64,
    reader: Config,
}

impl Pictures {
    /// Pictures that go into `folder` (made when the first is) and are made by the reader `reader` names.
    pub fn new(folder: PathBuf, reader: Config) -> Pictures {
        Pictures {
            folder,
            kept: VecDeque::new(),
            bytes: 0,
            swept: false,
            made: 0,
            reader,
        }
    }

    /// Whose reader makes them (for tests).
    pub fn with_reader(mut self, reader: Config) -> Pictures {
        self.reader = reader;
        self
    }

    /// The path of the picture of page `request["loc"]` (from 1, the first if there is none) of `request["path"]`, at
    /// `request["pixels"]` (32 to 2048, 1024 if there is none), made now if it is not kept. `Err` says why there is none.
    ///
    /// Only a file inside `roots` (and not inside `skipped`) is read, and `roots` must be known: `None` refuses, as a service
    /// that has not been told its folders yet has nothing it may read. The path is resolved first (`..` and links), the roots
    /// likewise, and compared by components, so `/a/Docs2` is not in `/a/Docs`. `cancel` is asked while the reader runs.
    pub fn of(
        &mut self,
        request: &serde_json::Value,
        roots: Option<&[String]>,
        skipped: &[String],
        cancel: &dyn Fn() -> bool,
    ) -> Result<String> {
        let words = |text: &str| Error::Usage(text.to_owned());
        if request["kind"].as_str() != Some("pdf") {
            return Err(words("this engine makes pictures of PDF pages only"));
        }
        let path = request["path"]
            .as_str()
            .ok_or_else(|| words("which file?"))?;
        let page = match request["loc"].as_f64() {
            None => 1,
            Some(n) if n >= 1.0 && n <= f64::from(u32::MAX) => n as u32,
            Some(_) => return Err(words("no such page")),
        };
        let pixels = request["pixels"]
            .as_u64()
            .map_or(DEFAULT_PIXELS, |n| u32::try_from(n).unwrap_or(u32::MAX))
            .clamp(docworker::RENDER_PIXELS_MIN, docworker::RENDER_PIXELS_MAX);
        let roots = roots.ok_or_else(|| words("the folders searched are not known yet"))?;
        let (canonical, file) = open_inside(path, roots, skipped)?;
        let path = canonical.to_string_lossy().into_owned();
        let path = path.as_str();
        let meta = file.metadata().map_err(|e| Error::io("the PDF", e))?;
        if meta.len() > docworker::MAX_PDF_FILE_BYTES {
            return Err(words("unreadable: the file is too large"));
        }
        let key = Key {
            path: path.to_owned(),
            modified: meta.modified().ok(),
            length: meta.len(),
            page,
            pixels,
        };
        if let Some(at) = self
            .kept
            .iter()
            .position(|(k, file, _)| *k == key && file.is_file())
        {
            // A hit moves to the newest place, so what goes first is what nobody looked at lately.
            let entry = self.kept.remove(at);
            let Some(entry) = entry else {
                return Err(words("the picture is gone"));
            };
            let shown = entry.1.display().to_string();
            self.kept.push_back(entry);
            return Ok(shown);
        }
        let pdfium = docworker::pdfium_dir().ok_or_else(|| words("PDFium is not installed"))?;
        let jpeg = docworker::run_render(
            &self.reader,
            file,
            &pdfium,
            page,
            pixels,
            docworker::RENDER_MEMORY_CAP,
            cancel,
        )
        .map_err(Error::Usage)?;
        let made = self.write(&jpeg)?;
        self.keep(key, made.clone(), jpeg.len() as u64);
        Ok(made.display().to_string())
    }

    fn write(&mut self, jpeg: &[u8]) -> Result<PathBuf> {
        std::fs::create_dir_all(&self.folder).map_err(|e| Error::io("the previews folder", e))?;
        if !self.swept {
            self.swept = true;
            sweep(&self.folder);
        }
        self.made += 1;
        let file = self.folder.join(format!("pdf-{}.jpg", self.made));
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
            .map_err(|e| Error::io("a page's picture", e))?;
        if let Err(e) = out.write_all(jpeg).and_then(|()| out.flush()) {
            drop(out);
            let _ = std::fs::remove_file(&file);
            return Err(Error::io("a page's picture", e));
        }
        Ok(file)
    }

    fn keep(&mut self, key: Key, file: PathBuf, bytes: u64) {
        self.kept.push_back((key, file, bytes));
        self.bytes += bytes;
        // The newest picture stays even when it alone is over the bytes: it was just asked for.
        while self.kept.len() > 1
            && (self.kept.len() > MAX_PICTURES || self.bytes > MAX_PICTURE_BYTES)
        {
            if let Some((_, old, size)) = self.kept.pop_front() {
                let _ = std::fs::remove_file(old);
                self.bytes = self.bytes.saturating_sub(size);
            }
        }
    }

    /// How many pictures and how many bytes are kept (for tests).
    pub fn kept(&self) -> (usize, u64) {
        (self.kept.len(), self.bytes)
    }
}

/// Removes the pictures an earlier run left (only the files this module names).
/// The file at `path`, opened for reading and checked to be one of the person's folders' own: the path is resolved
/// (`..`, links), must lie inside one of `roots` and none of `skipped` by path components, and is opened as that resolved
/// path without following a link, without waiting for a writer (a named pipe would otherwise hold the service) and
/// read-only. What was opened must be a regular file and the very file the resolved path names (device and inode).
fn open_inside(
    path: &str,
    roots: &[String],
    skipped: &[String],
) -> Result<(PathBuf, std::fs::File)> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let outside = || Error::Usage("that file is not in the folders searched".into());
    let canonical = std::fs::canonicalize(path).map_err(|e| Error::io("the PDF", e))?;
    let resolved = |list: &[String]| -> Vec<PathBuf> {
        list.iter()
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .collect()
    };
    let skipped = resolved(skipped);
    let inside = resolved(roots).iter().any(|root| {
        canonical.starts_with(root)
            && !skipped
                .iter()
                .any(|skip| skip.starts_with(root) && canonical.starts_with(skip))
    });
    if !inside {
        return Err(outside());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&canonical)
        .map_err(|e| Error::io("the PDF", e))?;
    let opened = file.metadata().map_err(|e| Error::io("the PDF", e))?;
    if !opened.is_file() {
        return Err(Error::Usage("unreadable: not a regular file".into()));
    }
    let named = std::fs::symlink_metadata(&canonical).map_err(|e| Error::io("the PDF", e))?;
    if (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
        return Err(outside());
    }
    Ok((canonical, file))
}

fn sweep(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("pdf-") && name.ends_with(".jpg") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pictures(folder: &Path) -> Pictures {
        Pictures::new(folder.to_path_buf(), Config::this_program())
    }

    #[test]
    fn a_kind_other_than_pdf_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let said = pictures(folder.path())
            .of(
                &serde_json::json!({"kind": "video", "path": "/x.mp4"}),
                None,
                &[],
                &|| false,
            )
            .unwrap_err()
            .to_string();
        assert!(said.contains("PDF pages only"), "{said}");
    }

    #[test]
    fn the_oldest_pictures_go_first_and_their_files_with_them() {
        let folder = tempfile::tempdir().unwrap();
        let mut p = pictures(folder.path());
        for n in 0..(MAX_PICTURES + 3) {
            let file = p.write(b"x").unwrap();
            p.keep(
                Key {
                    path: n.to_string(),
                    modified: None,
                    length: 0,
                    page: 1,
                    pixels: 32,
                },
                file,
                1,
            );
        }
        assert_eq!(p.kept().0, MAX_PICTURES);
        assert_eq!(
            std::fs::read_dir(folder.path()).unwrap().count(),
            MAX_PICTURES
        );
    }

    #[test]
    fn pictures_past_the_byte_limit_are_let_go_but_the_newest_stays() {
        let folder = tempfile::tempdir().unwrap();
        let mut p = pictures(folder.path());
        for n in 0..3 {
            let file = p.write(b"x").unwrap();
            p.keep(
                Key {
                    path: n.to_string(),
                    modified: None,
                    length: 0,
                    page: 1,
                    pixels: 32,
                },
                file,
                MAX_PICTURE_BYTES / 2 + 1,
            );
        }
        assert_eq!(p.kept().0, 1);
    }

    #[test]
    fn the_first_use_sweeps_what_an_earlier_run_left() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("pdf-9.jpg"), b"old").unwrap();
        std::fs::write(folder.path().join("keep.txt"), b"not ours").unwrap();
        let mut p = pictures(folder.path());
        p.write(b"new").unwrap();
        assert!(!folder.path().join("pdf-9.jpg").exists());
        assert!(folder.path().join("keep.txt").exists());
    }
}
