use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, MutexGuard};

use gamefocus_core::models::{
    file_stem_or_name, generate_hex_id, AppConfig, AppRule, GameEntry, GameProfileMode,
    GameProfileOverride, GameSessionRecord, GameSource, MonitorSnapshot, ThrottleAction,
};
use gamefocus_core::native::win32::{to_wide_null, CREATE_NO_WINDOW};
use gamefocus_core::services::config::ConfigService;
use gamefocus_core::services::diagnostics::{DiagnosticCheckItem, SystemDiagnosticsService};
use gamefocus_core::services::discord_games::DiscordDatabaseStats;
use gamefocus_core::services::power_plan::PowerPlanService;
use gamefocus_core::services::process_controller::RunningProcessSnapshot;
use gamefocus_core::services::protected::ProtectedProcesses;
use gamefocus_core::services::rules::{RulePresetKind, RulesEngine};
use gamefocus_core::services::torrent::TorrentControlService;
use gamefocus_core::services::updater::{
    check_latest_release, is_safe_release_url, UpdateCheckResult,
};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::hotkeys::try_parse_hotkey;
use crate::state::{
    close_or_unload_main_window, emit_if_window_open, redact_config_for_ui,
    shutdown_application_cleanly, AppState, BootstrapPayload, TORRENT_PASSWORD_PLACEHOLDER,
};
use crate::theme::resolve_theme_mode;

