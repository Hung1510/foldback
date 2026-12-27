//! Reads repositories with libgit2, in process. Shelling out to `git status` would run
//! hooks like `core.fsmonitor` from the config of any folder you happen to look at.

use crate::{
    Error, IoCtx, Result,
    listing::{Entry, Kind},
};
use git2::{DiffOptions, ObjectType, Oid, Repository, Sort, StatusOptions, TreeWalkMode};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Ordered by how much it matters, so a folder shows the worst of its contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ignored,
    Untracked,
    Staged,
    Deleted,
    Modified,
    Conflicted,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub root: PathBuf,
    pub branch: String,
    /// Commit id of HEAD, empty before the first commit.
    pub head: String,
    pub ahead: usize,
    pub behind: usize,
    pub has_upstream: bool,
    pub changed: usize,
    files: HashMap<PathBuf, Status>,
    folders: HashMap<PathBuf, Status>,
    staged_gone: std::collections::HashSet<PathBuf>,
}

impl Snapshot {
    /// Tracked files at or under `path` whose content on disk differs from what is staged.
    pub fn edited(&self, path: &Path) -> Vec<PathBuf> {
        let Ok(at) = path.strip_prefix(&self.root) else { return vec![] };
        let mut out: Vec<PathBuf> = self
            .files
            .iter()
            .filter(|(p, s)| p.starts_with(at) && self.on_disk(p, **s))
            .map(|(p, _)| p.clone())
            .collect();
        out.sort();
        out
    }

    fn on_disk(&self, rel: &Path, s: Status) -> bool {
        // Deletions that are staged have nothing in the index to go back to.
        s == Status::Modified || (s == Status::Deleted && !self.staged_gone.contains(rel))
    }

    pub fn status(&self, path: &Path) -> Option<Status> {
        let rel = path.strip_prefix(&self.root).ok()?;
        let own = self.files.get(rel).or_else(|| self.folders.get(rel)).copied();
        own.or_else(|| {
            // An untracked or ignored folder is reported once, not per file.
            rel.ancestors()
                .skip(1)
                .find_map(|a| self.files.get(a))
                .copied()
                .filter(|s| matches!(s, Status::Ignored | Status::Untracked))
        })
    }
}

/// Finds the repository that contains `path`, without crossing into a different disk.
pub fn root_of(path: &Path) -> Option<PathBuf> {
    let repo = Repository::discover(path).ok()?;
    repo.workdir().map(clean)
}

/// libgit2 ends folders with a slash and uses `/` on Windows; rebuild it natively.
fn clean(path: &Path) -> PathBuf {
    path.components().collect()
}

fn open(root: &Path) -> Result<Repository> {
    Ok(Repository::open(root)?)
}

pub fn snapshot(root: &Path) -> Result<Snapshot> {
    let repo = open(root)?;
    let mut snap = Snapshot { root: root.into(), ..head_info(&repo) };
    let mut opts = StatusOptions::new();
    opts.include_untracked(true).include_ignored(true).exclude_submodules(true);
    for item in repo.statuses(Some(&mut opts))?.iter() {
        let Ok(path) = item.path() else { continue };
        let s = item.status();
        let status = if s.is_conflicted() {
            Status::Conflicted
        } else if s.is_wt_modified() || s.is_wt_renamed() || s.is_wt_typechange() {
            Status::Modified
        } else if s.is_wt_deleted() || s.is_index_deleted() {
            Status::Deleted
        } else if s.is_wt_new() {
            Status::Untracked
        } else if s.is_ignored() {
            Status::Ignored
        } else if s.is_index_new() || s.is_index_modified() || s.is_index_renamed() || s.is_index_typechange() {
            Status::Staged
        } else {
            continue;
        };
        let rel = clean(Path::new(path));
        if s.is_index_deleted() {
            snap.staged_gone.insert(rel.clone());
        }
        if status != Status::Ignored {
            snap.changed += 1;
            for dir in rel.ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()) {
                let worst = snap.folders.entry(dir.into()).or_insert(status);
                *worst = (*worst).max(status);
            }
        }
        snap.files.insert(rel, status);
    }
    Ok(snap)
}

