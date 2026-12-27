use foldback_core::{
    actions, git,
    git::{Since, Status},
    journal::Journal,
    ops::Progress,
    reclaim, search,
};
use git2::{Repository, Signature};
use std::{fs, path::Path};

struct Bench {
    dir: tempfile::TempDir,
    repo: Repository,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path().join("repo")).unwrap();
        repo.config().unwrap().set_str("core.autocrlf", "false").unwrap();
        Self { dir, repo }
    }
    fn root(&self) -> std::path::PathBuf {
        git::root_of(&self.dir.path().join("repo")).unwrap()
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.root().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn commit(&self, msg: &str) -> String {
        let mut index = self.repo.index().unwrap();
        index.add_all(["*"], git2::IndexAddOption::DEFAULT, None).unwrap();
        index.update_all(["*"], None).unwrap();
        index.write().unwrap();
        let tree = self.repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = Signature::now("t", "t@example.com").unwrap();
        let parent = self.repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<_> = parent.iter().collect();
        self.repo.commit(Some("HEAD"), &sig, &sig, msg, &tree, &parents).unwrap().to_string()
    }
    fn journal(&self) -> Journal {
        Journal::open_at(self.dir.path().join("data"), "test").unwrap()
    }
}

#[test]
fn a_past_folder_shows_what_became_of_each_file() {
    let b = Bench::new();
    b.write("src/kept.rs", "k");
    b.write("src/edited.rs", "1");
    b.write("src/deleted.rs", "d");
    let first = b.commit("first");
    fs::remove_file(b.root().join("src/deleted.rs")).unwrap();
    b.write("src/edited.rs", "2");
    b.write("src/added.rs", "a");
    b.commit("second");

    let list = git::list_at(&b.root(), &first, Path::new("src"), None).unwrap();
    let got: Vec<_> = list.iter().map(|e| (e.entry.name.as_str(), e.since)).collect();
    assert_eq!(got, [("deleted.rs", Since::Gone), ("edited.rs", Since::Changed), ("kept.rs", Since::Same)]);
    b.write("src/kept.rs", "not committed");
    let snap = git::snapshot(&b.root()).unwrap();
    let list = git::list_at(&b.root(), &first, Path::new("src"), Some(&snap)).unwrap();
    assert_eq!(list[2].since, Since::Changed);
    assert_eq!(git::read_at(&b.root(), &first, Path::new("src/deleted.rs")).unwrap(), b"d");
}

#[test]
fn history_only_lists_commits_that_touched_the_folder() {
    let b = Bench::new();
    b.write("a/x", "1");
    b.commit("a1");
    b.write("b/x", "1");
    b.commit("b1");
    b.write("a/x", "2");
    b.commit("a2");
    let titles = |rel: &str| -> Vec<String> {
        let h = git::history(&b.root(), Path::new(rel), 50, &|| true).unwrap();
        h.into_iter().map(|c| c.summary).collect()
    };
    assert_eq!(titles("a"), ["a2", "a1"]);
    assert_eq!(titles("b"), ["b1"]);
    assert_eq!(titles(""), ["a2", "b1", "a1"]);
}

#[test]
fn restoring_a_deleted_folder_can_be_undone() {
    let b = Bench::new();
    b.write("lib/deep/x.rs", "x");
    b.write("keep", "k");
    let first = b.commit("first");
    fs::remove_dir_all(b.root().join("lib")).unwrap();
    b.commit("second");
    let j = b.journal();
    actions::restore(&j, &b.root(), &first, Path::new("lib/deep"), &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(b.root().join("lib/deep/x.rs")).unwrap(), "x");
    j.undo(None, false).unwrap();
    assert!(!b.root().join("lib").exists());
}

#[test]
fn restoring_over_uncommitted_work_keeps_it() {
    let b = Bench::new();
    b.write("f", "v1");
    let first = b.commit("first");
    b.write("f", "not committed anywhere");
    let j = b.journal();
    actions::restore(&j, &b.root(), &first, Path::new("f"), &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(b.root().join("f")).unwrap(), "v1");
    j.undo(None, false).unwrap();
    assert_eq!(fs::read_to_string(b.root().join("f")).unwrap(), "not committed anywhere");
}

#[test]
fn status_rolls_up_to_folders() {
    let b = Bench::new();
    b.write("src/a/x.rs", "1");
    b.write("src/y.rs", "1");
    b.write(".gitignore", "out/\n");
    b.commit("first");
    b.write("src/a/x.rs", "2");
    b.write("src/new.rs", "");
    b.write("out/deep/z", "");
    let s = git::snapshot(&b.root()).unwrap();
    let at = |rel: &str| s.status(&b.root().join(rel));
    assert_eq!(at("src/a/x.rs"), Some(Status::Modified));
    assert_eq!(at("src"), Some(Status::Modified));
    assert_eq!(at("src/new.rs"), Some(Status::Untracked));
    assert_eq!(at("src/y.rs"), None);
    assert_eq!(at("out/deep/z"), Some(Status::Ignored));
    assert_eq!(s.changed, 2);
}

