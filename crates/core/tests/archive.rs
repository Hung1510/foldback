use foldback_core::{actions, journal::Journal, ops::Progress, size};
use std::{fs, io::Write, path::PathBuf};

fn bench() -> (tempfile::TempDir, Journal, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    let j = Journal::open_at(dir.path().join("data"), "test").unwrap();
    (dir, j, work)
}

#[test]
fn zip_round_trip_with_undo() {
    let (_dir, j, work) = bench();
    fs::create_dir_all(work.join("Tài liệu/deep")).unwrap();
    fs::write(work.join("Tài liệu/deep/đ.txt"), "nội dung").unwrap();
    fs::write(work.join("b.txt"), "b").unwrap();
    let quiet = Progress::default();
    actions::compress(&j, &[work.join("Tài liệu"), work.join("b.txt")], &quiet).unwrap();
    assert!(work.join("work.zip").is_file());

    actions::extract(&j, &work.join("work.zip"), &quiet).unwrap();
    assert_eq!(fs::read_to_string(work.join("work/Tài liệu/deep/đ.txt")).unwrap(), "nội dung");
    j.undo(None, false).unwrap();
    j.undo(None, false).unwrap();
    assert!(!work.join("work").exists() && !work.join("work.zip").exists());
}

#[test]
fn a_single_folder_is_not_wrapped_twice() {
    let (_dir, j, work) = bench();
    fs::create_dir(work.join("app")).unwrap();
    fs::write(work.join("app/x"), "x").unwrap();
    actions::compress(&j, &[work.join("app")], &Progress::default()).unwrap();
    actions::extract(&j, &work.join("app.zip"), &Progress::default()).unwrap();
    // `app` is taken, so the new one gets a number instead of merging into it.
    assert!(work.join("app (2)/x").is_file());
}

#[test]
fn hostile_archives_change_nothing() {
    let (dir, j, work) = bench();
    let mut zip = zip::ZipWriter::new(fs::File::create(work.join("evil.zip")).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("fine.txt", opts).unwrap();
    zip.write_all(b"x").unwrap();
    zip.start_file("../../escaped.txt", opts).unwrap();
    zip.write_all(b"x").unwrap();
    zip.finish().unwrap();
    assert!(actions::extract(&j, &work.join("evil.zip"), &Progress::default()).is_err());
    fs::write(work.join("broken.tar.gz"), "not an archive").unwrap();
    assert!(actions::extract(&j, &work.join("broken.tar.gz"), &Progress::default()).is_err());
    assert_eq!(fs::read_dir(&work).unwrap().count(), 2);
    assert!(!dir.path().join("escaped.txt").exists());
    assert!(j.ops().unwrap().is_empty());
}

#[test]
fn tar_links_are_skipped() {
    let (_dir, j, work) = bench();
    let gz = flate2::write::GzEncoder::new(fs::File::create(work.join("t.tgz")).unwrap(), Default::default());
    let mut tar = tar::Builder::new(gz);
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Symlink);
    link.set_size(0);
    tar.append_link(&mut link, "out", "/etc").unwrap();
    let mut file = tar::Header::new_gnu();
    file.set_size(2);
    file.set_mode(0o644);
    file.set_cksum();
    tar.append_data(&mut file, "out/passwd", &b"hi"[..]).unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    actions::extract(&j, &work.join("t.tgz"), &Progress::default()).unwrap();
    assert_eq!(fs::read_to_string(work.join("out/passwd")).unwrap(), "hi");
    assert_eq!(size::of(&work.join("out"), &|| true), 2);
}

#[test]
fn sha256_matches_the_published_value() {
    let (_dir, _j, work) = bench();
    fs::write(work.join("abc"), "abc").unwrap();
    let sum = size::sha256(&work.join("abc"), &Progress::default()).unwrap();
    assert_eq!(sum, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}