fn head_info(repo: &Repository) -> Snapshot {
    let mut snap = Snapshot::default();
    let Ok(head) = repo.head() else {
        snap.branch = "no commits yet".into();
        return snap;
    };
    snap.head = head.target().map(|o| o.to_string()).unwrap_or_default();
    let name = head.shorthand().unwrap_or("HEAD").to_owned();
    if !head.is_branch() {
        snap.branch = head.target().map_or(name, |o| format!("detached at {}", short(o)));
        return snap;
    }
    let upstream = repo.find_branch(&name, git2::BranchType::Local).and_then(|b| b.upstream());
    if let (Some(local), Ok(up)) = (head.target(), upstream)
        && let Some(remote) = up.get().target()
    {
        snap.has_upstream = true;
        (snap.ahead, snap.behind) = repo.graph_ahead_behind(local, remote).unwrap_or_default();
    }
    snap.branch = name;
    snap
}

fn short(oid: Oid) -> String {
    oid.to_string()[..8].to_owned()
}

#[derive(Clone, Debug, Serialize)]
pub struct Commit {
    pub id: String,
    pub summary: String,
    pub author: String,
    /// Seconds since the Unix epoch.
    pub at: i64,
}

impl Commit {
    pub fn short(&self) -> &str {
        &self.id[..8]
    }

    fn of(c: &git2::Commit) -> Self {
        Self {
            id: c.id().to_string(),
            summary: c.summary().ok().flatten().unwrap_or_default().to_owned(),
            author: c.author().name().unwrap_or_default().to_owned(),
            at: c.time().seconds(),
        }
    }
}

/// Commits that changed `rel` (a file or folder, empty for the root), newest first.
/// Stops after `limit` hits, or once `keep_going` says no.
pub fn history(root: &Path, rel: &Path, limit: usize, keep_going: &dyn Fn() -> bool) -> Result<Vec<Commit>> {
    let repo = open(root)?;
    let mut walk = repo.revwalk()?;
    if walk.push_head().is_err() {
        return Ok(vec![]);
    }
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
    let mut out = Vec::new();
    for oid in walk {
        if out.len() >= limit || !keep_going() {
            break;
        }
        let commit = repo.find_commit(oid?)?;
        let here = object_at(&commit, rel);
        // Like `git log`, a merge counts only if it differs from every parent.
        let touched = if commit.parent_count() == 0 {
            here.is_some()
        } else {
            commit.parents().all(|p| object_at(&p, rel) != here)
        };
        if touched {
            out.push(Commit::of(&commit));
        }
    }
    Ok(out)
}

/// A file that some commit removed and that HEAD does not have.
#[derive(Clone, Debug, Serialize)]
pub struct Deleted {
    pub path: PathBuf,
    /// The commit that removed it.
    pub by: Commit,
    /// The commit just before, where it can still be read.
    pub last: Commit,
}

/// Files deleted at some point in the history of HEAD, latest first, one row per path.
/// A file that moved without changing is not listed.
pub fn deleted(root: &Path, limit: usize, keep_going: &dyn Fn() -> bool) -> Result<Vec<Deleted>> {
    let repo = open(root)?;
    let mut walk = repo.revwalk()?;
    if walk.push_head().is_err() {
        return Ok(vec![]);
    }
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
    let now = repo.head()?.peel_to_tree()?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for oid in walk {
        if out.len() >= limit || !keep_going() {
            break;
        }
        let commit = repo.find_commit(oid?)?;
        // What a merge removes was removed by a commit on one of its sides.
        if commit.parent_count() != 1 {
            continue;
        }
        let parent = commit.parent(0)?;
        let diff = repo.diff_tree_to_tree(Some(&parent.tree()?), Some(&commit.tree()?), None)?;
        let added: std::collections::HashSet<Oid> =
            diff.deltas().filter(|d| d.status() == git2::Delta::Added).map(|d| d.new_file().id()).collect();
        for d in diff.deltas().filter(|d| d.status() == git2::Delta::Deleted) {
            let Some(path) = d.old_file().path() else { continue };
            let plain = path.components().all(|c| matches!(c, Component::Normal(_)));
            if !plain
                || added.contains(&d.old_file().id())
                || !seen.insert(path.to_path_buf())
                || now.get_path(path).is_ok()
            {
                continue;
            }
            out.push(Deleted { path: clean(path), by: Commit::of(&commit), last: Commit::of(&parent) });
        }
    }
    out.truncate(limit);
    Ok(out)
}