#[test]
fn reclaim_refuses_anything_that_might_be_work() {
    let b = Bench::new();
    b.write("ok/package.json", "{}");
    b.write("ok/node_modules/dep/index.js", "x");
    b.write("tracked/package.json", "{}");
    b.write("tracked/node_modules/patched.js", "mine");
    b.write("notrust/target/report.pdf", "not a build folder");
    b.commit("vendored");
    b.write("nested/package.json", "{}");
    Repository::init(b.root().join("nested/node_modules/my-fork")).unwrap();
    b.write("ok/node_modules/dep/more.js", "x");
    // `ok` was committed too, so take it out of the index like a real ignored folder.
    let mut index = b.repo.index().unwrap();
    index.remove_all(["ok/node_modules/*"], None).unwrap();
    index.write().unwrap();

    let found = reclaim::scan(&b.root(), &|| true);
    let mut got: Vec<_> = found
        .iter()
        .map(|j| (j.project.file_name().unwrap().to_str().unwrap().to_owned(), j.blocked.is_some()))
        .collect();
    got.sort();
    assert_eq!(got, [("nested".into(), true), ("ok".into(), false), ("tracked".into(), true)]);

    let (freed, refused) = actions::reclaim(&b.journal(), &found);
    assert_eq!((freed, refused.len()), (2, 2));
    assert!(b.root().join("tracked/node_modules/patched.js").exists());
    assert!(b.root().join("nested/node_modules/my-fork/.git").exists());
    assert!(!b.root().join("ok/node_modules").exists());
}

#[test]
fn unpushed_work_is_counted_on_every_branch() {
    let b = Bench::new();
    b.write("f", "1");
    let first = b.commit("first");
    let oid = git2::Oid::from_str(&first).unwrap();
    b.repo.reference("refs/remotes/origin/main", oid, true, "").unwrap();
    assert_eq!(git::summarize(&b.root()).unwrap().unpushed, 0);
    let c = b.repo.find_commit(oid).unwrap();
    let sig = Signature::now("t", "t@example.com").unwrap();
    b.repo.commit(Some("refs/heads/forgotten"), &sig, &sig, "x", &c.tree().unwrap(), &[&c]).unwrap();
    let s = git::summarize(&b.root()).unwrap();
    assert_eq!(s.unpushed, 1);
    assert!(s.at_risk());
}

#[test]
fn search_respects_gitignore() {
    let b = Bench::new();
    b.write(".gitignore", "dist/\n");
    b.write("src/main.rs", "fn needle() {}\n");
    b.write("dist/main.js", "needle\n");
    let files = search::files(&b.root(), 1000, &|| true);
    assert!(files.iter().any(|f| f.ends_with("main.rs")));
    assert!(!files.iter().any(|f| f.contains("dist") || f.starts_with(".git/")));
    let hits = search::grep(&b.root(), "NEEDLE", false, 10, &|| true).unwrap();
    assert!(hits.is_empty(), "capitals make it case-sensitive");
    let hits = search::grep(&b.root(), "needle(", false, 10, &|| true).unwrap();
    assert_eq!((hits.len(), hits[0].line), (1, 1));
    assert_eq!(search::fuzzy(&files, "smrs", 5)[0].replace('\\', "/"), "src/main.rs");
}

#[test]
fn discarding_can_be_undone_and_spares_untracked_files() {
    let b = Bench::new();
    b.write("src/a.rs", "a");
    b.write("src/gone/b.rs", "b");
    b.write("src/fine.rs", "f");
    b.commit("first");
    b.write("src/a.rs", "hours of work");
    b.write("src/new.rs", "untracked");
    fs::remove_dir_all(b.root().join("src/gone")).unwrap();
    let j = b.journal();
    let read = |rel: &str| fs::read_to_string(b.root().join(rel)).unwrap();

    actions::discard(&j, &b.root(), &[b.root().join("src")], &Progress::default()).unwrap();
    assert_eq!((read("src/a.rs"), read("src/gone/b.rs")), ("a".into(), "b".into()));
    assert_eq!(read("src/new.rs"), "untracked");
    assert_eq!(git::snapshot(&b.root()).unwrap().changed, 1);

    j.undo(None, false).unwrap();
    assert_eq!(read("src/a.rs"), "hours of work");
    assert!(!b.root().join("src/gone").exists());
    let nothing = actions::discard(&j, &b.root(), &[b.root().join("src/fine.rs")], &Progress::default());
    assert!(nothing.is_err());
}

