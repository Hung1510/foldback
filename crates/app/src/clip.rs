//! Files on the Windows clipboard, in the form Explorer reads and writes.

use std::path::PathBuf;

/// What was copied, and whether it was cut.
pub type Files = (Vec<PathBuf>, bool);

#[cfg(windows)]
mod sys {
    use super::Files;
    use clipboard_win::{Clipboard, options::NoClear, raw};

    const EFFECT: &str = "Preferred DropEffect";
    const COPY: u32 = 1;
    const MOVE: u32 = 2;

    /// Also sets plain text, so pasting into a terminal or editor gives the paths.
    pub fn put(files: &Files) -> Result<(), String> {
        let _open = Clipboard::new_attempts(10).map_err(|e| e.to_string())?;
        let names: Vec<String> = files.0.iter().map(|p| p.display().to_string()).collect();
        raw::empty().map_err(|e| e.to_string())?;
        raw::set_file_list_with(&names, NoClear).map_err(|e| e.to_string())?;
        raw::set_string_with(&names.join("\r\n"), NoClear).map_err(|e| e.to_string())?;
        if let Some(format) = raw::register_format(EFFECT) {
            let effect = if files.1 { MOVE } else { COPY };
            raw::set_without_clear(format.get(), &effect.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn get() -> Option<Files> {
        let _open = Clipboard::new_attempts(10).ok()?;
        let mut paths = Vec::new();
        raw::get_file_list_path(&mut paths).ok()?;
        let mut effect = [0; 4];
        let cut = raw::register_format(EFFECT)
            .is_some_and(|f| raw::get(f.get(), &mut effect).is_ok() && u32::from_le_bytes(effect) & MOVE != 0);
        (!paths.is_empty()).then_some((paths, cut))
    }

    pub fn clear() {
        if let Ok(_open) = Clipboard::new_attempts(10) {
            let _ = raw::empty();
        }
    }
}

#[cfg(windows)]
pub use sys::{clear, get, put};

/// Elsewhere the paths travel as text, which `Cmd::Paste` understands.
#[cfg(not(windows))]
pub fn get() -> Option<Files> {
    None
}

#[cfg(not(windows))]
pub fn clear() {}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn files_survive_the_clipboard() {
        let files = vec![PathBuf::from(r"C:\Windows\notepad.exe"), PathBuf::from(r"C:\Tài liệu\日本.txt")];
        for cut in [true, false] {
            put(&(files.clone(), cut)).unwrap();
            assert_eq!(get(), Some((files.clone(), cut)));
        }
        clear();
        assert_eq!(get(), None);
    }
}
