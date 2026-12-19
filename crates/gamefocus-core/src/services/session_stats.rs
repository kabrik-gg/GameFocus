use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::models::GameSessionRecord;
use crate::native::win32::atomic_write_file;
use crate::services::config::default_app_data_dir;

const MAX_STORED_SESSIONS: usize = 500;

#[derive(Clone)]
pub struct SessionStatsService {
    sync: Arc<Mutex<()>>,
    pub sessions_file_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadError {
    Io,
    CorruptJson,
}

impl SessionStatsService {
    pub fn new(config_directory: Option<PathBuf>) -> Self {
        let dir = config_directory.unwrap_or_else(default_app_data_dir);
        Self {
            sync: Arc::new(Mutex::new(())),
            sessions_file_path: dir.join("sessions.json"),
        }
    }

    pub fn load_all(&self) -> Vec<GameSessionRecord> {
        let _guard = self.sync.lock().unwrap_or_else(|e| e.into_inner());
        self.try_load_all_unlocked().unwrap_or_default()
    }

    fn try_load_all_unlocked(&self) -> Result<Vec<GameSessionRecord>, LoadError> {
        if !self.sessions_file_path.exists() {
            return Ok(Vec::new());
        }
        let Ok(json) = fs::read_to_string(&self.sessions_file_path) else {
            return Err(LoadError::Io);
        };
        let Ok(mut items) = serde_json::from_str::<Vec<GameSessionRecord>>(&json) else {
            return Err(LoadError::CorruptJson);
        };
        items.sort_by_key(|a| std::cmp::Reverse(a.started_at_utc));
        Ok(items)
    }

    pub fn record_session(&self, record: GameSessionRecord) {
        if record.duration_seconds < 1 {
            return;
        }
        let _guard = self.sync.lock().unwrap_or_else(|e| e.into_inner());
        let mut list = match self.try_load_all_unlocked() {
            Ok(items) => items,
            Err(LoadError::CorruptJson) => {
                let backup = self.sessions_file_path.with_extension("json.corrupt");
                let _ = fs::rename(&self.sessions_file_path, backup);
                Vec::new()
            }
            Err(LoadError::Io) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
                match self.try_load_all_unlocked() {
                    Ok(items) => items,
                    Err(LoadError::CorruptJson) => {
                        let backup = self.sessions_file_path.with_extension("json.corrupt");
                        let _ = fs::rename(&self.sessions_file_path, backup);
                        Vec::new()
                    }
                    Err(LoadError::Io) => return,
                }
            }
        };
        list.insert(0, record);
        if list.len() > MAX_STORED_SESSIONS {
            list.truncate(MAX_STORED_SESSIONS);
        }
        self.save_internal(&list);
    }

    pub fn clear_all(&self) {
        let _guard = self.sync.lock().unwrap_or_else(|e| e.into_inner());
        if self.sessions_file_path.exists() {
            let _ = fs::remove_file(&self.sessions_file_path);
        }
    }

    fn save_internal(&self, items: &[GameSessionRecord]) {
        if let Ok(json) = serde_json::to_string_pretty(items) {
            let _ = atomic_write_file(&self.sessions_file_path, json.as_bytes());
        }
    }
}