/// One line of a file and the commit it came from, None if it is not committed yet.
#[derive(Clone, Debug)]
pub struct BlameLine {
    pub text: String,
    pub commit: Option<std::sync::Arc<Commit>>,
}

/// Who last touched each line of `rel`, on disk or as of commit `id`.
pub fn blame(root: &Path, id: Option<&str>, rel: &Path) -> Result<Vec<BlameLine>> {
    let repo = open(root)?;
    let mut opts = git2::BlameOptions::new();
    let bytes = match id {
        Some(id) => {
            opts.newest_commit(Oid::from_str(id)?);
            read_at(root, id, rel)?
        }
        None => std::fs::read(root.join(rel)).at(root.join(rel))?,
    };
    const MOST: usize = 1 << 20;
    if bytes.len() > MOST || bytes.iter().take(8000).any(|&b| b == 0) {
        return Err(Error::Refused("only text files up to 1 MB can be blamed".into()));
    }
    let committed = repo.blame_file(rel, Some(&mut opts))?;
    // The repository has LF, so CRLF on disk would make every line look new.
    let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    let blame = if id.is_some() { committed } else { committed.blame_buffer(text.as_bytes())? };
    let mut known: HashMap<Oid, Option<std::sync::Arc<Commit>>> = HashMap::new();
    Ok(text
        .lines()
        .enumerate()
        .map(|(n, line)| {
            let oid = blame.get_line(n + 1).map(|h| h.final_commit_id()).unwrap_or(Oid::ZERO_SHA1);
            let commit = known
                .entry(oid)
                .or_insert_with(|| repo.find_commit(oid).ok().map(|c| std::sync::Arc::new(Commit::of(&c))));
            BlameLine { text: line.to_owned(), commit: commit.clone() }
        })
        .collect())
}

fn object_at(commit: &git2::Commit, rel: &Path) -> Option<Oid> {
    let tree = commit.tree().ok()?;
    if rel.as_os_str().is_empty() {
        return Some(tree.id());
    }
    tree.get_path(rel).ok().map(|e| e.id())
}

#[derive(Clone, Debug, Serialize)]
pub struct Ref {
    pub name: String,
    pub kind: RefKind,
    pub id: String,
    pub at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RefKind {
    Branch,
    Tag,
    Remote,
}

/// Branches, tags and remote branches, each newest first.
pub fn refs(root: &Path) -> Result<Vec<Ref>> {
    let repo = open(root)?;
    let mut out = Vec::new();
    for r in repo.references()?.flatten() {
        let kind = match () {
            () if r.is_branch() => RefKind::Branch,
            () if r.is_tag() => RefKind::Tag,
            () if r.is_remote() => RefKind::Remote,
            () => continue,
        };
        let (Ok(name), Ok(commit)) = (r.shorthand(), r.peel_to_commit()) else { continue };
        if kind == RefKind::Remote && name.ends_with("/HEAD") {
            continue;
        }
        out.push(Ref { name: name.into(), kind, id: commit.id().to_string(), at: commit.time().seconds() });
    }
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then(b.at.cmp(&a.at)));
    Ok(out)
}

/// Resolves anything `git rev-parse` accepts: `HEAD~3`, `v1.2`, `main@{yesterday}`.
pub fn resolve(root: &Path, rev: &str) -> Result<Commit> {
    let repo = open(root)?;
    let commit = repo.revparse_single(rev)?.peel_to_commit()?;
    Ok(Commit::of(&commit))
}

/// How an entry in a past tree compares with the disk today.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Since {
    Same,
    Changed,
    Gone,
}

#[derive(Clone, Debug, Serialize)]
pub struct PastEntry {
    #[serde(flatten)]
    pub entry: Entry,
    pub since: Since,
}

