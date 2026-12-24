//! What a person asks for, turned into journaled operations. The app and the CLI share these.

use crate::{
    Error, Result, git,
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