#[derive(Debug, Clone, Serialize)]
pub struct GamesSyncPayload {
    pub config: AppConfig,
    pub discovered_games: Vec<GameEntry>,
    pub gpu_preferences: HashMap<String, bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionFeedback {
    pub ok: bool,
    pub message: String,
    pub config: Option<AppConfig>,
    pub discord_stats: Option<DiscordDatabaseStats>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredGamesPayload {
    pub discovered_games: Vec<GameEntry>,
    pub gpu_preferences: HashMap<String, bool>,
}

pub(crate) fn publish_discovered_games(
    app: &AppHandle,
    state: &AppState,
    mut games: Vec<GameEntry>,
) -> DiscoveredGamesPayload {
    let _transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let config = state.current_config();
    if !config.discover_game_bar_games {
        games.retain(|game| game.source != GameSource::GameBar);
    }
    state.monitor.update_discovered_games(games.clone());
    AppState::sync_discovered_game_flags(&config, &mut games);
    state.inner.lock().unwrap_or_else(|e| e.into_inner()).discovered_games = games.clone();
    state.monitor.trigger_immediate_tick_async();
    let payload = DiscoveredGamesPayload {
        gpu_preferences: state.compute_gpu_preferences(&config, &games),
        discovered_games: games,
    };
    emit_if_window_open(app, "games-updated", &payload);
    payload
}

pub(crate) fn persist_and_apply_config(
    app: &AppHandle,
    state: &AppState,
    _transaction: &MutexGuard<'_, ()>,
    mut new_cfg: AppConfig,
    re_evaluate: bool,
) -> Result<(AppConfig, String, bool, bool), String> {
    let (prev_cfg, prev_startup_synced) = {
        let g = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.config.clone(), g.startup_synced)
    };
    if new_cfg.torrent_password == TORRENT_PASSWORD_PLACEHOLDER {
        new_cfg.torrent_password = prev_cfg.torrent_password.clone();
    }
    ConfigService::normalize(&mut new_cfg);
    state.config_service.save(&new_cfg)?;

    let startup_changed = prev_cfg.start_with_windows != new_cfg.start_with_windows
        || prev_cfg.start_minimized_to_tray != new_cfg.start_minimized_to_tray;
    let startup_synced = if startup_changed {
        state
            .startup_service
            .set_enabled(new_cfg.start_with_windows, new_cfg.start_minimized_to_tray)
    } else {
        prev_startup_synced
    };

    let hotkey_ok = state
        .tray
        .update_hotkey(new_cfg.global_hotkey_enabled, &new_cfg.global_hotkey_preset);

    let resolved_theme = resolve_theme_mode(new_cfg.theme_preference).to_string();

    let config_revision = {
        let mut guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        AppState::sync_discovered_game_flags(&new_cfg, &mut guard.discovered_games);
        guard.config = new_cfg.clone();
        guard.startup_synced = startup_synced;
        guard.hotkey_ok = hotkey_ok;
        guard.config_revision += 1;
        guard.config_revision
    };

    state.monitor.update_config(new_cfg.clone());
    if re_evaluate {
        state.monitor.trigger_immediate_tick_async();
    }

    let redacted = redact_config_for_ui(&new_cfg);
    emit_if_window_open(app, "config-updated", serde_json::json!({
        "config": &redacted,
        "config_revision": config_revision,
        "resolved_theme": &resolved_theme,
        "hotkey_ok": hotkey_ok,
        "startup_synced": startup_synced,
    }));
    Ok((redacted, resolved_theme, hotkey_ok, startup_synced))
}

#[tauri::command]
pub fn get_bootstrap_state(state: State<'_, AppState>) -> BootstrapPayload {
    state.build_bootstrap_payload()
}

#[tauri::command]
pub fn get_monitor_snapshot(state: State<'_, AppState>) -> MonitorSnapshot {
    state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .latest_snapshot
        .clone()
}

#[tauri::command]
pub async fn update_config(
    app: AppHandle,
    patch: serde_json::Map<String, serde_json::Value>,
    re_evaluate: Option<bool>,
) -> Result<BootstrapPayload, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
        let config = ConfigService::apply_patch(&state.current_config(), patch)?;
        persist_and_apply_config(&app, &state, &transaction, config, re_evaluate.unwrap_or(true))?;
        Ok(state.build_bootstrap_payload())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn toggle_force_mode(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    toggle_force_mode_impl(&app, &state)
}

pub(crate) fn toggle_force_mode_impl(app: &AppHandle, state: &AppState) -> Result<bool, String> {
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let new_val = !state.monitor.is_force_game_mode();
    if new_val {
        let mut config = state.current_config();
        if !config.monitoring_enabled {
            config.monitoring_enabled = true;
            persist_and_apply_config(app, state, &transaction, config, false)?;
        }
    }
    state.monitor.set_force_game_mode(new_val);
    state.monitor.trigger_immediate_tick_async();
    Ok(new_val)
}

#[tauri::command]
pub fn toggle_temporary_pause(state: State<'_, AppState>) -> bool {
    if state.monitor.is_temporarily_paused() {
        state.monitor.cancel_temporary_pause();
        state.monitor.trigger_immediate_tick_async();
        false
    } else {
        state.monitor.pause_temporarily(300);
        state.monitor.trigger_immediate_tick_async();
        true
    }
}

#[tauri::command]
pub fn toggle_monitoring(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppConfig, String> {
    toggle_monitoring_impl(&app, &state)
}

pub(crate) fn toggle_monitoring_impl(app: &AppHandle, state: &AppState) -> Result<AppConfig, String> {
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    cfg.monitoring_enabled = !cfg.monitoring_enabled;
    let (saved, _, _, _) = persist_and_apply_config(app, state, &transaction, cfg, true)?;
    Ok(saved)
}

#[tauri::command]
pub fn accept_suggested_game(
    app: AppHandle,
    state: State<'_, AppState>,
    executable_path: String,
    display_name: String,
) -> Result<GamesSyncPayload, String> {
    let exe_norm = AppRule::normalize_process_name(Some(&executable_path));
    if exe_norm.is_empty() {
        return Err("Некорректный путь исполняемого файла".to_string());
    }
    if ProtectedProcesses::is_hard_protected(&exe_norm) {
        return Err("Системный или защищённый процесс нельзя добавить как игру.".to_string());
    }

    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    let already_exists = cfg.manual_games.iter().any(|g| {
        g.executable_path
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(&executable_path))
            || g.executable_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&exe_norm))
    });

    if !already_exists {
        let title = if display_name.trim().is_empty() {
            file_stem_or_name(&executable_path)
        } else {
            display_name.trim().to_string()
        };
        cfg.manual_games.push(GameEntry {
            id: format!("manual:{}", generate_hex_id()),
            name: title,
            source: GameSource::Manual,
            install_directory: Path::new(&executable_path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned()),
            executable_names: vec![exe_norm],
            executable_path: Some(executable_path),
            is_manual: true,
            is_enabled: true,
        });
    }

    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    let discovered = state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .discovered_games
        .clone();
    let gpu_preferences = state.compute_gpu_preferences(&saved, &discovered);
    Ok(GamesSyncPayload {
        config: saved,
        discovered_games: discovered,
        gpu_preferences,
    })
}

