use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn fb(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fb"))
        .args(args)
        .current_dir(dir.join("work"))
        .env("FOLDBACK_DATA", dir.join("data"))
        .output()
        .unwrap()
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap()
}

fn bench() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    (dir, work)
}

#[test]
fn remove_undo_and_log() {
    let (dir, work) = bench();
    fs::write(work.join("a.txt"), "a").unwrap();
    assert!(fb(dir.path(), &["--by", "agent", "rm", "a.txt"]).status.success());
    assert!(!work.join("a.txt").exists());

    let log = json(&fb(dir.path(), &["log", "--json"]));
    assert_eq!((&log[0]["by"], &log[0]["state"]), (&"agent".into(), &"applied".into()));

    assert!(fb(dir.path(), &["undo"]).status.success());
    assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "a");
}

#[test]
fn move_does_not_overwrite_unless_forced() {
    let (dir, work) = bench();
    fs::write(work.join("a"), "a").unwrap();
    fs::write(work.join("b"), "b").unwrap();
    let b = || fs::read_to_string(work.join("b")).unwrap();

    assert_eq!(fb(dir.path(), &["mv", "a", "b"]).status.code(), Some(1));
    assert_eq!(b(), "b");
    assert!(fb(dir.path(), &["mv", "--force", "a", "b"]).status.success());
    assert_eq!(b(), "a");
    assert!(fb(dir.path(), &["undo"]).status.success());
    assert_eq!(b(), "b");
}

#[test]
fn errors_are_json_when_asked() {
    let (dir, _) = bench();
    let out = fb(dir.path(), &["--json", "rm", "missing"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(json(&out)["error"].as_str().unwrap().contains("no longer exists"));
}