/// Lists folder `rel` as it was at commit `id`. Paths point at where each item would be now.
/// Pass a snapshot to count uncommitted edits as changes too.
pub fn list_at(root: &Path, id: &str, rel: &Path, disk: Option<&Snapshot>) -> Result<Vec<PastEntry>> {
    let repo = open(root)?;
    let commit = repo.find_commit(Oid::from_str(id)?)?;
    let tree = tree_at(&repo, &commit, rel)?;
    let head = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
    let now = head.and_then(|c| tree_at(&repo, &c, rel).ok());
    let odb = repo.odb()?;
    let when = u64::try_from(commit.time().seconds()).ok().map(|s| UNIX_EPOCH + Duration::from_secs(s));
    let mut out = Vec::new();
    for item in &tree {
        let name = String::from_utf8_lossy(item.name_bytes()).into_owned();
        // A crafted tree can hold names like `..`; never turn those into paths.
        if !is_plain_name(&name) {
            continue;
        }
        let path = root.join(rel).join(&name);
        let kind = match (item.kind(), item.filemode()) {
            (Some(ObjectType::Tree), _) => Kind::Dir,
            (Some(ObjectType::Commit), _) => Kind::Submodule,
            (_, 0o120000) => Kind::Link,
            _ => Kind::File,
        };
        let since = if !crate::ops::exists(&path) {
            Since::Gone
        } else if disk.and_then(|s| s.status(&path)).is_some_and(|s| s != Status::Ignored) {
            Since::Changed
        } else if now.as_ref().and_then(|t| t.get_name_bytes(item.name_bytes()).map(|e| e.id())) == Some(item.id()) {
            Since::Same
        } else {
            Since::Changed
        };
        let size = if kind == Kind::File { odb.read_header(item.id()).map_or(0, |h| h.0 as u64) } else { 0 };
        out.push(PastEntry {
            entry: Entry {
                hidden: name.starts_with('.'),
                enterable: kind == Kind::Dir,
                modified: when,
                name,
                path,
                kind,
                size,
            },
            since,
        });
    }
    Ok(out)
}

fn is_plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) && !name.contains(['\\', '\0'])
}

fn tree_at<'r>(repo: &'r Repository, commit: &git2::Commit<'r>, rel: &Path) -> Result<git2::Tree<'r>> {
    let tree = commit.tree()?;
    if rel.as_os_str().is_empty() {
        return Ok(tree);
    }
    Ok(tree.get_path(rel)?.to_object(repo)?.peel_to_tree()?)
}

pub fn read_at(root: &Path, id: &str, rel: &Path) -> Result<Vec<u8>> {
    let repo = open(root)?;
    let commit = repo.find_commit(Oid::from_str(id)?)?;
    let entry = commit.tree()?.get_path(rel)?;
    let blob = entry.to_object(&repo)?.peel_to_blob()?;
    Ok(blob.content().to_vec())
}

/// Writes `rel` as it was at `id` to `dest`, which must not exist yet.
pub fn export(root: &Path, id: &str, rel: &Path, dest: &Path) -> Result<()> {
    let repo = open(root)?;
    let commit = repo.find_commit(Oid::from_str(id)?)?;
    let entry = commit.tree()?.get_path(rel)?;
    if entry.kind() != Some(ObjectType::Tree) {
        return write_blob(&repo, entry.id(), entry.filemode(), dest);
    }
    let tree = entry.to_object(&repo)?.peel_to_tree()?;
    std::fs::create_dir(dest).at(dest)?;
    let mut failed = None;
    let walked = tree.walk(TreeWalkMode::PreOrder, |dir, item| {
        let name = String::from_utf8_lossy(item.name_bytes()).into_owned();
        if !is_plain_name(&name) {
            return 1;
        }
        let path = dest.join(clean(Path::new(dir))).join(name);
        let wrote = match item.kind() {
            Some(ObjectType::Tree) => std::fs::create_dir(&path).at(&path),
            Some(ObjectType::Blob) => write_blob(&repo, item.id(), item.filemode(), &path),
            _ => Ok(()),
        };
        match wrote {
            Ok(()) => 0,
            Err(e) => {
                failed = Some(e);
                -1
            }
        }
    });
    failed.map_or(walked.map_err(Into::into), Err)
}

/// Writes `rel` as Git has it staged, which is what `git restore` goes back to.
pub fn export_staged(root: &Path, rel: &Path, dest: &Path) -> Result<()> {
    let repo = open(root)?;
    let entry = repo
        .index()?
        .get_path(rel, 0)
        .ok_or_else(|| Error::Refused(format!("{} has nothing to go back to", rel.display())))?;
    write_blob(&repo, entry.id, entry.mode as i32, dest)
}