#[tauri::command]
pub fn dismiss_suggested_game(
    app: AppHandle,
    state: State<'_, AppState>,
    process_name: String,
) -> Result<AppConfig, String> {
    let norm = AppRule::normalize_process_name(Some(&process_name));
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    if !norm.is_empty() {
        cfg.dismissed_suggested_games.insert(norm);
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    Ok(saved)
}

#[tauri::command]
pub fn whitelist_process(
    app: AppHandle,
    state: State<'_, AppState>,
    process_name: String,
    note: Option<String>,
) -> Result<AppConfig, String> {
    let norm = AppRule::normalize_process_name(Some(&process_name));
    if norm.is_empty() {
        return Err("Пустое имя процесса".to_string());
    }
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    if let Some(existing) = cfg
        .rules
        .iter_mut()
        .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
    {
        existing.action = ThrottleAction::Ignore;
    } else {
        cfg.rules.push(AppRule::new(
            &norm,
            ThrottleAction::Ignore,
            note.as_deref().unwrap_or("Добавлено из обзора"),
        ));
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    state
        .monitor
        .log_external_message(&format!("{}.exe добавлен в белый список", norm));
    Ok(saved)
}

#[tauri::command]
pub fn exempt_process_for_session(state: State<'_, AppState>, pid: u32) {
    state.monitor.exempt_pid_for_session(pid);
    state.monitor.trigger_immediate_tick_async();
}

#[tauri::command]
pub async fn rescan_games(app: AppHandle) -> Result<DiscoveredGamesPayload, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let list = state.discovery_service.discover_games_with_options(
            None,
            None,
            state.current_config().discover_game_bar_games,
        );
        let payload = publish_discovered_games(&app, &state, list);
        state.monitor.log_external_message(&format!(
            "Поиск игр завершён: найдено {}",
            payload.discovered_games.len()
        ));
        payload
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn pick_manual_game_exe(app: AppHandle) -> Result<Option<GamesSyncPayload>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = rfd::FileDialog::new()
            .add_filter("Исполняемые файлы", &["exe"])
            .set_title("Выберите .exe файл игры")
            .pick_file();
        let Some(path) = picked else {
            return Ok(None);
        };
        let state = app.state::<AppState>();
        let payload = add_manual_game_internal(&app, &state, &path.to_string_lossy())?;
        Ok(Some(payload))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn add_manual_game_path(
    app: AppHandle,
    state: State<'_, AppState>,
    exe_path: String,
) -> Result<GamesSyncPayload, String> {
    add_manual_game_internal(&app, &state, &exe_path)
}

fn add_manual_game_internal(
    app: &AppHandle,
    state: &AppState,
    exe_path: &str,
) -> Result<GamesSyncPayload, String> {
    let trimmed = exe_path.trim();
    if trimmed.is_empty() {
        return Err("Путь к файлу пуст".to_string());
    }
    let norm = AppRule::normalize_process_name(Some(trimmed));
    if norm.is_empty() {
        return Err("Некорректное имя процесса".to_string());
    }
    if ProtectedProcesses::is_hard_protected(&norm) {
        return Err(format!("Процесс {}.exe защищён и не может быть игрой", norm));
    }

    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    let exists = cfg.manual_games.iter().any(|g| {
        g.executable_path
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
            || g.executable_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&norm))
    });

    if !exists {
        let name = file_stem_or_name(trimmed);
        cfg.manual_games.push(GameEntry {
            id: format!("manual:{}", generate_hex_id()),
            name: name.clone(),
            source: GameSource::Manual,
            install_directory: Path::new(trimmed)
                .parent()
                .map(|p| p.to_string_lossy().into_owned()),
            executable_names: vec![norm],
            executable_path: Some(trimmed.to_string()),
            is_manual: true,
            is_enabled: true,
        });
        state
            .monitor
            .log_external_message(&format!("Добавлена игра вручную: {}", name));
    }

    let (saved, _, _, _) = persist_and_apply_config(app, state, &transaction, cfg, true)?;
    let discovered = state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .discovered_games
        .clone();
    let gpu_preferences = state.compute_gpu_preferences(&saved, &discovered);
    Ok(GamesSyncPayload {
        config: saved,
        discovered_games: discovered,
        gpu_preferences,
    })
}

