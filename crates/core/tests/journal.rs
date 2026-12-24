use foldback_core::{
    Error, actions,
    journal::{Journal, State},
    ops::{Clash, Progress},
    rename::{Pattern, preview},
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

struct Bench {
    dir: tempfile::TempDir,
    j: Journal,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        let j = Journal::open_at(dir.path().join("data"), "test").unwrap();
        Self { dir, j }
    }
    fn at(&self, rel: &str) -> PathBuf {
        self.dir.path().join("work").join(rel)
    }
    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.at(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }
    /// Every path with its content, to compare the whole folder before and after.
    fn shape(&self) -> Vec<(PathBuf, String)> {
        fn walk(d: &Path, out: &mut Vec<(PathBuf, String)>) {
            for e in fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    out.push((p.clone(), "<dir>".into()));
                    walk(&p, out);
                } else {
                    out.push((p.clone(), fs::read_to_string(&p).unwrap()));
                }
            }
        }
        let mut out = vec![];
        walk(&self.at(""), &mut out);
        out.sort();
        out
    }
    /// Rewrites the log to end after `keep` lines, as if the program died there.
    fn crash_after(&self, keep: usize) {
        let text = fs::read_to_string(self.j.file()).unwrap();
        let mut kept: String = text.lines().take(keep).map(|l| format!("{l}\n")).collect();
        kept.push_str(r#"{"t":"step","id":"#);
        fs::write(self.j.file(), kept).unwrap();
    }
}

fn quiet() -> Progress {
    Progress::default()
}

#[test]
fn every_kind_of_operation_round_trips() {
    let b = Bench::new();
    b.write("a.txt", "a");
    b.write("dir/deep/b.txt", "b");
    b.write("dest/a.txt", "old a");
    let before = b.shape();
    let (a, dir, dest) = (b.at("a.txt"), b.at("dir"), b.at("dest"));

    actions::copy(&b.j, &[a.clone(), dir.clone()], &dest, Clash::Replace, &quiet()).unwrap();
    actions::trash(&b.j, &[a, dir], &quiet()).unwrap();
    actions::create(&b.j, &b.at("new"), true).unwrap();
    actions::create(&b.j, &b.at("new/empty.rs"), false).unwrap();
    actions::rename_one(&b.j, &b.at("dest/a.txt"), "z.txt").unwrap();
    actions::move_to(&b.j, &[b.at("dest/z.txt")], &b.at("new"), Clash::Refuse, &quiet()).unwrap();
    let after = b.shape();
    assert_eq!(fs::read_to_string(b.at("new/z.txt")).unwrap(), "a");

    for _ in 0..6 {
        b.j.undo(None, false).unwrap();
    }
    assert_eq!(b.shape(), before);
    for _ in 0..6 {
        b.j.redo().unwrap();
    }
    assert_eq!(b.shape(), after);
    for _ in 0..6 {
        b.j.undo(None, false).unwrap();
    }
    assert_eq!(b.shape(), before);
}

#[test]
fn undo_works_from_another_process() {
    let b = Bench::new();
    let f = b.write("a.txt", "a");
    actions::trash(&b.j, std::slice::from_ref(&f), &quiet()).unwrap();
    let other = Journal::open_at(b.dir.path().join("data"), "other").unwrap();
    other.undo(None, false).unwrap();
    assert_eq!(fs::read_to_string(f).unwrap(), "a");
}

#[test]
fn undoing_a_copy_keeps_your_edits() {
    let b = Bench::new();
    let f = b.write("a.txt", "a");
    fs::create_dir(b.at("d")).unwrap();
    actions::copy(&b.j, std::slice::from_ref(&f), &b.at("d"), Clash::Refuse, &quiet()).unwrap();
    fs::write(b.at("d/a.txt"), "edited since").unwrap();
    assert!(matches!(b.j.undo(None, false), Err(Error::Changed(_))));
    assert_eq!(fs::read_to_string(b.at("d/a.txt")).unwrap(), "edited since");

    // Forced, the edited copy still goes to the vault, so redo has it.
    b.j.undo(None, true).unwrap();
    assert!(!b.at("d/a.txt").exists());
    b.j.redo().unwrap();
    assert_eq!(fs::read_to_string(b.at("d/a.txt")).unwrap(), "edited since");
}

