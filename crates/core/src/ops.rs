//! The steps every operation is made of, and how each one is run and reversed.

use crate::{Error, IoCtx, Result, vault};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Step {
    Move {
        from: PathBuf,
        to: PathBuf,
    },
    Copy {
        from: PathBuf,
        to: PathBuf,
    },
    Mkdir {
        path: PathBuf,
    },
    Touch {
        path: PathBuf,
    },
    /// Only ever removes an empty folder; it is the reverse of `Mkdir`.
    Rmdir {
        path: PathBuf,
    },
}

/// What to do when the destination name is taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Clash {
    #[default]
    Refuse,
    KeepBoth,
    /// The old file goes to the vault, so undo brings it back.
    Replace,
    Skip,
}

#[derive(Default)]
pub struct Progress {
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub cancel: AtomicBool,
    pub current: Mutex<String>,
}

impl Progress {
    pub(crate) fn check(&self) -> Result<()> {
        if self.cancel.load(Relaxed) { Err(Error::Cancelled) } else { Ok(()) }
    }
}

/// Cheap evidence that a file or tree is still what we put there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Print {
    pub items: u64,
    pub bytes: u64,
    pub newest: i64,
}

pub fn fingerprint(path: &Path) -> Result<Print> {
    let mut p = Print::default();
    let mut stack = vec![path.to_path_buf()];
    while let Some(path) = stack.pop() {
        let meta = std::fs::symlink_metadata(&path).at(&path)?;
        p.items += 1;
        p.newest = p.newest.max(meta.modified().map_or(0, micros));
        if meta.is_dir() {
            for e in std::fs::read_dir(&path).at(&path)? {
                stack.push(e.at(&path)?.path());
            }
        } else {
            p.bytes += meta.len();
        }
    }
    Ok(p)
}

fn micros(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64)
}

pub fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn missing(path: &Path) -> Result<()> {
    if exists(path) { Ok(()) } else { Err(Error::Missing(path.into())) }
}

/// Plans a copy or a move of `sources` into `dest`. `slot` hands out vault places.
pub fn plan_transfer(
    sources: &[PathBuf],
    dest: &Path,
    moving: bool,
    clash: Clash,
    slot: &mut dyn FnMut(&Path) -> Result<PathBuf>,
) -> Result<Vec<Step>> {
    let real_dest = dest.canonicalize().at(dest)?;
    let mut steps = Vec::new();
    let mut taken = HashSet::new();
    for from in sources {
        missing(from)?;
        let is_dir = std::fs::symlink_metadata(from).at(from)?.is_dir();
        if is_dir && real_dest.starts_with(from.canonicalize().at(from)?) {
            return Err(Error::IntoItself(from.clone()));
        }
        let Some(name) = from.file_name() else {
            return Err(Error::Refused(format!("{} has no name to keep", from.display())));
        };
        let mut to = dest.join(name);
        let in_place = from.parent().and_then(|p| p.canonicalize().ok()).as_ref() == Some(&real_dest);
        if in_place && moving {
            continue;
        }
        if exists(&to) || taken.contains(&to) {
            match if in_place { Clash::KeepBoth } else { clash } {
                Clash::Refuse => return Err(Error::Exists(to)),
                Clash::Skip => continue,
                Clash::KeepBoth => to = free_name(&to, is_dir, &taken),
                Clash::Replace if taken.contains(&to) => return Err(Error::Exists(to)),
                Clash::Replace => {
                    if from.canonicalize().at(from)?.starts_with(to.canonicalize().unwrap_or_default()) && exists(&to) {
                        return Err(Error::Refused(format!("{} contains the item being moved", to.display())));
                    }
                    steps.push(Step::Move { from: to.clone(), to: slot(&to)? });
                }
            }
        }
        taken.insert(to.clone());
        let from = from.clone();
        steps.push(if moving { Step::Move { from, to } } else { Step::Copy { from, to } });
    }
    Ok(steps)
}

/// `notes.txt` becomes `notes (2).txt`, then `notes (3).txt`.
pub fn free_name(path: &Path, is_dir: bool, taken: &HashSet<PathBuf>) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !is_dir => (s.to_owned(), format!(".{e}")),
        _ => (name, String::new()),
    };
    (2u32..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|p| !exists(p) && !taken.contains(p))
        .expect("some number is free")
}

