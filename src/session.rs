//! Session persistence (`~/.config/kiriterm/session.json`): saves and restores
//! open windows, tabs, split-pane layouts, split ratios, profiles, and working
//! directories across restarts.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::Config;

pub const SESSION_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedSession {
    pub version: u32,
    pub windows: Vec<SavedWindow>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedWindow {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub active_tab: usize,
    pub tabs: Vec<SavedTab>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedTab {
    pub root: SavedLayout,
    pub panes: Vec<SavedPane>,
    pub active_pane: usize,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SavedSplitDir {
    Row,
    Column,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SavedLayout {
    Leaf {
        id: usize,
    },
    Split {
        dir: SavedSplitDir,
        ratio: f32,
        first: Box<SavedLayout>,
        second: Box<SavedLayout>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedPane {
    pub id: usize,
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

impl SavedSession {
    pub fn session_path() -> PathBuf {
        Config::config_dir().join("session.json")
    }

    pub fn load() -> Result<Option<Self>> {
        Self::load_from(&Self::session_path())
    }

    pub fn load_from(path: &Path) -> Result<Option<Self>> {
        if !path.is_file() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let session: Self = serde_json::from_str(&text)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        if session.version != SESSION_VERSION || session.windows.is_empty() {
            return Ok(None);
        }
        Ok(Some(session))
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::session_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self).context("failed to serialize session")?;
        // Write to a sibling temp file then rename so a crash never leaves a
        // half-written session.json.
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        std::fs::write(&tmp, text)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("failed to commit {}", path.display()))?;
        Ok(())
    }

    pub fn clear() {
        let _ = std::fs::remove_file(Self::session_path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_round_trips_through_json() {
        let dir = std::env::temp_dir().join(format!("kiriterm-sess-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("session.json");

        let session = SavedSession {
            version: SESSION_VERSION,
            windows: vec![SavedWindow {
                x: 120.0,
                y: 80.0,
                width: 1100.0,
                height: 720.0,
                active_tab: 1,
                tabs: vec![
                    SavedTab {
                        root: SavedLayout::Leaf { id: 0 },
                        panes: vec![SavedPane {
                            id: 0,
                            profile: "default".into(),
                            cwd: Some("/tmp".into()),
                        }],
                        active_pane: 0,
                    },
                    SavedTab {
                        root: SavedLayout::Split {
                            dir: SavedSplitDir::Row,
                            ratio: 0.35,
                            first: Box::new(SavedLayout::Leaf { id: 1 }),
                            second: Box::new(SavedLayout::Leaf { id: 2 }),
                        },
                        panes: vec![
                            SavedPane {
                                id: 1,
                                profile: "dev".into(),
                                cwd: Some("/usr".into()),
                            },
                            SavedPane {
                                id: 2,
                                profile: "default".into(),
                                cwd: None,
                            },
                        ],
                        active_pane: 2,
                    },
                ],
            }],
        };

        session.save_to(&path).unwrap();
        let loaded = SavedSession::load_from(&path).unwrap().unwrap();
        assert_eq!(loaded, session);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