fn write_blob(repo: &Repository, id: Oid, mode: i32, dest: &Path) -> Result<()> {
    let blob = repo.find_blob(id)?;
    if mode == 0o120000 {
        // A link from history could point anywhere, so write what it says instead.
        return Err(Error::Refused("restoring symbolic links is not supported".into()));
    }
    if blob.content().starts_with(b"version https://git-lfs.github.com/spec/") {
        let what = dest.file_name().unwrap_or_default().to_string_lossy();
        return Err(Error::Refused(format!("{what} is stored in Git LFS, which is not supported")));
    }
    std::fs::write(dest, blob.content()).at(dest)?;
    #[cfg(unix)]
    if mode == 0o100755 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755)).at(dest)?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffLine {
    Hunk(String),
    Same(String),
    Add(String),
    Del(String),
}

/// Compares `rel` at `id` (HEAD when None) with the file on disk.
pub fn diff_with_disk(root: &Path, id: Option<&str>, rel: &Path) -> Result<Vec<DiffLine>> {
    let repo = open(root)?;
    let commit = match id {
        Some(id) => Some(repo.find_commit(Oid::from_str(id)?)?),
        None => repo.head().ok().and_then(|h| h.peel_to_commit().ok()),
    };
    let old = commit
        .and_then(|c| c.tree().ok())
        .and_then(|t| t.get_path(rel).ok())
        .and_then(|e| e.to_object(&repo).ok())
        .and_then(|o| o.peel_to_blob().ok())
        .map(|b| b.content().to_vec())
        .unwrap_or_default();
    let new = std::fs::read(root.join(rel)).unwrap_or_default();
    diff(&old, &new)
}

pub fn diff(old: &[u8], new: &[u8]) -> Result<Vec<DiffLine>> {
    if [old, new].iter().any(|b| b.iter().take(8000).any(|&c| c == 0)) {
        return Err(Error::Refused("binary files differ".into()));
    }
    // A Windows checkout has CRLF where the repository has LF. That is not a change.
    let old = String::from_utf8_lossy(old).replace("\r\n", "\n");
    let new = String::from_utf8_lossy(new).replace("\r\n", "\n");
    let mut opts = DiffOptions::new();
    opts.context_lines(3);
    let patch = git2::Patch::from_buffers(old.as_bytes(), None, new.as_bytes(), None, Some(&mut opts))?;
    let mut out = Vec::new();
    for h in 0..patch.num_hunks() {
        let (hunk, lines) = patch.hunk(h)?;
        out.push(DiffLine::Hunk(String::from_utf8_lossy(hunk.header()).trim_end().into()));
        for l in 0..lines {
            let line = patch.line_in_hunk(h, l)?;
            let text = String::from_utf8_lossy(line.content()).trim_end_matches('\n').to_owned();
            match line.origin() {
                '+' => out.push(DiffLine::Add(text)),
                '-' => out.push(DiffLine::Del(text)),
                ' ' => out.push(DiffLine::Same(text)),
                _ => {}
            }
        }
    }
    Ok(out)
}

/// One row of the repository overview: is there work here that exists nowhere else?
#[derive(Clone, Debug, Serialize)]
pub struct RepoSummary {
    pub path: PathBuf,
    pub branch: String,
    pub changed: usize,
    /// Commits on any local branch that no remote has.
    pub unpushed: usize,
    pub stashes: usize,
    pub has_remote: bool,
    pub last_commit: Option<Commit>,
}

impl RepoSummary {
    pub fn at_risk(&self) -> bool {
        self.changed > 0 || self.unpushed > 0 || self.stashes > 0
    }
}

