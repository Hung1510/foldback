//! Zip and tar. Archives come from strangers, so names are checked and links are never created.

use crate::{Error, IoCtx, Result, ops::Progress, rename::name_problem};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

const TARS: [&str; 3] = [".tar.gz", ".tgz", ".tar"];

/// The name without its archive ending, or None if this is not an archive we can open.
pub fn stem(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let end = TARS.iter().chain(&[".zip"]).find(|e| lower.ends_with(**e))?;
    let stem = &name[..name.len() - end.len()];
    (!stem.is_empty()).then(|| stem.to_owned())
}

fn bad(path: &Path, why: impl std::fmt::Display) -> Error {
    Error::Refused(format!("{}: {why}", path.file_name().unwrap_or_default().to_string_lossy()))
}

/// Unpacks into `dest`, which must not exist yet.
pub fn extract(file: &Path, dest: &Path, p: &Progress) -> Result<()> {
    std::fs::create_dir(dest).at(dest)?;
    let input = BufReader::new(File::open(file).at(file)?);
    let lower = file.to_string_lossy().to_lowercase();
    if lower.ends_with(".zip") {
        unzip(file, input, dest, p)
    } else if lower.ends_with(".tar") {
        untar(file, input, dest, p)
    } else {
        untar(file, flate2::bufread::MultiGzDecoder::new(input), dest, p)
    }
}

fn unzip(file: &Path, input: BufReader<File>, dest: &Path, p: &Progress) -> Result<()> {
    let mut zip = zip::ZipArchive::new(input).map_err(|e| bad(file, e))?;
    let total = (0..zip.len()).filter_map(|i| zip.by_index(i).ok().map(|f| f.size())).fold(0u64, u64::saturating_add);
    p.total.store(total, Relaxed);
    for i in 0..zip.len() {
        let mut item = zip.by_index(i).map_err(|e| bad(file, e))?;
        if item.is_symlink() {
            continue;
        }
        let name = item.enclosed_name().ok_or_else(|| bad(file, "has a file that points outside the archive"))?;
        let Some(to) = place(file, dest, &name)? else { continue };
        if item.is_dir() {
            std::fs::create_dir_all(&to).at(&to)?;
        } else {
            let run = item.unix_mode().is_some_and(|m| m & 0o111 != 0);
            write(&mut item, &to, run, p)?;
        }
    }
    Ok(())
}

fn untar(file: &Path, input: impl Read, dest: &Path, p: &Progress) -> Result<()> {
    let mut tar = tar::Archive::new(input);
    for item in tar.entries().map_err(|e| bad(file, e))? {
        let mut item = item.map_err(|e| bad(file, e))?;
        let kind = item.header().entry_type();
        if !(kind.is_file() || kind.is_dir() || kind.is_contiguous()) {
            continue;
        }
        let name = item.path().map_err(|e| bad(file, e))?.into_owned();
        let Some(to) = place(file, dest, &name)? else { continue };
        if kind.is_dir() {
            std::fs::create_dir_all(&to).at(&to)?;
        } else {
            let run = item.header().mode().is_ok_and(|m| m & 0o111 != 0);
            write(&mut item, &to, run, p)?;
        }
    }
    Ok(())
}

/// Where an entry goes. None for the archive's own root, an error for anything that would escape.
fn place(file: &Path, dest: &Path, name: &Path) -> Result<Option<PathBuf>> {
    let mut to = dest.to_path_buf();
    for part in name.components() {
        match part {
            Component::Normal(n) => {
                // `a.txt:b` or `con` mean something other than a file on Windows.
                if cfg!(windows)
                    && let Some(why) = name_problem(&n.to_string_lossy())
                {
                    return Err(bad(file, format!("\"{}\" {why}", n.to_string_lossy())));
                }
                to.push(n);
            }
            Component::CurDir => {}
            _ => return Err(bad(file, "has a file that points outside the archive")),
        }
    }
    Ok((to != dest).then_some(to))
}

