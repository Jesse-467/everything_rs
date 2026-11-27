//! 轻量持久化：保存书签与搜索历史到 %LOCALAPPDATA%\rs_tool_ui\state.json。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::query::BuiltinFilter;

const MAX_HISTORY: usize = 30;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    pub name: String,
    pub query: String,
    pub filter: BuiltinFilter,
    pub use_regex: bool,
    pub case_sensitive: bool,
    pub match_path: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistedState {
    pub history: Vec<String>,
    pub bookmarks: Vec<Bookmark>,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            history: vec![
                "protocol".to_owned(),
                "ext:pdf".to_owned(),
                "需求规格".to_owned(),
            ],
            bookmarks: vec![
                Bookmark {
                    name: "Rust 源码".to_owned(),
                    query: "ext:rs".to_owned(),
                    filter: BuiltinFilter::All,
                    use_regex: false,
                    case_sensitive: false,
                    match_path: false,
                },
                Bookmark {
                    name: "2026 文档报告".to_owned(),
                    query: "2026".to_owned(),
                    filter: BuiltinFilter::Documents,
                    use_regex: false,
                    case_sensitive: false,
                    match_path: true,
                },
            ],
        }
    }
}

impl PersistedState {
    fn storage_path() -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)?;
        Some(base.join("rs_tool_ui").join("state.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::storage_path() else {
            return Self::default();
        };
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::storage_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn push_history(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        self.history.retain(|h| h != trimmed);
        self.history.insert(0, trimmed.to_owned());
        if self.history.len() > MAX_HISTORY {
            self.history.truncate(MAX_HISTORY);
        }
        self.save();
    }

    pub fn add_bookmark(&mut self, bm: Bookmark) {
        self.bookmarks.retain(|b| b.name != bm.name);
        self.bookmarks.push(bm);
        self.save();
    }

    pub fn remove_bookmark(&mut self, idx: usize) {
        if idx < self.bookmarks.len() {
            self.bookmarks.remove(idx);
            self.save();
        }
    }
}