use foldback_core::{listing::SortKey, vault};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Look {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub look: Look,
    pub hidden: bool,
    pub inspector: bool,
    pub grid: bool,
    pub folder_sizes: bool,
    pub pins: Vec<PathBuf>,
    /// Program that opens files and folders for editing.
    pub editor: String,
    pub sort: SortKey,
    pub descending: bool,
    pub last_dir: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            look: Look::System,
            hidden: false,
            inspector: true,
            grid: false,
            folder_sizes: false,
            pins: vec![],
            editor: if cfg!(windows) { "code.cmd" } else { "code" }.into(),
            sort: SortKey::Name,
            descending: false,
            last_dir: None,
        }
    }
}

fn file() -> PathBuf {
    vault::data_dir().join("app.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let tmp = file().with_extension("json.new");
        if let Ok(text) = serde_json::to_vec_pretty(self)
            && std::fs::write(&tmp, text).is_ok()
        {
            let _ = std::fs::rename(tmp, file());
        }
    }
}
