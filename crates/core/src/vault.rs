//! Where deleted and replaced files wait, on the volume they came from.

use crate::{IoCtx, Result};
use std::path::{Path, PathBuf};

pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("FOLDBACK_DATA") {
        return dir.into();
    }
    dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("foldback")
}

/// Reserves a fresh place for `path`. Same volume when possible, so trashing is a rename.
pub fn slot(home: &Path, path: &Path, op: &str, n: usize) -> Result<PathBuf> {
    let name = path.file_name().unwrap_or_default();
    let mut bases = Vec::new();
    if !same_volume(home, path) {
        bases.push(volume_root(path).join(foreign_name()));
    }
    bases.push(home.join("vault"));
    let mut last = None;
    for base in bases {
        let dir = base.join(op).join(n.to_string());
        match create_private(&base).and_then(|()| std::fs::create_dir_all(&dir)) {
            Ok(()) => return Ok(dir.join(name)),
            Err(e) => last = Some((dir, e)),
        }
    }
    let (dir, e) = last.expect("at least one base was tried");
    Err(e).at(dir)
}

/// True for paths inside a vault, which reclaim and search must leave alone.
pub fn is_vault(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".foldback-vault"))
}

fn foreign_name() -> String {
    let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
    let user: String = user.chars().filter(|c| c.is_alphanumeric()).collect();
    format!(".foldback-vault-{user}")
}

#[cfg(unix)]
fn create_private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // On a shared volume someone else could have made this folder first.
    let meta = std::fs::symlink_metadata(dir)?;
    let home_uid = dirs::home_dir().and_then(|h| std::fs::metadata(h).ok()).map(|m| m.uid());
    if !meta.is_dir() || home_uid.is_some_and(|uid| uid != meta.uid() && meta.uid() != 0) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_private(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    path.ancestors().find_map(|p| std::fs::symlink_metadata(p).ok()).map(|m| m.dev())
}

#[cfg(unix)]
fn same_volume(a: &Path, b: &Path) -> bool {
    // A mount point itself lives on its own device, so ask about its parent.
    device(a) == device(b.parent().unwrap_or(b))
}

#[cfg(unix)]
fn volume_root(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or(path);
    let dev = device(parent);
    parent.ancestors().take_while(|p| device(p) == dev).last().unwrap_or(parent).into()
}

#[cfg(not(unix))]
fn volume_root(path: &Path) -> PathBuf {
    path.ancestors().last().unwrap_or(path).into()
}

#[cfg(not(unix))]
fn same_volume(a: &Path, b: &Path) -> bool {
    let lower = |p: &Path| volume_root(p).to_string_lossy().to_lowercase();
    lower(a) == lower(b)
}

pub(crate) fn on_same_volume(from: &Path, to: &Path) -> bool {
    same_volume(to.parent().unwrap_or(to), from)
}