/// Walks the steps without touching the disk and reports the first that could not work.
pub fn preflight(steps: &[Step]) -> Result<()> {
    let mut world: HashMap<PathBuf, bool> = HashMap::new();
    // None means a parent moved in, so its contents cannot be known yet.
    let present = |world: &HashMap<PathBuf, bool>, p: &Path| -> Option<bool> {
        if let Some(&known) = world.get(p) {
            return Some(known);
        }
        match p.ancestors().skip(1).find_map(|a| world.get(a)) {
            Some(false) => Some(false),
            Some(true) => None,
            None => Some(exists(p)),
        }
    };
    for step in steps {
        let (needs, makes) = match step {
            Step::Move { from, to } | Step::Copy { from, to } => (Some(from), Some(to)),
            Step::Mkdir { path } | Step::Touch { path } => (None, Some(path)),
            Step::Rmdir { path } => (Some(path), None),
        };
        if let Some(p) = needs
            && present(&world, p) == Some(false)
        {
            return Err(Error::Missing(p.clone()));
        }
        if let Some(p) = makes {
            let respelled = needs.is_some_and(|n| same_item_respelled(n, p));
            if present(&world, p) == Some(true) && !respelled {
                return Err(Error::Exists(p.clone()));
            }
            if let Some(parent) = p.parent()
                && present(&world, parent) == Some(false)
            {
                return Err(Error::Missing(parent.into()));
            }
        }
        if let Step::Move { from, .. } | Step::Rmdir { path: from } = step {
            world.insert(from.clone(), false);
        }
        if let Some(p) = makes {
            world.insert(p.clone(), true);
        }
    }
    Ok(())
}

/// `Readme` to `README` on a case-insensitive disk looks taken, but by itself.
fn same_item_respelled(a: &Path, b: &Path) -> bool {
    a != b
        && a.parent() == b.parent()
        && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
        && matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Runs one step and returns the print to compare against before undoing it.
pub fn run(step: &Step, progress: &Progress) -> Result<Option<Print>> {
    match step {
        Step::Move { from, to } => {
            missing(from)?;
            if exists(to) && !same_item_respelled(from, to) {
                return Err(Error::Exists(to.clone()));
            }
            move_item(from, to, progress)?;
            Ok(None)
        }
        Step::Copy { from, to } => {
            missing(from)?;
            if exists(to) {
                return Err(Error::Exists(to.clone()));
            }
            copy_whole(from, to, progress)?;
            fingerprint(to).map(Some)
        }
        Step::Mkdir { path } => std::fs::create_dir(path).at(path).map(|()| None),
        Step::Touch { path } => {
            std::fs::OpenOptions::new().write(true).create_new(true).open(path).at(path)?;
            fingerprint(path).map(Some)
        }
        Step::Rmdir { path } => std::fs::remove_dir(path).at(path).map(|()| None),
    }
}

/// The step that takes `step` back. Copies go to the vault: the original may be gone by now.
pub fn inverse(step: &Step, slot: &mut dyn FnMut(&Path) -> Result<PathBuf>) -> Result<Step> {
    Ok(match step {
        Step::Move { from, to } => Step::Move { from: to.clone(), to: from.clone() },
        Step::Copy { to, .. } => Step::Move { from: to.clone(), to: slot(to)? },
        Step::Touch { path } => Step::Move { from: path.clone(), to: slot(path)? },
        Step::Mkdir { path } => Step::Rmdir { path: path.clone() },
        Step::Rmdir { path } => Step::Mkdir { path: path.clone() },
    })
}

/// Takes back a step that ran a moment ago, before anyone could have used the result.
pub fn roll_back(step: &Step) -> Result<()> {
    let quiet = Progress::default();
    match step {
        Step::Move { from, to } => move_item(to, from, &quiet),
        Step::Copy { to, .. } => remove(to),
        Step::Touch { path } => remove(path),
        Step::Mkdir { path } => std::fs::remove_dir(path).at(path),
        Step::Rmdir { path } => std::fs::create_dir(path).at(path),
    }
}

/// After a crash: did this step finish before the journal could say so?
pub fn landed(step: &Step) -> bool {
    match step {
        Step::Move { from, to } => !exists(from) && exists(to),
        Step::Copy { to: path, .. } | Step::Mkdir { path } | Step::Touch { path } => exists(path),
        Step::Rmdir { path } => !exists(path),
    }
}

fn move_item(from: &Path, to: &Path, progress: &Progress) -> Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {}
        Err(e) => return Err(e).at(from),
    }
    copy_whole(from, to, progress)?;
    // One rename decides the move, so a crash never leaves half a source behind.
    let leaving = partial(from);
    if let Err(e) = std::fs::rename(from, &leaving) {
        let _ = remove(to);
        return Err(e).at(from);
    }
    remove(&leaving)
}

