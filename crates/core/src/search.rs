//! Finding by name and by content. Both skip what `.gitignore` skips.

use crate::{Error, Result, vault};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::Lossy};
use ignore::{WalkBuilder, WalkState};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

fn walker(root: &Path) -> WalkBuilder {
    let mut w = WalkBuilder::new(root);
    w.hidden(false).require_git(false).filter_entry(|e| e.file_name() != ".git" && !vault::is_vault(e.path()));
    w
}

/// Every file under `root` as a path relative to it, up to `limit`.
pub fn files(root: &Path, limit: usize, keep_going: &(dyn Fn() -> bool + Sync)) -> Vec<String> {
    let out = Mutex::new(Vec::new());
    walker(root).build_parallel().run(|| {
        let mut batch = Batch { items: Vec::new(), out: &out };
        Box::new(move |entry| {
            if let Ok(e) = entry
                && e.file_type().is_some_and(|t| t.is_file())
                && let Ok(rel) = e.path().strip_prefix(root)
            {
                batch.items.push(rel.to_string_lossy().into_owned());
                if batch.items.len() >= 512 && batch.flush() >= limit {
                    return WalkState::Quit;
                }
            }
            if keep_going() { WalkState::Continue } else { WalkState::Quit }
        })
    });
    let mut out = out.into_inner().unwrap_or_default();
    out.sort_unstable();
    out.truncate(limit);
    out
}

/// Collects per thread, so the walkers do not queue on one lock for every file.
struct Batch<'a> {
    items: Vec<String>,
    out: &'a Mutex<Vec<String>>,
}

impl Batch<'_> {
    fn flush(&mut self) -> usize {
        let Ok(mut out) = self.out.lock() else { return usize::MAX };
        out.append(&mut self.items);
        out.len()
    }
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Best fuzzy matches first. Uses fzf syntax: `'exact`, `^start`, `end$`, `!not`.
pub fn fuzzy<'a>(items: &'a [String], query: &str, limit: usize) -> Vec<&'a String> {
    if query.trim().is_empty() {
        return items.iter().take(limit).collect();
    }
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let mut buf = Vec::new();
    let mut hits: Vec<(u32, &String)> =
        items.iter().filter_map(|s| pattern.score(Utf32Str::new(s, &mut buf), &mut matcher).map(|n| (n, s))).collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())).then(a.1.cmp(b.1)));
    hits.into_iter().take(limit).map(|h| h.1).collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    pub path: PathBuf,
    pub line: u64,
    pub text: String,
}

/// Searches file contents. Lower-case queries ignore case.
pub fn grep(
    root: &Path,
    query: &str,
    regex: bool,
    limit: usize,
    keep_going: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<Hit>> {
    let matcher = RegexMatcherBuilder::new()
        .case_smart(true)
        .fixed_strings(!regex)
        .build(query)
        .map_err(|e| Error::Refused(format!("bad pattern: {e}")))?;
    let hits = Mutex::new(Vec::new());
    let count = AtomicUsize::new(0);
    walker(root).max_filesize(Some(20 << 20)).build_parallel().run(|| {
        let mut searcher = SearcherBuilder::new().binary_detection(BinaryDetection::quit(0)).build();
        let (matcher, hits, count) = (&matcher, &hits, &count);
        Box::new(move |entry| {
            let more = || keep_going() && count.load(Relaxed) < limit;
            if let Ok(e) = entry
                && e.file_type().is_some_and(|t| t.is_file())
            {
                let mut found = Vec::new();
                // A file that cannot be read is skipped, like grep -s.
                let _ = searcher.search_path(
                    matcher,
                    e.path(),
                    Lossy(|line, text| {
                        let text: String = text.trim().chars().take(300).collect();
                        found.push(Hit { path: e.path().into(), line, text });
                        count.fetch_add(1, Relaxed);
                        Ok(more())
                    }),
                );
                if let Ok(mut h) = hits.lock() {
                    h.append(&mut found);
                }
            }
            if more() { WalkState::Continue } else { WalkState::Quit }
        })
    });
    let mut hits = hits.into_inner().unwrap_or_default();
    hits.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    hits.truncate(limit);
    Ok(hits)
}
