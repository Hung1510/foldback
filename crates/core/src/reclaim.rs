//! Finds build output that a command can recreate, and refuses anything that might be work.

use crate::{Error, IoCtx, Result, git, ops, vault};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

struct Rule {
    dir: &'static str,
    /// A file that must sit next to the folder (`*.x` matches an extension). Empty means none.
    beside: &'static [&'static str],
    /// A file that must be inside the folder.
    inside: Option<&'static str>,
    what: &'static str,
    rebuild: &'static str,
}

const fn rule(dir: &'static str, beside: &'static [&'static str], what: &'static str, rebuild: &'static str) -> Rule {
    Rule { dir, beside, inside: None, what, rebuild }
}

const GRADLE: &[&str] = &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"];
const NODE: &[&str] = &["package.json"];
const DOTNET: &[&str] = &["*.csproj", "*.fsproj", "*.vbproj"];

const RULES: &[Rule] = &[
    rule("node_modules", NODE, "npm packages", "npm install"),
    rule("target", &["Cargo.toml"], "Rust build", "cargo build"),
    rule("target", &["pom.xml"], "Maven build", "mvn package"),
    rule("build", GRADLE, "Gradle build", "gradle build"),
    rule(".gradle", GRADLE, "Gradle cache", "gradle build"),
    rule("bin", DOTNET, ".NET build", "dotnet build"),
    rule("obj", DOTNET, ".NET build", "dotnet build"),
    rule(".next", NODE, "Next.js build", "next build"),
    rule(".nuxt", NODE, "Nuxt build", "nuxt build"),
    rule(".svelte-kit", NODE, "SvelteKit build", "vite build"),
    rule(".turbo", NODE, "Turborepo cache", "turbo run build"),
    rule(".parcel-cache", NODE, "Parcel cache", "parcel build"),
    rule(".angular", &["angular.json"], "Angular cache", "ng build"),
    rule("__pycache__", &[], "Python bytecode", "created on import"),
    rule(".pytest_cache", &[], "pytest cache", "pytest"),
    rule(".mypy_cache", &[], "mypy cache", "mypy"),
    rule(".ruff_cache", &[], "Ruff cache", "ruff check"),
    rule(".tox", &["tox.ini", "pyproject.toml"], "tox environments", "tox"),
    rule("Pods", &["Podfile"], "CocoaPods", "pod install"),
    rule(".dart_tool", &["pubspec.yaml"], "Dart cache", "dart pub get"),
    rule(".zig-cache", &["build.zig"], "Zig cache", "zig build"),
    rule("_build", &["mix.exs"], "Elixir build", "mix compile"),
    rule("Intermediate", &["*.uproject"], "Unreal intermediates", "rebuild in Unreal"),
    rule("DerivedDataCache", &["*.uproject"], "Unreal derived data", "rebuild in Unreal"),
    Rule {
        dir: ".venv",
        beside: &[],
        inside: Some("pyvenv.cfg"),
        what: "Python environment",
        rebuild: "python -m venv .venv",
    },
    Rule {
        dir: "venv",
        beside: &[],
        inside: Some("pyvenv.cfg"),
        what: "Python environment",
        rebuild: "python -m venv venv",
    },
    Rule {
        dir: "env",
        beside: &[],
        inside: Some("pyvenv.cfg"),
        what: "Python environment",
        rebuild: "python -m venv env",
    },
];

#[derive(Clone, Debug, Serialize)]
pub struct Junk {
    pub path: PathBuf,
    pub project: PathBuf,
    pub what: &'static str,
    pub rebuild: &'static str,
    pub bytes: u64,
    /// Days since anything directly in the project folder was touched.
    pub idle_days: u64,
    /// Set when the folder holds something that a rebuild would not bring back.
    pub blocked: Option<String>,
}

fn matches(dir: &Path, name: &str, siblings: &[String]) -> Option<&'static Rule> {
    RULES.iter().filter(|r| r.dir == name).find(|r| {
        let beside = r.beside.is_empty()
            || r.beside.iter().any(|want| match want.strip_prefix('*') {
                Some(ext) => siblings.iter().any(|s| s.ends_with(ext)),
                None => siblings.iter().any(|s| s == want),
            });
        beside && r.inside.is_none_or(|f| dir.join(f).is_file())
    })
}