fn partial(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.foldback-partial"))
}

/// Copies under a temporary name and renames, so a half-copied file never looks finished.
fn copy_whole(from: &Path, to: &Path, progress: &Progress) -> Result<()> {
    let tmp = partial(to);
    if exists(&tmp) {
        remove(&tmp)?;
    }
    let copied = copy_tree(from, &tmp, progress).and_then(|()| std::fs::rename(&tmp, to).at(to));
    if copied.is_err() && exists(&tmp) {
        let _ = remove(&tmp);
    }
    copied
}

fn copy_tree(from: &Path, to: &Path, progress: &Progress) -> Result<()> {
    progress.check()?;
    let meta = std::fs::symlink_metadata(from).at(from)?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return copy_link(from, to).at(from);
    }
    if ft.is_dir() {
        std::fs::create_dir(to).at(to)?;
        for item in std::fs::read_dir(from).at(from)? {
            let item = item.at(from)?;
            copy_tree(&item.path(), &to.join(item.file_name()), progress)?;
        }
        std::fs::set_permissions(to, meta.permissions()).at(to)?;
    } else if ft.is_file() {
        if let Ok(mut c) = progress.current.lock() {
            *c = from.file_name().unwrap_or_default().to_string_lossy().into_owned();
        }
        copy_file(from, to, meta.len(), progress)?;
    } else {
        return Err(Error::Refused(format!("{} is a device or socket", from.display())));
    }
    // Windows keeps file times by itself. Some disks cannot store them, and the data is still good.
    #[cfg(unix)]
    if let Ok(t) = meta.modified() {
        let _ = std::fs::File::open(to).and_then(|f| f.set_modified(t));
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path, len: u64, progress: &Progress) -> Result<()> {
    const CHUNKED_ABOVE: u64 = 64 << 20;
    if len <= CHUNKED_ABOVE {
        std::fs::copy(from, to).at(from)?;
        progress.done.fetch_add(len, Relaxed);
        return Ok(());
    }
    let mut src = std::fs::File::open(from).at(from)?;
    let mut dst = std::fs::File::create_new(to).at(to)?;
    let mut buf = vec![0; 4 << 20];
    loop {
        progress.check()?;
        let n = src.read(&mut buf).at(from)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).at(to)?;
        progress.done.fetch_add(n as u64, Relaxed);
    }
    let meta = src.metadata().at(from)?;
    if let Ok(t) = meta.modified() {
        let _ = dst.set_modified(t);
    }
    std::fs::set_permissions(to, meta.permissions()).at(to)
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let target = std::fs::read_link(from)?;
    if from.is_dir() { symlink_dir(target, to) } else { symlink_file(target, to) }
}

/// Deletes for good. Never follows links.
pub(crate) fn remove(path: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(path).at(path)?;
    if meta.is_dir() {
        std::fs::remove_dir_all(path).at(path)
    } else {
        // Windows needs remove_dir for links to folders.
        std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e)).at(path)
    }
}

/// Bytes the steps will copy. Renames on one volume cost nothing.
pub fn copy_cost(steps: &[Step]) -> u64 {
    steps
        .iter()
        .filter_map(|s| match s {
            Step::Copy { from, .. } => fingerprint(from).ok(),
            Step::Move { from, to } if !vault::on_same_volume(from, to) => fingerprint(from).ok(),
            _ => None,
        })
        .map(|p| p.bytes)
        .sum()
}
