use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedRoom {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModulesConfig {
    #[serde(default = "default_true")]
    pub beamer_regie: bool,
    #[serde(default = "default_true")]
    pub airplay: bool,
    #[serde(default = "default_true")]
    pub office_helper: bool,
}

fn default_true() -> bool {
    true
}

impl Default for ModulesConfig {
    fn default() -> Self {
        Self {
            beamer_regie: true,
            airplay: true,
            office_helper: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppConfig {
    #[serde(default)]
    pub rooms: Vec<SavedRoom>,
    #[serde(default)]
    pub last_mode: Option<String>,
    #[serde(default)]
    pub modules: ModulesConfig,
}

impl AppConfig {
    pub fn data_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("EduToolsAssistent")
    }

    pub fn path() -> PathBuf {
        Self::data_dir().join("config.json")
    }

    fn legacy_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("EduToolsAirPlayConnector").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str(&text) {
                return cfg;
            }
        }
        // Seamless one-way read migration from v1.x path
        if let Ok(text) = fs::read_to_string(Self::legacy_path()) {
            if let Ok(cfg) = serde_json::from_str::<Self>(&text) {
                cfg.save();
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(&path, json);
        }
    }

    pub fn upsert_room(&mut self, name: String, ip: String, port: u16) -> SavedRoom {
        let id = format!("room:{ip}:{port}");
        let room = SavedRoom {
            id: id.clone(),
            name,
            ip,
            port,
        };
        if let Some(existing) = self.rooms.iter_mut().find(|r| r.id == id) {
            *existing = room.clone();
        } else {
            self.rooms.push(room.clone());
        }
        self.save();
        room
    }
}