#[test]
fn discarding_goes_back_to_what_is_staged() {
    let b = Bench::new();
    b.write("f", "committed");
    b.commit("first");
    b.write("f", "staged");
    let mut index = b.repo.index().unwrap();
    index.add_path(Path::new("f")).unwrap();
    index.write().unwrap();
    b.write("f", "later");
    actions::discard(&b.journal(), &b.root(), &[b.root()], &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(b.root().join("f")).unwrap(), "staged");
}

#[test]
fn lfs_pointers_are_not_written_over_real_files() {
    let b = Bench::new();
    b.write("big.bin", "version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 1\n");
    b.commit("first");
    b.write("big.bin", "the real content");
    let j = b.journal();
    assert!(actions::discard(&j, &b.root(), &[b.root()], &Progress::default()).is_err());
    assert_eq!(fs::read_to_string(b.root().join("big.bin")).unwrap(), "the real content");
    // A plan that never ran leaves nothing behind.
    assert!(!b.dir.path().join("data/vault/op-1").exists());
}

#[test]
fn compares_disk_and_past_in_any_mix() {
    use foldback_core::compare::{Side, Verdict::*, compare};
    let b = Bench::new();
    b.write("same", "s");
    b.write("text", "a\nb\n");
    b.write("edited", "1");
    b.write("removed", "r");
    b.write("dir/deep/x", "1");
    b.write(".gitignore", "out/\n");
    let first = b.commit("first");
    b.write("text", "a\r\nb\r\n");
    b.write("edited", "2");
    b.write("added", "n");
    b.write("dir/out/junk", "ignored");
    fs::remove_file(b.root().join("removed")).unwrap();
    let past = |id: &str| Side::Past { root: b.root(), id: id.into(), rel: "".into() };
    let disk = Side::Disk(b.root());

    let v = compare(&past(&first), &disk, &|| true).unwrap();
    let got = |n: &str| v[n];
    assert_eq!([got("same"), got("text"), got("dir")], [Same; 3]);
    assert_eq!([got("edited"), got("removed"), got("added")], [Differs, Left, Right]);
    assert!(!v.contains_key(".git"));

    b.write("dir/deep/x", "2");
    assert_eq!(compare(&past(&first), &disk, &|| true).unwrap()["dir"], Differs);
    let second = b.commit("second");
    let v = compare(&past(&first), &past(&second), &|| true).unwrap();
    assert_eq!((v["dir"], v["same"], v["removed"]), (Differs, Same, Left));

    let copy = b.dir.path().join("copy");
    fs::create_dir(&copy).unwrap();
    let j = b.journal();
    let rels = ["dir".into(), "removed".into()];
    actions::copy_from_past(&j, &b.root(), &first, &rels, &copy, Default::default(), &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(copy.join("dir/deep/x")).unwrap(), "1");
    let v = compare(&past(&first), &Side::Disk(copy.clone()), &|| true).unwrap();
    assert_eq!((v["dir"], v["removed"], v["same"]), (Same, Same, Left));
    j.undo(None, false).unwrap();
    assert_eq!(fs::read_dir(copy).unwrap().count(), 0);
}

#[test]
fn deleted_files_are_found_and_come_back() {
    let b = Bench::new();
    b.write("old/lost.rs", "precious");
    b.write("moved.rs", "same content");
    b.write("back.rs", "1");
    b.commit("first");
    fs::remove_dir_all(b.root().join("old")).unwrap();
    fs::remove_file(b.root().join("moved.rs")).unwrap();
    fs::remove_file(b.root().join("back.rs")).unwrap();
    b.write("elsewhere.rs", "same content");
    b.commit("clean up");
    b.write("back.rs", "2");
    b.commit("bring one back");

    let gone = git::deleted(&b.root(), 100, &|| true).unwrap();
    assert_eq!(gone.len(), 1, "moves and returned files are not deletions: {gone:?}");
    assert_eq!((gone[0].path.as_path(), gone[0].by.summary.as_str()), (Path::new("old/lost.rs"), "clean up"));
    actions::restore(&b.journal(), &b.root(), &gone[0].last.id, &gone[0].path, &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(b.root().join("old/lost.rs")).unwrap(), "precious");
}

#[test]
fn blame_names_each_line_and_spots_uncommitted_ones() {
    let b = Bench::new();
    b.write("f", "one\ntwo\n");
    let first = b.commit("first");
    b.write("f", "one\nTWO\n");
    b.commit("second");
    b.write("f", "zero\r\none\r\nTWO\r\n");
    let who = |id: Option<&str>| -> Vec<Option<String>> {
        let lines = git::blame(&b.root(), id, Path::new("f")).unwrap();
        lines.into_iter().map(|l| l.commit.map(|c| c.summary.clone())).collect()
    };
    assert_eq!(who(None), [None, Some("first".into()), Some("second".into())]);
    assert_eq!(who(Some(&first)), [Some("first".into()), Some("first".into())]);
}
