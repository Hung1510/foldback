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

/// SHA-256 of a file in lower-case hex, the way release pages print it.
pub fn sha256(path: &Path, p: &crate::ops::Progress) -> crate::Result<String> {
    use crate::IoCtx;
    use sha2::{Digest, Sha256};
    use std::{io::Read, sync::atomic::Ordering::Relaxed};
    let mut file = std::fs::File::open(path).at(path)?;
    p.total.store(file.metadata().map_or(0, |m| m.len()), Relaxed);
    let (mut hash, mut buf) = (Sha256::new(), vec![0; 1 << 20]);
    loop {
        p.check()?;
        let n = file.read(&mut buf).at(path)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        p.done.fetch_add(n as u64, Relaxed);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