#[test]
fn undo_never_overwrites_a_newer_file() {
    let b = Bench::new();
    let f = b.write("a.txt", "old");
    actions::trash(&b.j, std::slice::from_ref(&f), &quiet()).unwrap();
    fs::write(&f, "new").unwrap();
    assert!(matches!(b.j.undo(None, false), Err(Error::Exists(_))));
    assert_eq!(fs::read_to_string(&f).unwrap(), "new");
    // Once the name is free again the same undo goes through.
    fs::rename(&f, b.at("moved")).unwrap();
    b.j.undo(None, false).unwrap();
    assert_eq!(fs::read_to_string(&f).unwrap(), "old");
}

#[test]
fn copies_survive_when_the_original_is_gone() {
    let b = Bench::new();
    let f = b.write("a.txt", "only copy");
    fs::create_dir(b.at("d")).unwrap();
    let id = actions::copy(&b.j, std::slice::from_ref(&f), &b.at("d"), Clash::Refuse, &quiet()).unwrap();
    fs::remove_file(&f).unwrap();
    b.j.undo(Some(id), false).unwrap();
    b.j.redo().unwrap();
    assert_eq!(fs::read_to_string(b.at("d/a.txt")).unwrap(), "only copy");
}

#[test]
fn a_failure_half_way_puts_everything_back() {
    let b = Bench::new();
    let good = b.write("good.txt", "g");
    fs::create_dir_all(b.at("d")).unwrap();
    // A socket cannot be copied, so the second item fails after the first worked.
    #[cfg(unix)]
    let _socket = std::os::unix::net::UnixListener::bind(b.at("sock")).unwrap();
    if cfg!(unix) {
        let r = actions::copy(&b.j, &[good, b.at("sock")], &b.at("d"), Clash::Refuse, &quiet());
        assert!(matches!(r, Err(Error::Refused(_))));
        assert_eq!(fs::read_dir(b.at("d")).unwrap().count(), 0);
        assert_eq!(b.j.ops().unwrap()[0].state, State::Failed);
        assert!(b.j.undo(None, false).is_err());
    }
}

#[test]
fn a_crash_at_any_point_can_be_undone() {
    // Lines: op, run, step, step, step, end. Try dying after each one that matters.
    for keep in 2..=5 {
        let b = Bench::new();
        let files: Vec<_> = ["a", "b", "c"].iter().map(|n| b.write(n, n)).collect();
        let before = b.shape();
        actions::trash(&b.j, &files, &quiet()).unwrap();
        // The log lost its tail. Put back what had not happened yet, bar the step in flight.
        let steps = b.j.ops().unwrap()[0].steps.clone();
        for s in steps.iter().skip(keep - 1) {
            if let foldback_core::ops::Step::Move { from, to } = s {
                fs::rename(to, from).unwrap();
            }
        }
        b.crash_after(keep);
        assert_eq!(b.j.ops().unwrap()[0].state, State::Interrupted, "keep {keep}");
        b.j.undo(None, false).unwrap();
        assert_eq!(b.shape(), before, "keep {keep}");
        assert_eq!(b.j.ops().unwrap()[0].state, State::Undone);
    }
}

#[test]
fn a_crash_during_undo_is_finished_by_the_next_undo() {
    let b = Bench::new();
    let files: Vec<_> = ["a", "b", "c"].iter().map(|n| b.write(n, n)).collect();
    let before = b.shape();
    actions::trash(&b.j, &files, &quiet()).unwrap();
    let lines = fs::read_to_string(b.j.file()).unwrap().lines().count();
    b.j.undo(None, false).unwrap();
    // Died after the first of three undo steps.
    let steps = b.j.ops().unwrap()[0].steps.clone();
    for s in &steps[1..] {
        if let foldback_core::ops::Step::Move { from, to } = s {
            fs::rename(to, from).unwrap();
        }
    }
    b.crash_after(lines + 2);
    b.j.undo(None, false).unwrap();
    assert_eq!(b.shape(), before);
}

