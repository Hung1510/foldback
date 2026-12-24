//! Bulk rename: a preview of every new name with its problems, then steps that cannot collide.

use crate::{Error, Result, ops, ops::Step};
use regex::{NoExpand, Regex};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Case {
    #[default]
    Keep,
    Lower,
    Upper,
    Kebab,
    Snake,
}

#[derive(Clone, Debug, Default)]
pub struct Pattern {
    pub find: String,
    /// May use `$1` with a regex, and `{n}`, `{n:3}` or `{ext}` always.
    pub replace: String,
    pub regex: bool,
    pub case: Case,
    /// Also rewrite the extension.
    pub extension: bool,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub from: PathBuf,
    pub to: PathBuf,
    pub problem: Option<&'static str>,
}

impl Plan {
    pub fn changes(&self) -> bool {
        self.from != self.to
    }
}

pub fn preview(files: &[PathBuf], pattern: &Pattern) -> Result<Vec<Plan>> {
    let source = if pattern.regex { pattern.find.clone() } else { regex::escape(&pattern.find) };
    let find = Regex::new(&source).map_err(|e| Error::Refused(format!("bad pattern: {e}")))?;
    let mut plans: Vec<Plan> = files
        .iter()
        .enumerate()
        .map(|(i, from)| {
            let name = from.file_name().unwrap_or_default().to_string_lossy();
            let new = rewrite(&name, i + 1, from.is_dir(), &find, pattern);
            let problem = name_problem(&new);
            Plan { from: from.clone(), to: from.with_file_name(new), problem }
        })
        .collect();
    let mut counts: HashMap<PathBuf, usize> = HashMap::new();
    for p in &plans {
        *counts.entry(fold(&p.to)).or_default() += 1;
    }
    let leaving: HashSet<PathBuf> = plans.iter().filter(|p| p.changes()).map(|p| fold(&p.from)).collect();
    for p in plans.iter_mut().filter(|p| p.changes() && p.problem.is_none()) {
        if counts[&fold(&p.to)] > 1 {
            p.problem = Some("same name as another item");
        } else if ops::exists(&p.to) && !leaving.contains(&fold(&p.to)) {
            p.problem = Some("already exists");
        }
    }
    Ok(plans)
}

/// Names that differ only by case clash on Windows and macOS, so treat them as equal.
fn fold(p: &Path) -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) { p.to_string_lossy().to_lowercase().into() } else { p.into() }
}

fn rewrite(name: &str, n: usize, is_dir: bool, find: &Regex, pattern: &Pattern) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !is_dir && !pattern.extension => (s, Some(e)),
        _ => (name, None),
    };
    let with = tokens(&pattern.replace, n, ext.unwrap_or_default());
    let new = match () {
        // Finding nothing and replacing with something names the whole file.
        () if pattern.find.is_empty() && with.is_empty() => stem.into(),
        () if pattern.find.is_empty() => with,
        () if pattern.regex => find.replace_all(stem, with.as_str()).into_owned(),
        () => find.replace_all(stem, NoExpand(&with)).into_owned(),
    };
    let new = match pattern.case {
        Case::Keep => new,
        Case::Lower => new.to_lowercase(),
        Case::Upper => new.to_uppercase(),
        Case::Kebab => words(&new, '-'),
        Case::Snake => words(&new, '_'),
    };
    match ext {
        Some(ext) => format!("{new}.{ext}"),
        None => new,
    }
}

fn tokens(text: &str, n: usize, ext: &str) -> String {
    let mut out = text.replace("{n}", &n.to_string()).replace("{ext}", ext);
    while let Some(start) = out.find("{n:") {
        let Some(len) = out[start..].find('}') else { break };
        let Ok(width) = out[start + 3..start + len].parse::<usize>() else { break };
        out.replace_range(start..=start + len, &format!("{n:0w$}", w = width.min(12)));
    }
    out
}

