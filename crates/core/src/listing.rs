use crate::{IoCtx, Result};
use serde::Serialize;
use std::{cmp::Ordering, path::Path, path::PathBuf, time::SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dir,
    File,
    Link,
    /// A Git submodule seen in a past tree.
    Submodule,
    Other,
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
    /// True for directories and for links that lead to one.
    pub enterable: bool,
    pub size: u64,
    #[serde(skip)]
    pub modified: Option<SystemTime>,
    pub hidden: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SortKey {
    Name,
    Size,
    Modified,
    Type,
}

pub fn list(dir: &Path) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for item in std::fs::read_dir(dir).at(dir)? {
        let Ok(item) = item else { continue };
        // One unreadable entry must not hide the rest of the folder.
        let Ok(meta) = item.metadata() else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        let path = item.path();
        let ft = meta.file_type();
        let kind = if ft.is_symlink() {
            Kind::Link
        } else if ft.is_dir() {
            Kind::Dir
        } else if ft.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        out.push(Entry {
            enterable: kind == Kind::Dir || (kind == Kind::Link && path.is_dir()),
            hidden: is_hidden(&name, &meta),
            size: if kind == Kind::File { meta.len() } else { 0 },
            modified: meta.modified().ok(),
            name,
            path,
            kind,
        });
    }
    Ok(out)
}

#[cfg(windows)]
fn is_hidden(name: &str, meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    name.starts_with('.') || meta.file_attributes() & HIDDEN != 0
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _: &std::fs::Metadata) -> bool {
    name.starts_with('.')
}

/// Folders first, then the key, with the name breaking ties.
pub fn sort(entries: &mut [Entry], key: SortKey, descending: bool) {
    entries.sort_by(|a, b| {
        let by_key = match key {
            SortKey::Name => natural_cmp(&a.name, &b.name),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Type => extension(&a.name).cmp(&extension(&b.name)),
        };
        let by_key = if descending { by_key.reverse() } else { by_key };
        b.enterable.cmp(&a.enterable).then(by_key).then_with(|| natural_cmp(&a.name, &b.name))
    });
}

pub fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_lowercase(),
        _ => String::new(),
    }
}

/// Orders `img2` before `img10`, ignoring case.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (n, m) = (digits(&mut x), digits(&mut y));
                let ord = n.len().cmp(&m.len()).then_with(|| n.cmp(&m));
                if ord.is_ne() {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = c.to_lowercase().cmp(d.to_lowercase());
                if ord.is_ne() {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Takes a run of digits without its leading zeros, so length compares value.
fn digits(it: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut s = String::new();
    while let Some(c) = it.next_if(char::is_ascii_digit) {
        if !(s.is_empty() && c == '0') {
            s.push(c);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_sort_by_value() {
        let mut v = ["b", "img10", "img2", "IMG1", "a"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a", "b", "IMG1", "img2", "img10"]);
    }

    #[test]
    fn leading_zeros_do_not_make_distinct_names_equal() {
        assert_ne!(natural_cmp("a01", "a1"), Ordering::Equal);
    }

    #[test]
    fn dotfiles_have_no_extension() {
        assert_eq!(extension(".gitignore"), "");
        assert_eq!(extension("a.tar.GZ"), "gz");
    }
}