pub fn summarize(root: &Path) -> Result<RepoSummary> {
    let mut repo = open(root)?;
    let mut stashes = 0;
    let _ = repo.stash_foreach(|_, _, _| {
        stashes += 1;
        true
    });
    let mut opts = StatusOptions::new();
    opts.include_untracked(true).exclude_submodules(true);
    let changed = repo.statuses(Some(&mut opts))?.len();
    let mut walk = repo.revwalk()?;
    let unpushed = if walk.push_glob("refs/heads/*").is_ok() {
        let _ = walk.hide_glob("refs/remotes/*");
        walk.count()
    } else {
        0
    };
    Ok(RepoSummary {
        path: root.into(),
        branch: head_info(&repo).branch,
        changed,
        unpushed,
        stashes,
        has_remote: !repo.remotes()?.is_empty(),
        last_commit: repo.head().ok().and_then(|h| h.peel_to_commit().ok()).map(|c| Commit::of(&c)),
    })
}

/// Repositories under `root`, not descending into ones already found or into build folders.
pub fn find_repos(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    fn visit(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if crate::ops::exists(&dir.join(".git")) {
            out.push(dir.into());
            return;
        }
        if depth == 0 {
            return;
        }
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let skip = name.to_string_lossy().starts_with('.') || name == "node_modules" || name == "target";
            if !skip && e.file_type().is_ok_and(|t| t.is_dir()) {
                visit(&e.path(), depth - 1, out);
            }
        }
    }
    let mut out = Vec::new();
    visit(root, max_depth, &mut out);
    out.sort();
    out
}

/// True if Git tracks `dir` or anything in it.
pub fn has_tracked_files(root: &Path, dir: &Path) -> Result<bool> {
    let repo = open(root)?;
    let rel = dir.strip_prefix(root).map_err(|_| Error::Refused("outside the repository".into()))?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    let inside = format!("{rel}/");
    let index = repo.index()?;
    Ok(index.iter().any(|e| e.path == rel.as_bytes() || e.path.starts_with(inside.as_bytes())))
}

/// A link to `path` on the hosting site, pinned to the current commit.
pub fn permalink(root: &Path, path: &Path) -> Result<String> {
    let repo = open(root)?;
    let head = repo.head()?.peel_to_commit()?.id();
    let remote = repo.find_remote("origin")?;
    let base = web_url(remote.url().unwrap_or_default())
        .ok_or_else(|| Error::Refused("the origin remote is not a web host".into()))?;
    let rel = path.strip_prefix(root).unwrap_or(Path::new("")).to_string_lossy().replace('\\', "/");
    let kind = if path.is_dir() { "tree" } else { "blob" };
    let kind = if base.contains("gitlab") { format!("-/{kind}") } else { kind.into() };
    Ok(format!("{base}/{kind}/{head}/{}", crate::paths::percent_encode(&rel)).trim_end_matches('/').into())
}

fn web_url(remote: &str) -> Option<String> {
    let rest = remote.trim_end_matches('/').trim_end_matches(".git");
    let (_, rest) = rest.split_once("://").unwrap_or(("ssh", rest));
    // Drops `user:token@` too, which must never end up on the clipboard.
    let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
    let (host, path) = rest.split_once([':', '/'])?;
    let path = path.trim_start_matches('/');
    // `ssh://git@host:2222/me/repo` has a port where scp syntax has the path.
    let path = match path.split_once('/') {
        Some((port, p)) if port.chars().all(|c| c.is_ascii_digit()) && remote.contains("://") => p,
        _ => path,
    };
    (host.contains('.') && !path.is_empty()).then(|| format!("https://{host}/{path}"))
}

pub fn system_time(at: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(at.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_become_web_links_without_credentials() {
        let want = Some("https://github.com/me/repo".to_owned());
        assert_eq!(web_url("git@github.com:me/repo.git"), want);
        assert_eq!(web_url("https://github.com/me/repo.git"), want);
        assert_eq!(web_url("https://me:ghp_secret@github.com/me/repo"), want);
        assert_eq!(web_url("ssh://git@github.com:22/me/repo.git"), want);
        assert_eq!(web_url("/srv/repo"), None);
    }

    #[test]
    fn crafted_tree_names_are_rejected() {
        for bad in ["..", ".", "a/b", "a\\b", "/etc"] {
            assert!(!is_plain_name(bad), "{bad}");
        }
        assert!(is_plain_name("..."));
    }

    #[test]
    fn line_endings_alone_are_not_a_diff() {
        assert_eq!(diff(b"a\nb\n", b"a\r\nb\r\n").unwrap(), vec![]);
    }
}
