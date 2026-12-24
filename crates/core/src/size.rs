use rayon::prelude::*;
use std::path::Path;

/// Bytes of every file under `path`. Links count as nothing and are not followed.
pub fn of(path: &Path, keep_going: &(dyn Fn() -> bool + Sync)) -> u64 {
    if !keep_going() {
        return 0;
    }
    let Ok(items) = std::fs::read_dir(path) else { return 0 };
    let (mut bytes, mut dirs) = (0, Vec::new());
    for e in items.flatten() {
        match e.metadata() {
            Ok(m) if m.is_dir() => dirs.push(e.path()),
            Ok(m) if m.is_file() => bytes += m.len(),
            _ => {}
        }
    }
    bytes + dirs.par_iter().map(|d| of(d, keep_going)).sum::<u64>()
}
