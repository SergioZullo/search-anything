//! `NSString`'s path functions (`lastPathComponent`, `deletingLastPathComponent`, `pathComponents`, `pathExtension`) as
//! they answer for the paths this engine meets: slash-separated, absolute or not. Pinned against Swift in the tests and
//! by the differential run; the odd answers (a trailing slash is a component of its own, `"....a"` has an extension and
//! `"...a"` has none) are Foundation's.

/// `(path as NSString).pathComponents`: `"/a/b/c"` is `["/", "a", "b", "c"]`, and a trailing slash is a component.
pub fn components(path: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = Vec::new();
    if path.starts_with('/') {
        parts.push("/");
    }
    let names: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    parts.extend(names);
    if path.len() > 1 && path.ends_with('/') {
        parts.push("/");
    }
    parts
}

/// `lastPathComponent`: `"/a/b/"` is `"b"`, `"/"` is `"/"`.
pub fn last_component(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() { "" } else { "/" };
    }
    match trimmed.rfind('/') {
        Some(at) => &trimmed[at + 1..],
        None => trimmed,
    }
}

/// `deletingLastPathComponent`: `"/a/b/c.txt"` is `"/a/b"`, `"/a"` is `"/"`, `"a"` is `""`.
pub fn deleting_last_component(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() { "" } else { "/" }.to_owned();
    }
    match trimmed.rfind('/') {
        None => String::new(),
        Some(at) => {
            let parent = trimmed[..at].trim_end_matches('/');
            if parent.is_empty() {
                return "/".to_owned();
            }
            // Foundation also folds a run of slashes into one.
            let mut out = String::with_capacity(parent.len());
            for c in parent.chars() {
                if c != '/' || !out.ends_with('/') {
                    out.push(c);
                }
            }
            out
        }
    }
}

/// `pathExtension`: what follows the last dot of the last component, when there is a name before it.
pub fn extension(path: &str) -> &str {
    let name = last_component(path);
    let Some(dot) = name.rfind('.') else {
        return "";
    };
    let (before, ext) = (&name[..dot], &name[dot + 1..]);
    if ext.is_empty() || ext.contains(' ') {
        return "";
    }
    // ".ipynb" and "..x" are names without an extension; four dots in a row begin one.
    if before.bytes().all(|b| b == b'.') && before.len() < 3 {
        return "";
    }
    ext
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_component_matches_foundation() {
        assert_eq!(last_component("/a/b/c.txt"), "c.txt");
        assert_eq!(last_component("/a/b/"), "b");
        assert_eq!(last_component("/"), "/");
        assert_eq!(last_component(""), "");
        assert_eq!(last_component("a"), "a");
        assert_eq!(last_component("//a"), "a");
    }

    #[test]
    fn deleting_last_component_matches_foundation() {
        assert_eq!(deleting_last_component("/a/b/c.txt"), "/a/b");
        assert_eq!(deleting_last_component("/a//b"), "/a");
        assert_eq!(deleting_last_component("/a/b/"), "/a");
        assert_eq!(deleting_last_component("/"), "/");
        assert_eq!(deleting_last_component("//a"), "/");
        assert_eq!(deleting_last_component("//a/b"), "/a");
        assert_eq!(deleting_last_component("/a//b/c"), "/a/b");
        assert_eq!(deleting_last_component("/a"), "/");
        assert_eq!(deleting_last_component("a"), "");
        assert_eq!(deleting_last_component("a/b/c"), "a/b");
    }

    #[test]
    fn components_matches_foundation() {
        assert_eq!(components("/a/b/c.txt"), ["/", "a", "b", "c.txt"]);
        assert_eq!(components("/a/b/"), ["/", "a", "b", "/"]);
        assert_eq!(components("/"), ["/"]);
        assert_eq!(components("//"), ["/", "/"]);
        assert_eq!(components("a/b/c"), ["a", "b", "c"]);
        assert_eq!(components(""), Vec::<&str>::new());
    }

    #[test]
    fn extension_matches_foundation() {
        assert_eq!(extension("/a/b.tar.gz"), "gz");
        assert_eq!(extension("/a/b/.ipynb"), "");
        assert_eq!(extension("/a/b."), "");
        assert_eq!(extension("/a/..x"), "");
        assert_eq!(extension("/a/....a"), "a");
        assert_eq!(extension("/a/x.ipynb/"), "ipynb");
        assert_eq!(extension("/a/b..py"), "py");
        assert_eq!(extension("/a/b.c/d"), "");
        assert_eq!(extension("/a/a.b "), "");
    }
}
