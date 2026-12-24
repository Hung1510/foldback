//! What a person asks for, turned into journaled operations. The app and the CLI share these.

use crate::{
    Error, Result, archive, git,
    journal::{Journal, Kind},
    ops::{self, Clash, Progress, Step},
    paths::human_size,
    reclaim::{self, Junk},
    rename::{self, Plan},
};
use std::path::{Path, PathBuf};

fn name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn some(paths: &[PathBuf]) -> String {
    match paths {
        [one] => name(one),
        many => format!("{} items", many.len()),
    }
}

/// Relative paths would mean something else to the next program that reads the journal.
fn absolute(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())).collect()
}

pub fn copy(j: &Journal, from: &[PathBuf], dest: &Path, clash: Clash, p: &Progress) -> Result<u64> {
    let (from, dest) = (absolute(from), absolute(&[dest.into()]).remove(0));
    let title = format!("Copied {} to {}", some(&from), name(&dest));
    j.perform(Kind::Copy, title, p, |s| ops::plan_transfer(&from, &dest, false, clash, &mut |x| s.take(x)))
}

pub fn move_to(j: &Journal, from: &[PathBuf], dest: &Path, clash: Clash, p: &Progress) -> Result<u64> {
    let (from, dest) = (absolute(from), absolute(&[dest.into()]).remove(0));
    let title = format!("Moved {} to {}", some(&from), name(&dest));
    j.perform(Kind::Move, title, p, |s| ops::plan_transfer(&from, &dest, true, clash, &mut |x| s.take(x)))
}

pub fn trash(j: &Journal, paths: &[PathBuf], p: &Progress) -> Result<u64> {
    let paths = absolute(paths);
    let vault = crate::vault::data_dir();
    if let Some(bad) = paths.iter().find(|p| p.file_name().is_none() || vault.starts_with(p)) {
        return Err(Error::Refused(format!("{} cannot be deleted", bad.display())));
    }
    j.perform(Kind::Trash, format!("Deleted {}", some(&paths)), p, |s| {
        paths.iter().map(|from| Ok(Step::Move { from: from.clone(), to: s.take(from)? })).collect()
    })
}

pub fn rename_all(j: &Journal, plans: &[Plan]) -> Result<u64> {
    let changed: Vec<&Plan> = plans.iter().filter(|p| p.changes()).collect();
    let title = match changed[..] {
        [one] => format!("Renamed {} to {}", name(&one.from), name(&one.to)),
        _ => format!("Renamed {} items", changed.len()),
    };
    j.perform(Kind::Rename, title, &Progress::default(), |_| rename::steps(plans))
}

pub fn rename_one(j: &Journal, from: &Path, new_name: &str) -> Result<u64> {
    if let Some(why) = rename::name_problem(new_name) {
        return Err(Error::Refused(format!("\"{new_name}\": {why}")));
    }
    let from = absolute(&[from.into()]).remove(0);
    let to = from.with_file_name(new_name);
    rename_all(j, &[Plan { from, to, problem: None }])
}

pub fn create(j: &Journal, path: &Path, folder: bool) -> Result<u64> {
    if let Some(why) = rename::name_problem(&name(path)) {
        return Err(Error::Refused(format!("\"{}\": {why}", name(path))));
    }
    let path = absolute(&[path.into()]).remove(0);
    let title = format!("Created {}", name(&path));
    let (kind, step) =
        if folder { (Kind::NewFolder, Step::Mkdir { path }) } else { (Kind::NewFile, Step::Touch { path }) };
    j.perform(kind, title, &Progress::default(), |_| Ok(vec![step]))
}

/// Brings `rel` back from commit `id`. What is there now goes to the vault first.
pub fn restore(j: &Journal, root: &Path, id: &str, rel: &Path, p: &Progress) -> Result<u64> {
    let dest = root.join(rel);
    let title = format!("Restored {} from {}", name(rel), &id[..id.len().min(8)]);
    j.perform(Kind::Restore, title, p, |s| {
        let mut steps: Vec<Step> =
            dest.ancestors().skip(1).take_while(|a| !ops::exists(a)).map(|a| Step::Mkdir { path: a.into() }).collect();
        steps.reverse();
        let staged = s.take(&dest)?;
        git::export(root, id, rel, &staged)?;
        if ops::exists(&dest) {
            steps.push(Step::Move { from: dest.clone(), to: s.take(&dest)? });
        }
        steps.push(Step::Move { from: staged, to: dest.clone() });
        Ok(steps)
    })
}

/// Deletes the findings and logs it. Returns bytes freed and what was refused.
pub fn reclaim(j: &Journal, junk: &[Junk]) -> (u64, Vec<Error>) {
    let (mut freed, mut refused, mut count) = (0, Vec::new(), 0);
    for item in junk {
        match reclaim::delete(item) {
            Ok(bytes) => {
                freed += bytes;
                count += 1;
            }
            Err(e) => refused.push(e),
        }
    }
    if count > 0 {
        let title = format!("Reclaimed {} from {count} build folders", human_size(freed));
        if let Err(e) = j.note(Kind::Reclaim, title) {
            refused.push(e);
        }
    }
    (freed, refused)
}

