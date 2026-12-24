//! Compares two folders, where either side can be on disk or at any commit.

use crate::{Error, IoCtx, Result, git};
use git2::{ObjectType, Oid, Repository};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Disk(PathBuf),
    Past { root: PathBuf, id: String, rel: PathBuf },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Same,
    Differs,
    /// Only on the first side.
    Left,
    /// Only on the second side.
    Right,
}

struct Item {
    dir: bool,
    size: u64,
    /// Known without reading anything, for the past.
    oid: Option<Oid>,
}

impl Side {
    pub fn join(&self, name: &str) -> Self {
        match self {
            Self::Disk(p) => Self::Disk(p.join(name)),
            Self::Past { root, id, rel } => Self::Past { root: root.clone(), id: id.clone(), rel: rel.join(name) },
        }
    }

    pub fn read(&self) -> Result<Vec<u8>> {
        match self {
            Self::Disk(p) => std::fs::read(p).at(p),
            Self::Past { root, id, rel } => git::read_at(root, id, rel),
        }
    }

    fn items(&self, nested: bool) -> Result<BTreeMap<String, Item>> {
        match self {
            Self::Disk(dir) => {
                // Deeper down, build output on disk would drown the real differences.
                let repo = nested.then(|| Repository::discover(dir).ok()).flatten();
                let ignored = |p: &Path| repo.as_ref().is_some_and(|r| r.is_path_ignored(p).unwrap_or(false));
                let mut out = BTreeMap::new();
                for e in std::fs::read_dir(dir).at(dir)?.flatten() {
                    let (name, Ok(meta)) = (e.file_name().to_string_lossy().into_owned(), e.metadata()) else {
                        continue;
                    };
                    if name != ".git" && !ignored(&e.path()) {
                        out.insert(name, Item { dir: meta.is_dir(), size: meta.len(), oid: None });
                    }
                }
                Ok(out)
            }
            Self::Past { root, id, rel } => {
                let repo = Repository::open(root)?;
                let mut tree = repo.find_commit(Oid::from_str(id)?)?.tree()?;
                if !rel.as_os_str().is_empty() {
                    tree = tree.get_path(rel)?.to_object(&repo)?.peel_to_tree()?;
                }
                let odb = repo.odb()?;
                let mut out = BTreeMap::new();
                for e in &tree {
                    let dir = e.kind() == Some(ObjectType::Tree);
                    let size = if dir { 0 } else { odb.read_header(e.id()).map_or(0, |h| h.0 as u64) };
                    let name = String::from_utf8_lossy(e.name_bytes()).into_owned();
                    out.insert(name, Item { dir, size, oid: Some(e.id()) });
                }
                Ok(out)
            }
        }
    }
}

/// One verdict per name directly in either folder. Folders are compared all the way down.
pub fn compare(a: &Side, b: &Side, keep_going: &dyn Fn() -> bool) -> Result<BTreeMap<String, Verdict>> {
    let (left, right) = (a.items(false)?, b.items(false)?);
    let names: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
    let mut out = BTreeMap::new();
    for name in names {
        if !keep_going() {
            return Err(Error::Cancelled);
        }
        let verdict = match (left.get(name), right.get(name)) {
            (Some(_), None) => Verdict::Left,
            (None, _) => Verdict::Right,
            (Some(x), Some(y)) => match same(&a.join(name), x, &b.join(name), y, keep_going) {
                Ok(true) => Verdict::Same,
                // Something unreadable cannot be called the same.
                Ok(false) | Err(_) => Verdict::Differs,
            },
        };
        out.insert(name.clone(), verdict);
    }
    Ok(out)
}

fn same(a: &Side, x: &Item, b: &Side, y: &Item, keep_going: &dyn Fn() -> bool) -> Result<bool> {
    if !keep_going() {
        return Err(Error::Cancelled);
    }
    if x.dir != y.dir {
        return Ok(false);
    }
    if let (Some(p), Some(q)) = (x.oid, y.oid) {
        return Ok(p == q);
    }
    if x.dir {
        let (left, right) = (a.items(true)?, b.items(true)?);
        if !left.keys().eq(right.keys()) {
            return Ok(false);
        }
        for (name, x) in &left {
            if !same(&a.join(name), x, &b.join(name), &right[name], keep_going)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    match (a, b) {
        (Side::Disk(p), Side::Disk(q)) => Ok(x.size == y.size && same_bytes(p, q, keep_going)?),
        _ => {
            // A Windows checkout has CRLF where the repository has LF. That is not a difference.
            const TEXT: u64 = 32 << 20;
            if x.size != y.size && x.size.max(y.size) > TEXT {
                return Ok(false);
            }
            let (p, q) = (a.read()?, b.read()?);
            Ok(p == q || without_cr(&p) == without_cr(&q))
        }
    }
}

fn without_cr(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    for (i, &c) in b.iter().enumerate() {
        if c != b'\r' || b.get(i + 1) != Some(&b'\n') {
            out.push(c);
        }
    }
    out
}

fn same_bytes(p: &Path, q: &Path, keep_going: &dyn Fn() -> bool) -> Result<bool> {
    let (mut f, mut g) = (File::open(p).at(p)?, File::open(q).at(q)?);
    const CHUNK: u64 = 1 << 20;
    let (mut x, mut y) = (Vec::new(), Vec::new());
    loop {
        if !keep_going() {
            return Err(Error::Cancelled);
        }
        x.clear();
        y.clear();
        f.by_ref().take(CHUNK).read_to_end(&mut x).at(p)?;
        g.by_ref().take(CHUNK).read_to_end(&mut y).at(q)?;
        if x != y {
            return Ok(false);
        }
        if x.is_empty() {
            return Ok(true);
        }
    }
}
