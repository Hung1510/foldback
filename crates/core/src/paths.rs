//! Turns one path into the spelling some other tool wants.

use crate::{Result, git};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyAs {
    Native,
    Forward,
    Wsl,
    Windows,
    Uri,
    Repo,
    Permalink,
}

impl CopyAs {
    pub const ALL: [(CopyAs, &str); 7] = [
        (CopyAs::Native, "Full path"),
        (CopyAs::Repo, "Path from repository root"),
        (CopyAs::Permalink, "Link on GitHub or GitLab"),
        (CopyAs::Forward, "Path with forward slashes"),
        (CopyAs::Wsl, "WSL path"),
        (CopyAs::Windows, "Windows path"),
        (CopyAs::Uri, "file:// link"),
    ];
}

/// None when that spelling makes no sense for this path.
pub fn spell(path: &Path, how: CopyAs) -> Option<String> {
    let native = path.to_string_lossy().into_owned();
    match how {
        CopyAs::Native => Some(native),
        CopyAs::Forward => Some(native.replace('\\', "/")),
        CopyAs::Wsl => to_wsl(&native),
        CopyAs::Windows => to_windows(&native),
        CopyAs::Uri => {
            let p = native.replace('\\', "/");
            let lead = if p.starts_with('/') { "" } else { "/" };
            Some(format!("file://{lead}{}", percent_encode(&p)))
        }
        CopyAs::Repo => {
            let root = git::root_of(path)?;
            Some(path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/"))
        }
        CopyAs::Permalink => {
            let link: Result<_> = git::root_of(path).map(|r| git::permalink(&r, path))?;
            link.ok()
        }
    }
}

fn to_wsl(p: &str) -> Option<String> {
    let p = p.replace('\\', "/");
    for share in ["//wsl.localhost/", "//wsl$/"] {
        if let Some(rest) = p.strip_prefix(share) {
            return Some(rest.split_once('/').map_or("/".into(), |(_, r)| format!("/{r}")));
        }
    }
    let (drive, rest) = p.split_once(':')?;
    let letter = drive.chars().next().filter(|c| drive.len() == 1 && c.is_ascii_alphabetic())?;
    Some(format!("/mnt/{}{rest}", letter.to_ascii_lowercase()).trim_end_matches('/').into())
}

fn to_windows(p: &str) -> Option<String> {
    let rest = p.strip_prefix("/mnt/")?;
    let (drive, rest) = rest.split_once('/').unwrap_or((rest, ""));
    let letter = drive.chars().next().filter(|c| drive.len() == 1 && c.is_ascii_alphabetic())?;
    Some(format!("{}:\\{}", letter.to_ascii_uppercase(), rest.replace('/', "\\")))
}

pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut n = bytes as f64;
    let mut unit = 0;
    while n >= 1000.0 && unit < UNITS.len() - 1 {
        n /= 1024.0;
        unit += 1;
    }
    if unit == 0 || n >= 100.0 { format!("{n:.0} {}", UNITS[unit]) } else { format!("{n:.1} {}", UNITS[unit]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_and_back() {
        assert_eq!(to_wsl(r"D:\code\app").as_deref(), Some("/mnt/d/code/app"));
        assert_eq!(to_wsl(r"\\wsl$\Ubuntu\home\me").as_deref(), Some("/home/me"));
        assert_eq!(to_wsl("/home/me"), None);
        assert_eq!(to_windows("/mnt/d/code/app").as_deref(), Some(r"D:\code\app"));
        assert_eq!(to_windows("/mnt/data/x"), None);
    }

    #[test]
    fn links_escape_spaces_and_unicode() {
        assert_eq!(percent_encode("a b/é#"), "a%20b/%C3%A9%23");
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1023), "1.0 KB");
        assert_eq!(human_size(5 << 30), "5.0 GB");
    }
}