/// Moves or copies one item to an exact new path.
pub fn transfer_as(j: &Journal, from: &Path, to: &Path, moving: bool, clash: Clash, p: &Progress) -> Result<u64> {
    let (from, mut to) = (absolute(&[from.into()]).remove(0), absolute(&[to.into()]).remove(0));
    if let Some(why) = rename::name_problem(&name(&to)) {
        return Err(Error::Refused(format!("\"{}\": {why}", name(&to))));
    }
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
    if from.is_dir() && to.parent().is_some_and(|d| real(d).starts_with(real(&from))) {
        return Err(Error::IntoItself(from));
    }
    let (kind, verb) = if moving { (Kind::Move, "Moved") } else { (Kind::Copy, "Copied") };
    let title = format!("{verb} {} to {}", name(&from), name(&to));
    j.perform(kind, title, p, |s| {
        let mut steps = Vec::new();
        if ops::exists(&to) && real(&to) != real(&from) {
            match clash {
                Clash::Refuse => return Err(Error::Exists(to)),
                Clash::Skip => return Ok(steps),
                Clash::KeepBoth => to = ops::free_name(&to, from.is_dir(), &Default::default()),
                Clash::Replace => steps.push(Step::Move { from: to.clone(), to: s.take(&to)? }),
            }
        }
        steps.push(if moving { Step::Move { from, to } } else { Step::Copy { from, to } });
        Ok(steps)
    })
}

/// Takes tracked files back to what Git has staged, like `git restore`, except that it can be undone.
/// Files Git does not track are left alone.
pub fn discard(j: &Journal, root: &Path, paths: &[PathBuf], p: &Progress) -> Result<u64> {
    let snap = git::snapshot(root)?;
    let mut files: Vec<PathBuf> = paths.iter().flat_map(|p| snap.edited(p)).collect();
    files.sort();
    files.dedup();
    let title = match &files[..] {
        [] => return Err(Error::Refused("no changes to discard".into())),
        [one] => format!("Discarded changes in {}", name(one)),
        many => format!("Discarded changes in {} files", many.len()),
    };
    j.perform(Kind::Discard, title, p, |s| {
        let mut steps = Vec::new();
        let mut made = std::collections::HashSet::new();
        for rel in &files {
            p.check()?;
            let dest = root.join(rel);
            let mut parents: Vec<&Path> = dest.ancestors().skip(1).take_while(|a| !ops::exists(a)).collect();
            parents.reverse();
            for dir in parents {
                if made.insert(dir.to_path_buf()) {
                    steps.push(Step::Mkdir { path: dir.into() });
                }
            }
            let staged = s.take(&dest)?;
            git::export_staged(root, rel, &staged)?;
            if ops::exists(&dest) {
                steps.push(Step::Move { from: dest.clone(), to: s.take(&dest)? });
            }
            steps.push(Step::Move { from: staged, to: dest });
        }
        Ok(steps)
    })
}

/// Copies files and folders as they were at commit `id` into `dest`, an ordinary folder.
pub fn copy_from_past(
    j: &Journal,
    root: &Path,
    id: &str,
    rels: &[PathBuf],
    dest: &Path,
    clash: Clash,
    p: &Progress,
) -> Result<u64> {
    let title = format!("Copied {} from {} to {}", some(rels), &id[..id.len().min(8)], name(dest));
    let dest = absolute(&[dest.into()]).remove(0);
    j.perform(Kind::Copy, title, p, |s| {
        let mut steps = Vec::new();
        for rel in rels {
            p.check()?;
            let mut to = dest.join(rel.file_name().unwrap_or_default());
            let staged = s.take(&to)?;
            if ops::exists(&to) {
                match clash {
                    Clash::Refuse => return Err(Error::Exists(to)),
                    Clash::Skip => continue,
                    Clash::KeepBoth => to = ops::free_name(&to, to.is_dir(), &Default::default()),
                    Clash::Replace => steps.push(Step::Move { from: to.clone(), to: s.take(&to)? }),
                }
            }
            git::export(root, id, rel, &staged)?;
            steps.push(Step::Move { from: staged, to });
        }
        Ok(steps)
    })
}

/// Unpacks `file` next to itself, always into one new item, never spilled over the folder.
pub fn extract(j: &Journal, file: &Path, p: &Progress) -> Result<u64> {
    let file = absolute(&[file.into()]).remove(0);
    let stem = archive::stem(&name(&file))
        .ok_or_else(|| Error::Refused(format!("{} is not a zip or tar archive", name(&file))))?;
    j.perform(Kind::Extract, format!("Extracted {}", name(&file)), p, |s| {
        let staged = s.take(&file.with_file_name(&stem))?;
        archive::extract(&file, &staged, p)?;
        let items: Vec<PathBuf> =
            std::fs::read_dir(&staged).into_iter().flatten().flatten().map(|e| e.path()).collect();
        // Many archives already hold a single folder. Wrapping it again would only add a level.
        let from = match &items[..] {
            [one] if one.is_dir() => one.clone(),
            _ => staged,
        };
        let mut to = file.with_file_name(from.file_name().unwrap_or_default());
        if ops::exists(&to) {
            to = ops::free_name(&to, true, &Default::default());
        }
        Ok(vec![Step::Move { from, to }])
    })
}

/// Packs `paths`, which share a folder, into a new zip beside them.
pub fn compress(j: &Journal, paths: &[PathBuf], p: &Progress) -> Result<u64> {
    let paths = absolute(paths);
    let first = paths.first().ok_or_else(|| Error::Refused("nothing to compress".into()))?;
    let parent = first.parent().unwrap_or(first);
    let base = if paths.len() == 1 { name(first) } else { name(parent) };
    let mut to = parent.join(format!("{base}.zip"));
    if ops::exists(&to) {
        to = ops::free_name(&to, false, &Default::default());
    }
    j.perform(Kind::Compress, format!("Compressed {} to {}", some(&paths), name(&to)), p, |s| {
        let staged = s.take(&to)?;
        archive::compress(&paths, &staged, p)?;
        Ok(vec![Step::Move { from: staged, to }])
    })
}