#[test]
fn a_blocked_undo_leaves_the_operation_undoable() {
    let b = Bench::new();
    fs::create_dir(b.at("d")).unwrap();
    actions::create(&b.j, &b.at("d/new"), true).unwrap();
    b.write("d/new/mine.txt", "x");
    assert!(b.j.undo(None, false).is_err());
    assert_eq!(b.j.ops().unwrap()[0].state, State::Applied);
    fs::remove_file(b.at("d/new/mine.txt")).unwrap();
    b.j.undo(None, false).unwrap();
    assert!(!b.at("d/new").exists());
}

#[test]
fn cannot_copy_a_folder_into_itself() {
    let b = Bench::new();
    b.write("d/sub/x", "x");
    let r = actions::copy(&b.j, &[b.at("d")], &b.at("d/sub"), Clash::Refuse, &quiet());
    assert!(matches!(r, Err(Error::IntoItself(_))));
}

#[test]
fn replacing_a_folder_with_its_own_content_is_refused() {
    let b = Bench::new();
    b.write("x/x/file", "keep me");
    let before = b.shape();
    let r = actions::move_to(&b.j, &[b.at("x/x")], &b.at(""), Clash::Replace, &quiet());
    assert!(r.is_err());
    assert_eq!(b.shape(), before);
}

#[test]
fn swapping_names_works_and_undoes() {
    let b = Bench::new();
    let files = [b.write("1.txt", "one"), b.write("2.txt", "two")];
    let before = b.shape();
    let mut plans = preview(&files, &Pattern::default()).unwrap();
    plans[0].to = files[1].clone();
    plans[1].to = files[0].clone();
    actions::rename_all(&b.j, &plans).unwrap();
    assert_eq!(fs::read_to_string(&files[0]).unwrap(), "two");
    assert_eq!(b.shape().len(), 2);
    b.j.undo(None, false).unwrap();
    assert_eq!(b.shape(), before);
}

#[test]
fn rename_preview_spots_clashes() {
    let b = Bench::new();
    let files = [b.write("a1.txt", ""), b.write("a2.txt", "")];
    b.write("b.txt", "");
    let p = Pattern { find: r"a\d".into(), replace: "b".into(), regex: true, ..Default::default() };
    assert!(preview(&files, &p).unwrap().iter().all(|p| p.problem.is_some()));
    assert_eq!(preview(&files[..1], &p).unwrap()[0].problem, Some("already exists"));
}

#[test]
fn keep_both_numbers_the_copy() {
    let b = Bench::new();
    let f = b.write("a.tar", "a");
    actions::copy(&b.j, std::slice::from_ref(&f), &b.at(""), Clash::Refuse, &quiet()).unwrap();
    actions::copy(&b.j, &[f], &b.at(""), Clash::Refuse, &quiet()).unwrap();
    assert!(b.at("a (2).tar").exists() && b.at("a (3).tar").exists());
}

#[test]
fn purge_empties_the_vault_and_says_so() {
    let b = Bench::new();
    let f = b.write("big", "0123456789");
    actions::trash(&b.j, &[f], &quiet()).unwrap();
    assert_eq!(b.j.purge(Duration::from_secs(3600)).unwrap(), 0);
    assert!(b.j.vault_size() >= 10);
    assert!(b.j.purge(Duration::ZERO).unwrap() >= 10);
    assert_eq!(b.j.ops().unwrap()[0].state, State::Purged);
    assert!(b.j.undo(Some(1), false).is_err());
}

#[test]
fn copies_keep_their_times() {
    let b = Bench::new();
    let f = b.write("a", "a");
    let old = filetime::FileTime::from_unix_time(1_000_000_000, 0);
    filetime::set_file_mtime(&f, old).unwrap();
    fs::create_dir(b.at("d")).unwrap();
    actions::copy(&b.j, &[f], &b.at("d"), Clash::Refuse, &quiet()).unwrap();
    let meta = fs::metadata(b.at("d/a")).unwrap();
    assert_eq!(filetime::FileTime::from_last_modification_time(&meta), old);
}