/// Scans `root`, largest first. Links are never followed.
pub fn scan(root: &Path, keep_going: &(dyn Fn() -> bool + Sync)) -> Vec<Junk> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if !keep_going() {
            return vec![];
        }
        let Ok(items) = std::fs::read_dir(&dir) else { continue };
        let items: Vec<_> = items.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e)).collect();
        let names: Vec<String> = items.iter().map(|(n, _)| n.clone()).collect();
        for (name, e) in items {
            if !e.file_type().is_ok_and(|t| t.is_dir()) || name == ".git" || vault::is_vault(&e.path()) {
                continue;
            }
            match matches(&e.path(), &name, &names) {
                Some(rule) => found.push((e.path(), dir.clone(), rule)),
                None => stack.push(e.path()),
            }
        }
    }
    let mut junk: Vec<Junk> = found
        .into_par_iter()
        .filter(|_| keep_going())
        .map(|(path, project, rule)| {
            let (bytes, nested) = measure(&path);
            Junk {
                blocked: blocked(&path, nested),
                idle_days: idle_days(&project, &path),
                what: rule.what,
                rebuild: rule.rebuild,
                bytes,
                project,
                path,
            }
        })
        .collect();
    junk.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    junk
}

/// Total size, and the first Git repository found inside.
fn measure(dir: &Path) -> (u64, Option<PathBuf>) {
    let (mut bytes, mut nested) = (0, None);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if e.file_name() == ".git" {
                nested.get_or_insert_with(|| dir.clone());
            }
            if meta.is_dir() {
                stack.push(e.path());
            } else {
                bytes += meta.len();
            }
        }
    }
    (bytes, nested)
}

fn blocked(path: &Path, nested: Option<PathBuf>) -> Option<String> {
    if let Some(repo) = nested {
        let name = repo.file_name().unwrap_or_default().to_string_lossy().into_owned();
        return Some(format!("contains a Git repository ({name})"));
    }
    let root = git::root_of(path.parent()?)?;
    match git::has_tracked_files(&root, path) {
        Ok(false) => None,
        Ok(true) => Some("has files tracked by Git".into()),
        Err(_) => Some("could not check it against Git".into()),
    }
}

fn idle_days(project: &Path, junk: &Path) -> u64 {
    let newest = std::fs::read_dir(project)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path() != junk && RULES.iter().all(|r| e.file_name() != r.dir))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max();
    let age = newest.and_then(|t| SystemTime::now().duration_since(t).ok()).unwrap_or(Duration::ZERO);
    age.as_secs() / 86_400
}

/// Deletes one finding for good, after checking again that it is still what the scan saw.
pub fn delete(junk: &Junk) -> Result<u64> {
    let refuse = |why: String| Err(Error::Refused(format!("{}: {why}", junk.path.display())));
    let meta = std::fs::symlink_metadata(&junk.path).at(&junk.path)?;
    if !meta.is_dir() {
        return refuse("is no longer a folder".into());
    }
    let siblings: Vec<String> = std::fs::read_dir(&junk.project)
        .at(&junk.project)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let name = junk.path.file_name().unwrap_or_default().to_string_lossy();
    if matches(&junk.path, &name, &siblings).is_none() {
        return refuse("no longer looks like build output".into());
    }
    let (bytes, nested) = measure(&junk.path);
    if let Some(why) = blocked(&junk.path, nested) {
        return refuse(why);
    }
    ops::remove(&junk.path)?;
    Ok(bytes)
}
