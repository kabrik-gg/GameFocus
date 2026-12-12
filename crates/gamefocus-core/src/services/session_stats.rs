use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::models::GameSessionRecord;
use crate::services::config::default_app_data_dir;

const MAX_STORED_SESSIONS: usize = 500;

pub struct SessionStatsService {
    sync: Mutex<()>,
    pub sessions_file_path: PathBuf,
}

impl SessionStatsService {
    pub fn new(config_directory: Option<PathBuf>) -> Self {
        let dir = config_directory.unwrap_or_else(default_app_data_dir);
        Self {
            sync: Mutex::new(()),
            sessions_file_path: dir.join("sessions.json"),
        }
    }

    pub fn load_all(&self) -> Vec<GameSessionRecord> {
        let _guard = self.sync.lock().ok();
        self.load_all_unlocked()
    }

    fn load_all_unlocked(&self) -> Vec<GameSessionRecord> {
        if !self.sessions_file_path.exists() {
            return Vec::new();
        }
        let Ok(json) = fs::read_to_string(&self.sessions_file_path) else {
            return Vec::new();
        };
        let Ok(mut items) = serde_json::from_str::<Vec<GameSessionRecord>>(&json) else {
            return Vec::new();
        };
        items.sort_by(|a, b| b.started_at_utc.cmp(&a.started_at_utc));
        items
    }

    pub fn record_session(&self, record: GameSessionRecord) {
        if record.duration_seconds < 1 {
            return;
        }
        let _guard = self.sync.lock().ok();
        let mut list = self.load_all_unlocked();
        list.insert(0, record);
        if list.len() > MAX_STORED_SESSIONS {
            list.truncate(MAX_STORED_SESSIONS);
        }
        self.save_internal(&list);
    }

    pub fn clear_all(&self) {
        let _guard = self.sync.lock().ok();
        if self.sessions_file_path.exists() {
            let _ = fs::remove_file(&self.sessions_file_path);
        }
    }

    fn save_internal(&self, items: &[GameSessionRecord]) {
        if let Some(dir) = self.sessions_file_path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let temp = self.sessions_file_path.with_extension("json.tmp");
        if let Ok(json) = serde_json::to_string_pretty(items) {
            if fs::write(&temp, json).is_ok() {
                if self.sessions_file_path.exists() {
                    let _ = fs::remove_file(&self.sessions_file_path);
                }
                let _ = fs::rename(&temp, &self.sessions_file_path);
            }
        }
    }
}