#[tauri::command]
pub fn set_game_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    is_manual: bool,
    enabled: bool,
) -> Result<GamesSyncPayload, String> {
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    if is_manual {
        if let Some(g) = cfg.manual_games.iter_mut().find(|g| g.id == id) {
            g.is_enabled = enabled;
        }
    } else if enabled {
        cfg.disabled_discovered_game_ids.remove(&id);
        cfg.enabled_discovered_game_ids.insert(id);
    } else {
        cfg.enabled_discovered_game_ids.remove(&id);
        cfg.disabled_discovered_game_ids.insert(id);
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    let discovered = state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .discovered_games
        .clone();
    let gpu_preferences = state.compute_gpu_preferences(&saved, &discovered);
    Ok(GamesSyncPayload {
        config: saved,
        discovered_games: discovered,
        gpu_preferences,
    })
}

#[tauri::command]
pub fn set_game_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    profile: GameProfileMode,
) -> Result<AppConfig, String> {
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    if profile == GameProfileMode::Default {
        cfg.game_profiles.remove(&id);
    } else {
        cfg.game_profiles.insert(id.clone(), profile);
    }
    if let Some(ov) = cfg.game_profile_overrides.get_mut(&id) {
        ov.mode = profile;
        if ov.is_empty() {
            cfg.game_profile_overrides.remove(&id);
        }
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    Ok(saved)
}

#[tauri::command]
pub fn set_game_profile_override(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    profile_override: GameProfileOverride,
) -> Result<AppConfig, String> {
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    if profile_override.is_empty() {
        cfg.game_profile_overrides.remove(&id);
        cfg.game_profiles.remove(&id);
    } else {
        if profile_override.mode == GameProfileMode::Default {
            cfg.game_profiles.remove(&id);
        } else {
            cfg.game_profiles.insert(id.clone(), profile_override.mode);
        }
        cfg.game_profile_overrides.insert(id, profile_override);
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    Ok(saved)
}

#[tauri::command]
pub fn set_game_gpu_preference(
    state: State<'_, AppState>,
    executable_path: String,
    high_performance: bool,
) -> HashMap<String, bool> {
    let _ = state
        .gpu_preference_service
        .set_high_performance(Some(&executable_path), high_performance);
    let guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
    state.compute_gpu_preferences(&guard.config, &guard.discovered_games)
}

#[tauri::command]
pub fn remove_manual_game(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<GamesSyncPayload, String> {
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    cfg.manual_games.retain(|g| g.id != id);
    cfg.game_profiles.remove(&id);
    cfg.game_profile_overrides.remove(&id);
    cfg.per_game_rules.remove(&id);
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    let discovered = state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .discovered_games
        .clone();
    let gpu_preferences = state.compute_gpu_preferences(&saved, &discovered);
    Ok(GamesSyncPayload {
        config: saved,
        discovered_games: discovered,
        gpu_preferences,
    })
}

#[tauri::command]
pub fn apply_rule_preset(
    app: AppHandle,
    state: State<'_, AppState>,
    preset_id: String,
) -> Result<ActionFeedback, String> {
    let kind = match preset_id.as_str() {
        "cloud" => RulePresetKind::CloudDrives,
        "launchers" => RulePresetKind::LauncherWebHelpers,
        "wallpapers" => RulePresetKind::WallpapersAndRgb,
        "browsers" => RulePresetKind::BrowsersAndIde,
        _ => return Err("Неизвестный пресет правил".to_string()),
    };
    let preset = RulesEngine::preset_rules(kind);
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    let existing: HashSet<String> = cfg
        .rules
        .iter()
        .map(|r| AppRule::normalize_process_name(Some(&r.process_name)))
        .collect();
    let mut added = 0usize;
    for rule in preset {
        let norm = AppRule::normalize_process_name(Some(&rule.process_name));
        if !norm.is_empty() && !existing.contains(&norm) {
            cfg.rules.push(rule);
            added += 1;
        }
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    let msg = if added > 0 {
        format!("Пресет добавлен ({} новых правил)", added)
    } else {
        "Все процессы пресета уже есть в правилах".to_string()
    };
    state.monitor.log_external_message(&msg);
    Ok(ActionFeedback {
        ok: true,
        message: msg,
        config: Some(saved),
        discord_stats: None,
    })
}

#[tauri::command]
pub fn add_or_update_rule(
    app: AppHandle,
    state: State<'_, AppState>,
    scope_game_id: Option<String>,
    process_name: String,
    action: ThrottleAction,
    note: String,
) -> Result<AppConfig, String> {
    let norm = AppRule::normalize_process_name(Some(&process_name));
    if norm.is_empty() {
        return Err("Введите имя процесса".to_string());
    }
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    let list = if let Some(gid) = scope_game_id.filter(|s| !s.trim().is_empty()) {
        cfg.per_game_rules.entry(gid).or_default()
    } else {
        &mut cfg.rules
    };
    if let Some(existing) = list
        .iter_mut()
        .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
    {
        existing.action = action;
        if !note.trim().is_empty() {
            existing.note = note.trim().to_string();
        }
    } else {
        list.push(AppRule::new(&norm, action, note.trim()));
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    Ok(saved)
}

#[tauri::command]
pub fn remove_rule(
    app: AppHandle,
    state: State<'_, AppState>,
    scope_game_id: Option<String>,
    process_name: String,
) -> Result<AppConfig, String> {
    let norm = AppRule::normalize_process_name(Some(&process_name));
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    if let Some(gid) = scope_game_id.filter(|s| !s.trim().is_empty()) {
        if let Some(list) = cfg.per_game_rules.get_mut(&gid) {
            list.retain(|r| AppRule::normalize_process_name(Some(&r.process_name)) != norm);
            if list.is_empty() {
                cfg.per_game_rules.remove(&gid);
            }
        }
    } else {
        cfg.rules
            .retain(|r| AppRule::normalize_process_name(Some(&r.process_name)) != norm);
    }
    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    Ok(saved)
}

#[tauri::command]
pub async fn get_running_processes(
    app: AppHandle,
    for_manual_game: bool,
) -> Result<Vec<RunningProcessSnapshot>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let current_pid = state.process_controller.current_process_id();
        let all = state.process_controller.get_session_processes();
        let mut by_name: HashMap<String, RunningProcessSnapshot> = HashMap::new();
        for p in all {
            if p.pid == current_pid || (for_manual_game && p.session_id == 0) {
                continue;
            }
            let key = p.process_name.to_lowercase();
            match by_name.get(&key) {
                Some(prev) if prev.working_set_mb >= p.working_set_mb => {}
                _ => {
                    by_name.insert(key, p);
                }
            }
        }
        let mut list: Vec<RunningProcessSnapshot> = by_name.into_values().collect();
        list.sort_by(|a, b| {
            b.working_set_mb
                .partial_cmp(&a.working_set_mb)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        list
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clear_statistics(state: State<'_, AppState>) -> Vec<GameSessionRecord> {
    state.session_stats_service.clear_all();
    state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cached_sessions
        .clear();
    Vec::new()
}

#[tauri::command]
pub async fn purge_standby_now(app: AppHandle) -> Result<ActionFeedback, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let combined_pages = state
            .standby_memory_service
            .combine_physical_memory()
            .unwrap_or(0);
        let low_ok = state.standby_memory_service.purge_low_priority_standby_list();
        let full_ok = state.standby_memory_service.purge_standby_list();
        let ok = low_ok || full_ok || combined_pages > 0;
        let combined_mb = (combined_pages as f64) * 4096.0 / (1024.0 * 1024.0);
        let msg = if ok {
            if combined_mb >= 1.0 {
                format!(
                    "Standby-память очищена (объединено {:.1} МБ страниц)",
                    combined_mb
                )
            } else {
                "Standby-память успешно очищена".to_string()
            }
        } else {
            "Не удалось очистить Standby-память (нужны права администратора)".to_string()
        };
        state.monitor.log_external_message(&msg);
        ActionFeedback {
            ok,
            message: msg,
            config: None,
            discord_stats: None,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn test_torrent_connection(app: AppHandle) -> Result<ActionFeedback, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let cfg = state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone();
        let mut tc = TorrentControlService::default();
        let (ok, message) = tc.test_connection(&cfg);
        ActionFeedback {
            ok,
            message,
            config: None,
            discord_stats: None,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn refresh_discord_db(app: AppHandle) -> Result<ActionFeedback, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        match state.discord_games_service.refresh_from_network() {
            Ok(db) => {
                let stats = db.stats();
                let msg = format!(
                    "База Discord обновлена: {} игр ({} exe)",
                    stats.game_count, stats.exe_index_count
                );
                state
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .discord_stats = stats.clone();
                state.monitor.update_discord_database(Arc::new(db));
                state.monitor.trigger_immediate_tick_async();
                state.monitor.log_external_message(&msg);
                ActionFeedback {
                    ok: true,
                    message: msg,
                    config: None,
                    discord_stats: Some(stats),
                }
            }
            Err(err) => ActionFeedback {
                ok: false,
                message: format!("Ошибка обновления базы Discord: {}", err),
                config: None,
                discord_stats: None,
            },
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn validate_hotkey(preset: String) -> bool {
    try_parse_hotkey(&preset).is_some()
}

#[tauri::command]
pub async fn export_config_dialog(app: AppHandle) -> Result<ActionFeedback, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = rfd::FileDialog::new()
            .add_filter("JSON конфигурация", &["json"])
            .set_file_name("gamefocus-config.json")
            .set_title("Экспорт настроек GameFocus")
            .save_file();
        let Some(path) = picked else {
            return Ok(ActionFeedback {
                ok: false,
                message: String::new(),
                config: None,
                discord_stats: None,
            });
        };
        let state = app.state::<AppState>();
        let cfg = state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone();
        state.config_service.export_to(&path, &cfg)?;
        Ok(ActionFeedback {
            ok: true,
            message: format!("Настройки экспортированы: {}", path.display()),
            config: None,
            discord_stats: None,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn import_config_dialog(app: AppHandle) -> Result<ActionFeedback, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = rfd::FileDialog::new()
            .add_filter("JSON конфигурация", &["json"])
            .set_title("Импорт настроек GameFocus")
            .pick_file();
        let Some(path) = picked else {
            return Ok(ActionFeedback {
                ok: false,
                message: String::new(),
                config: None,
                discord_stats: None,
            });
        };
        let state = app.state::<AppState>();
        let loaded = ConfigService::read_import(&path)?;
        let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
        let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, loaded, true)?;
        Ok(ActionFeedback {
            ok: true,
            message: "Настройки успешно импортированы".to_string(),
            config: Some(saved),
            discord_stats: None,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn reset_defaults(app: AppHandle) -> Result<BootstrapPayload, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let defaults = AppConfig::create_default();
        let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
        persist_and_apply_config(&app, &state, &transaction, defaults, true)?;
        Ok(state.build_bootstrap_payload())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn open_config_folder(state: State<'_, AppState>) {
    use std::os::windows::process::CommandExt;
    let dir = state.config_service.config_directory.clone();
    let _ = std::fs::create_dir_all(&dir);
    let _ = Command::new("explorer.exe")
        .arg(dir)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[tauri::command]
pub fn request_window_close(app: AppHandle) {
    close_or_unload_main_window(&app);
}

#[tauri::command]
pub fn request_window_minimize(app: AppHandle, state: State<'_, AppState>) {
    let (unload_on_min, unload_on_close) = {
        let g = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.config.minimize_to_tray_on_minimize,
            g.config.minimize_to_tray_on_close,
        )
    };
    if unload_on_min && unload_on_close {
        crate::state::unload_main_window_to_tray(&app);
    } else {
        let app_clone = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(win) = app_clone.get_webview_window("main") {
                let _ = win.minimize();
            }
        });
    }
}

#[tauri::command]
pub fn request_app_exit(app: AppHandle) {
    shutdown_application_cleanly(&app);
}

#[tauri::command]
pub async fn check_for_updates() -> Result<UpdateCheckResult, String> {
    tauri::async_runtime::spawn_blocking(move || check_latest_release(env!("GAMEFOCUS_APP_VERSION")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn open_release_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !is_safe_release_url(trimmed) {
        return Err("Недопустимая ссылка релиза".to_string());
    }
    let open_w = to_wide_null("open");
    let url_w = to_wide_null(trimmed);
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            open_w.as_ptr(),
            url_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) <= 32 {
        return Err(format!("Не удалось открыть браузер (код {})", res as isize));
    }
    Ok(())
}

#[tauri::command]
pub async fn export_profiles_dialog(app: AppHandle) -> Result<ActionFeedback, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = rfd::FileDialog::new()
            .add_filter("JSON профили GameFocus", &["json"])
            .set_file_name("gamefocus-profiles.json")
            .set_title("Экспорт профилей и правил GameFocus")
            .save_file();
        let Some(path) = picked else {
            return Ok(ActionFeedback {
                ok: false,
                message: String::new(),
                config: None,
                discord_stats: None,
            });
        };
        let state = app.state::<AppState>();
        let cfg = state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone();
        state.config_service.export_profiles_to(&path, &cfg)?;
        Ok(ActionFeedback {
            ok: true,
            message: format!("Профили экспортированы: {}", path.display()),
            config: None,
            discord_stats: None,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn import_profiles_dialog(app: AppHandle) -> Result<ActionFeedback, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = rfd::FileDialog::new()
            .add_filter("JSON профили GameFocus", &["json"])
            .set_title("Импорт профилей и правил GameFocus")
            .pick_file();
        let Some(path) = picked else {
            return Ok(ActionFeedback {
                ok: false,
                message: String::new(),
                config: None,
                discord_stats: None,
            });
        };
        let state = app.state::<AppState>();
        let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
        let loaded = ConfigService::read_profiles_import(&path, &state.current_config())?;
        let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, loaded, true)?;
        Ok(ActionFeedback {
            ok: true,
            message: "Профили и правила успешно импортированы".to_string(),
            config: Some(saved),
            discord_stats: None,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn test_hud_toast(state: State<'_, AppState>) -> ActionFeedback {
    let snap = state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .latest_snapshot
        .clone();
    let avail = snap.available_physical_memory_mb;
    let ram_text = if avail >= 1024 {
        format!("{:.1} ГБ", (avail as f64) / 1024.0)
    } else {
        format!("{} МБ", avail)
    };
    let active_name = snap
        .active_games
        .first()
        .map(|g| g.name.clone())
        .unwrap_or_else(|| "Тестовый HUD".to_string());
    state.hud_toast.show(
        &format!("GameFocus · {}", active_name),
        &format!(
            "Ограничено: {} · Свободно: {} ОЗУ (без перехвата фокуса)",
            snap.throttled_processes.len(),
            ram_text
        ),
        true,
    );
    ActionFeedback {
        ok: true,
        message: "HUD-тост показан в правом верхнем углу".to_string(),
        config: None,
        discord_stats: None,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticToggleResponse {
    pub ok: bool,
    pub message: String,
    pub requires_reboot: bool,
    pub items: Vec<DiagnosticCheckItem>,
    pub config: Option<AppConfig>,
}

#[tauri::command]
pub async fn run_system_diagnostics(app: AppHandle) -> Result<Vec<DiagnosticCheckItem>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let high_timer = state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .high_timer_resolution_in_game;
        let pps = PowerPlanService;
        SystemDiagnosticsService.run_all_with_timer_flag(&pps, high_timer)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn apply_diagnostic_action(
    app: AppHandle,
    action_id: String,
    enable: bool,
) -> Result<DiagnosticToggleResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let pps = PowerPlanService;
        if action_id == "timer_resolution" {
            let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
            let mut cfg = state.current_config();
            cfg.high_timer_resolution_in_game = enable;
            let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
            let msg = if enable {
                "Автопереключение системного таймера 0.5 мс в играх включено".to_string()
            } else {
                "Автопереключение системного таймера 0.5 мс в играх выключено".to_string()
            };
            state.monitor.log_external_message(&msg);
            let items = SystemDiagnosticsService.run_all_with_timer_flag(&pps, enable);
            return Ok(DiagnosticToggleResponse {
                ok: true,
                message: msg,
                requires_reboot: false,
                items,
                config: Some(saved),
            });
        }

        let outcome = SystemDiagnosticsService.apply_action(&action_id, enable, &pps);
        if !outcome.message.is_empty() {
            state.monitor.log_external_message(&outcome.message);
        }
        let high_timer = state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .high_timer_resolution_in_game;
        let items = SystemDiagnosticsService.run_all_with_timer_flag(&pps, high_timer);
        Ok(DiagnosticToggleResponse {
            ok: outcome.ok,
            message: outcome.message,
            requires_reboot: outcome.requires_reboot,
            items,
            config: None,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn add_rules_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    process_names: Vec<String>,
    action: ThrottleAction,
    note: String,
) -> Result<ActionFeedback, String> {
    let transaction = state.config_transaction.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = state.current_config();
    let mut added = 0usize;
    let note_clean = if note.trim().is_empty() {
        "Из итогов сессии".to_string()
    } else {
        note.trim().to_string()
    };

    for raw in process_names {
        let norm = AppRule::normalize_process_name(Some(&raw));
        if norm.is_empty() || ProtectedProcesses::is_hard_protected(&norm) {
            continue;
        }
        if let Some(existing) = cfg
            .rules
            .iter_mut()
            .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
        {
            if existing.action != ThrottleAction::Ignore && existing.action != action {
                existing.action = action;
                existing.note = note_clean.clone();
                added += 1;
            }
        } else {
            cfg.rules.push(AppRule::new(&norm, action, &note_clean));
            added += 1;
        }
    }

    let (saved, _, _, _) = persist_and_apply_config(&app, &state, &transaction, cfg, true)?;
    let msg = if added > 0 {
        state.monitor.log_external_message(&format!(
            "Добавлено правил по итогам сессии: {}",
            added
        ));
        format!("Ограничено навсегда: {} проц.", added)
    } else {
        "Все выбранные процессы уже добавлены в правила или защищены".to_string()
    };

    Ok(ActionFeedback {
        ok: true,
        message: msg,
        config: Some(saved),
        discord_stats: None,
    })
}