fn write(from: &mut impl Read, to: &Path, run: bool, p: &Progress) -> Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).at(dir)?;
    }
    if let Ok(mut c) = p.current.lock() {
        *c = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
    }
    let mut out = File::create(to).at(to)?;
    pump(from, &mut out, to, p)?;
    #[cfg(unix)]
    if run {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755)).at(to)?;
    }
    let _ = run;
    Ok(())
}

fn pump(from: &mut impl Read, to: &mut impl Write, path: &Path, p: &Progress) -> Result<()> {
    let mut buf = vec![0; 256 << 10];
    loop {
        p.check()?;
        let n = from.read(&mut buf).at(path)?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&buf[..n]).at(path)?;
        p.done.fetch_add(n as u64, Relaxed);
    }
}

/// Writes a zip of `paths` to `dest`. Links are left out.
pub fn compress(paths: &[PathBuf], dest: &Path, p: &Progress) -> Result<()> {
    let total = paths.iter().filter_map(|f| crate::ops::fingerprint(f).ok()).map(|f| f.bytes).sum();
    p.total.store(total, Relaxed);
    let mut zip = zip::ZipWriter::new(BufWriter::new(File::create_new(dest).at(dest)?));
    let mut stack: Vec<(PathBuf, String)> = paths
        .iter()
        .rev()
        .map(|f| (f.clone(), f.file_name().unwrap_or_default().to_string_lossy().into_owned()))
        .collect();
    while let Some((path, name)) = stack.pop() {
        p.check()?;
        let meta = std::fs::symlink_metadata(&path).at(&path)?;
        let mut opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(meta.len() >= u64::from(u32::MAX));
        if let Some(t) = meta.modified().ok().and_then(dos_time) {
            opts = opts.last_modified_time(t);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            opts = opts.unix_permissions(meta.permissions().mode() & 0o777);
        }
        if meta.is_dir() {
            zip.add_directory(format!("{name}/"), opts).map_err(|e| bad(dest, e))?;
            for e in std::fs::read_dir(&path).at(&path)?.flatten() {
                stack.push((e.path(), format!("{name}/{}", e.file_name().to_string_lossy())));
            }
        } else if meta.is_file() {
            if let Ok(mut c) = p.current.lock() {
                c.clone_from(&name);
            }
            zip.start_file(name, opts).map_err(|e| bad(dest, e))?;
            pump(&mut File::open(&path).at(&path)?, &mut zip, &path, p)?;
        }
    }
    zip.finish().map_err(|e| bad(dest, e))?.flush().at(dest)
}

/// Zip stores local time. Falls back to UTC where the offset cannot be read safely.
fn dos_time(t: std::time::SystemTime) -> Option<zip::DateTime> {
    let t = time::OffsetDateTime::from(t);
    let t = time::UtcOffset::local_offset_at(t).map_or(t, |o| t.to_offset(o));
    let year = u16::try_from(t.year()).ok()?;
    zip::DateTime::from_date_and_time(year, t.month().into(), t.day(), t.hour(), t.minute(), t.second()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems() {
        assert_eq!(stem("a.tar.gz").as_deref(), Some("a"));
        assert_eq!(stem("My.App.ZIP").as_deref(), Some("My.App"));
        assert_eq!(stem(".zip"), None);
        assert_eq!(stem("notes.txt"), None);
    }

    #[test]
    fn nothing_escapes() {
        let (f, d) = (Path::new("x.zip"), Path::new("/d"));
        assert!(place(f, d, Path::new("../evil")).is_err());
        assert!(place(f, d, Path::new("a/../../evil")).is_err());
        assert!(place(f, d, Path::new("/etc/passwd")).is_err());
        assert_eq!(place(f, d, Path::new("./a/b")).unwrap(), Some("/d/a/b".into()));
        assert_eq!(place(f, d, Path::new("./")).unwrap(), None);
    }
}