fn words(s: &str, sep: char) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_alphanumeric() || c == '.' {
            if c.is_uppercase() && prev_lower {
                out.push(sep);
            }
            out.extend(c.to_lowercase());
            prev_lower = c.is_lowercase() || c.is_numeric();
        } else {
            if !out.is_empty() && !out.ends_with(sep) {
                out.push(sep);
            }
            prev_lower = false;
        }
    }
    out.trim_end_matches(sep).into()
}

/// Checks against the strictest system, so a repository renamed on Linux still clones on Windows.
pub fn name_problem(name: &str) -> Option<&'static str> {
    const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];
    let stem = name.split('.').next().unwrap_or_default().to_lowercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && n != "0" && n.parse::<u8>().is_ok());
    if name.is_empty() {
        Some("empty name")
    } else if name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        Some("not a file name")
    } else if name.contains(['<', '>', ':', '"', '|', '?', '*']) || name.chars().any(|c| c < ' ') {
        Some("not allowed on Windows")
    } else if name.ends_with(['.', ' ']) {
        Some("ends with a dot or space")
    } else if DEVICES.contains(&stem.as_str()) || numbered("com") || numbered("lpt") {
        Some("reserved on Windows")
    } else {
        None
    }
}

/// Orders the renames so swaps and chains work, parking one name aside only when needed.
pub fn steps(plans: &[Plan]) -> Result<Vec<Step>> {
    if let Some(p) = plans.iter().find(|p| p.changes() && p.problem.is_some()) {
        return Err(Error::Refused(format!("{}: {}", p.to.display(), p.problem.unwrap_or_default())));
    }
    let mut left: Vec<(PathBuf, PathBuf)> =
        plans.iter().filter(|p| p.changes()).map(|p| (p.from.clone(), p.to.clone())).collect();
    let mut out = Vec::new();
    while !left.is_empty() {
        let busy: HashSet<PathBuf> = left.iter().map(|(f, _)| fold(f)).collect();
        // Changing only the case of a name is free: the item is in its own way.
        let ready = left.iter().position(|(f, t)| !busy.contains(&fold(t)) || fold(f) == fold(t));
        match ready {
            Some(i) => {
                let (from, to) = left.remove(i);
                out.push(Step::Move { from, to });
            }
            None => {
                let (from, _) = &mut left[0];
                let name = from.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let aside =
                    ops::free_name(&from.with_file_name(format!(".{name}.foldback-swap")), true, &HashSet::new());
                out.push(Step::Move { from: std::mem::replace(from, aside.clone()), to: aside });
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(name: &str, p: Pattern) -> String {
        let plan = preview(&[PathBuf::from("/nowhere").join(name)], &p).unwrap();
        plan[0].to.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn literal_text_is_not_a_regex() {
        let p = Pattern { find: "a.b".into(), replace: "$1".into(), ..Default::default() };
        assert_eq!(one("a.b axb.txt", p), "$1 axb.txt");
    }

    #[test]
    fn regex_groups_and_counter() {
        let p =
            Pattern { find: r"IMG_(\d+)".into(), replace: "trip-{n:3}-$1".into(), regex: true, ..Default::default() };
        assert_eq!(one("IMG_42.jpg", p), "trip-001-42.jpg");
    }

    #[test]
    fn cases() {
        let p = |case| Pattern { case, ..Default::default() };
        assert_eq!(one("MyFile Name.TXT", p(Case::Kebab)), "my-file-name.TXT");
        assert_eq!(one("MyFile Name.txt", p(Case::Snake)), "my_file_name.txt");
    }

    #[test]
    fn windows_names_are_checked_everywhere() {
        assert!(name_problem("aux.rs").is_some());
        assert!(name_problem("COM1").is_some());
        assert!(name_problem("what?.md").is_some());
        assert!(name_problem("console.rs").is_none());
        assert!(name_problem("com10").is_none());
    }
}
