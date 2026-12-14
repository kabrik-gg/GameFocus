use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::models::AppConfig;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", default)]
pub struct TorrentRecoverySnapshot {
    pub client_type: String,
    pub web_ui_url: String,
    pub toggled_alt_speed: bool,
    pub paused_hashes: Vec<String>,
    pub transmission_paused_ids: Vec<i64>,
    pub utorrent_original_rates: Option<(i64, i64)>,
}

#[derive(Debug, Default)]
pub struct TorrentControlService {
    engaged_client_type: Option<String>,
    engaged_web_ui_url: Option<String>,
    engaged_username: Option<String>,
    engaged_password: Option<String>,
    toggled_alt_speed: bool,
    paused_hashes: Vec<String>,
    transmission_paused_ids: Vec<i64>,
    transmission_session_id: Option<String>,
    utorrent_original_rates: Option<(i64, i64)>,
}

impl TorrentControlService {
    pub fn is_controlled(&self) -> bool {
        self.toggled_alt_speed
            || !self.paused_hashes.is_empty()
            || !self.transmission_paused_ids.is_empty()
            || self.utorrent_original_rates.is_some()
    }

    pub fn recovery_snapshot(&self) -> Option<TorrentRecoverySnapshot> {
        if !self.is_controlled() {
            return None;
        }
        Some(TorrentRecoverySnapshot {
            client_type: self.engaged_client_type.clone().unwrap_or_default(),
            web_ui_url: self.engaged_web_ui_url.clone().unwrap_or_default(),
            toggled_alt_speed: self.toggled_alt_speed,
            paused_hashes: self.paused_hashes.clone(),
            transmission_paused_ids: self.transmission_paused_ids.clone(),
            utorrent_original_rates: self.utorrent_original_rates,
        })
    }

    pub fn restore_from_snapshot(&mut self, snap: &TorrentRecoverySnapshot, config: &AppConfig) {
        self.engaged_client_type = Some(snap.client_type.clone());
        self.engaged_web_ui_url = Some(snap.web_ui_url.clone());
        self.toggled_alt_speed = snap.toggled_alt_speed;
        self.paused_hashes = snap.paused_hashes.clone();
        self.transmission_paused_ids = snap.transmission_paused_ids.clone();
        self.utorrent_original_rates = snap.utorrent_original_rates;
        self.restore(config);
    }

    pub fn test_connection(&mut self, config: &AppConfig) -> (bool, String) {
        let base_url = match validate_torrent_url(&config.torrent_web_ui_url) {
            Ok(url) => url,
            Err(msg) => return (false, msg),
        };
        let agent = create_agent();

        if config.torrent_client_type.eq_ignore_ascii_case("Transmission") {
            let res = self.send_transmission_rpc(&agent, &base_url, config, r#"{"method":"session-get"}"#);
            if res.is_some() {
                (true, "Связь с Transmission установлена".to_string())
            } else {
                (false, "Transmission не отвечает".to_string())
            }
        } else if config.torrent_client_type.eq_ignore_ascii_case("uTorrent") {
            Self::test_utorrent(&agent, &base_url, config)
        } else {
            if !Self::login_qbittorrent(&agent, &base_url, config) {
                return (false, "Ошибка входа в qBittorrent".to_string());
            }
            match agent.get(&format!("{}/api/v2/app/version", base_url)).call() {
                Ok(resp) => {
                    let status = resp.status();
                    if !(200..300).contains(&status) {
                        return (false, format!("qBittorrent вернул {}", status));
                    }
                    let ver = resp.into_string().unwrap_or_default().trim().to_string();
                    (true, format!("Подключено к qBittorrent {}", ver))
                }
                Err(ureq::Error::Status(code, _)) => (false, format!("qBittorrent вернул {}", code)),
                Err(e) => (false, format!("Ошибка: {}", e)),
            }
        }
    }

    pub fn engage(&mut self, config: &AppConfig) -> bool {
        if !config.torrent_control_enabled {
            return false;
        }
        let Ok(base_url) = validate_torrent_url(&config.torrent_web_ui_url) else {
            return false;
        };
        let agent = create_agent();

        let engaged = if config.torrent_client_type.eq_ignore_ascii_case("Transmission") {
            self.engage_transmission(&agent, &base_url, config)
        } else if config.torrent_client_type.eq_ignore_ascii_case("uTorrent") {
            self.engage_utorrent(&agent, &base_url, config)
        } else {
            self.engage_qbittorrent(&agent, &base_url, config)
        };
        if engaged {
            self.engaged_client_type = Some(config.torrent_client_type.clone());
            self.engaged_web_ui_url = Some(config.torrent_web_ui_url.clone());
            self.engaged_username = Some(config.torrent_username.clone());
            self.engaged_password = Some(config.torrent_password.clone());
        }
        engaged
    }

    pub fn restore(&mut self, config: &AppConfig) {
        let target_url = self
            .engaged_web_ui_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&config.torrent_web_ui_url);
        let target_client = self
            .engaged_client_type
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&config.torrent_client_type);

        let valid_base = if self.is_controlled() {
            validate_torrent_url(target_url).ok()
        } else {
            None
        };

        if let Some(base_url) = valid_base {
            let mut auth_cfg = config.clone();
            if let Some(ref user) = self.engaged_username {
                auth_cfg.torrent_username = user.clone();
            }
            if let Some(ref pass) = self.engaged_password {
                auth_cfg.torrent_password = pass.clone();
            }
            let agent = create_agent();

            if target_client.eq_ignore_ascii_case("Transmission") {
                self.restore_transmission(&agent, &base_url, &auth_cfg);
            } else if target_client.eq_ignore_ascii_case("uTorrent") {
                self.restore_utorrent(&agent, &base_url, &auth_cfg);
            } else {
                self.restore_qbittorrent(&agent, &base_url, &auth_cfg);
            }
        }

        self.engaged_client_type = None;
        self.engaged_web_ui_url = None;
        self.engaged_username = None;
        self.engaged_password = None;
        self.toggled_alt_speed = false;
        self.paused_hashes.clear();
        self.transmission_paused_ids.clear();
        self.utorrent_original_rates = None;
    }

    fn engage_qbittorrent(
        &mut self,
        agent: &ureq::Agent,
        base_url: &str,
        config: &AppConfig,
    ) -> bool {
        if !Self::login_qbittorrent(agent, base_url, config) {
            return false;
        }

        if config.torrent_action_mode.eq_ignore_ascii_case("PauseAll") {
            let Ok(resp) = agent
                .get(&format!("{}/api/v2/torrents/info", base_url))
                .call()
            else {
                return false;
            };
            let Ok(body) = resp.into_string() else {
                return false;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
                return false;
            };
            let Some(arr) = val.as_array() else {
                return false;
            };

            let mut hashes = Vec::new();
            for elem in arr {
                let is_inactive = elem
                    .get("state")
                    .and_then(|v| v.as_str())
                    .is_some_and(|st| {
                        matches!(
                            st,
                            "pausedDL" | "pausedUP" | "stoppedDL" | "stoppedUP" | "error" | "missingFiles"
                        )
                    });
                if is_inactive {
                    continue;
                }
                if let Some(h) = elem.get("hash").and_then(|v| v.as_str()) {
                    if !h.is_empty() {
                        hashes.push(h.to_string());
                    }
                }
            }

            if hashes.is_empty() {
                return false;
            }

            let joined = hashes.join("|");
            let stop_ok = agent
                .post(&format!("{}/api/v2/torrents/stop", base_url))
                .send_form(&[("hashes", &joined)])
                .is_ok();
            let ok = if stop_ok {
                true
            } else {
                agent
                    .post(&format!("{}/api/v2/torrents/pause", base_url))
                    .send_form(&[("hashes", &joined)])
                    .is_ok()
            };

            if ok {
                self.paused_hashes = hashes;
                return true;
            }
            false
        } else {
            let Ok(resp) = agent
                .get(&format!("{}/api/v2/transfer/speedLimitsMode", base_url))
                .call()
            else {
                return false;
            };
            let Ok(text) = resp.into_string() else {
                return false;
            };
            if text.trim() == "0"
                && agent
                    .post(&format!("{}/api/v2/transfer/toggleSpeedLimitsMode", base_url))
                    .call()
                    .is_ok()
            {
                self.toggled_alt_speed = true;
                return true;
            }
            false
        }
    }

    fn restore_qbittorrent(&self, agent: &ureq::Agent, base_url: &str, config: &AppConfig) {
        if !Self::login_qbittorrent(agent, base_url, config) {
            return;
        }

        if self.toggled_alt_speed {
            if let Ok(resp) = agent
                .get(&format!("{}/api/v2/transfer/speedLimitsMode", base_url))
                .call()
            {
                if resp.into_string().is_ok_and(|s| s.trim() == "1") {
                    let _ = agent
                        .post(&format!("{}/api/v2/transfer/toggleSpeedLimitsMode", base_url))
                        .call();
                }
            }
        }

        if !self.paused_hashes.is_empty() {
            let joined = self.paused_hashes.join("|");
            if agent
                .post(&format!("{}/api/v2/torrents/start", base_url))
                .send_form(&[("hashes", &joined)])
                .is_err()
            {
                let _ = agent
                    .post(&format!("{}/api/v2/torrents/resume", base_url))
                    .send_form(&[("hashes", &joined)]);
            }
        }
    }

    fn login_qbittorrent(agent: &ureq::Agent, base_url: &str, config: &AppConfig) -> bool {
        if config.torrent_username.is_empty() && config.torrent_password.is_empty() {
            return true;
        }
        let Ok(resp) = agent
            .post(&format!("{}/api/v2/auth/login", base_url))
            .send_form(&[
                ("username", &config.torrent_username),
                ("password", &config.torrent_password),
            ])
        else {
            return false;
        };
        resp.into_string()
            .is_ok_and(|s| s.trim().eq_ignore_ascii_case("Ok."))
    }

    fn engage_transmission(
        &mut self,
        agent: &ureq::Agent,
        base_url: &str,
        config: &AppConfig,
    ) -> bool {
        if config.torrent_action_mode.eq_ignore_ascii_case("PauseAll") {
            let Some(list_json) = self.send_transmission_rpc(
                agent,
                base_url,
                config,
                r#"{"method":"torrent-get","arguments":{"fields":["id","status"]}}"#,
            ) else {
                return false;
            };
            let Ok(doc) = serde_json::from_str::<serde_json::Value>(&list_json) else {
                return false;
            };
            let Some(torrents) = doc
                .get("arguments")
                .and_then(|a| a.get("torrents"))
                .and_then(|t| t.as_array())
            else {
                return false;
            };

            let mut active_ids = Vec::new();
            for t in torrents {
                let status = t.get("status").and_then(|s| s.as_i64()).unwrap_or(0);
                if status != 0 {
                    if let Some(id) = t.get("id").and_then(|v| v.as_i64()) {
                        active_ids.push(id);
                    }
                }
            }
            if active_ids.is_empty() {
                return false;
            }
            let ids_json = serde_json::to_string(&active_ids).unwrap_or_default();
            let payload = format!(r#"{{"method":"torrent-stop","arguments":{{"ids":{}}}}}"#, ids_json);
            if self
                .send_transmission_rpc(agent, base_url, config, &payload)
                .is_some()
            {
                self.transmission_paused_ids = active_ids;
                return true;
            }
            false
        } else {
            let Some(session_json) =
                self.send_transmission_rpc(agent, base_url, config, r#"{"method":"session-get"}"#)
            else {
                return false;
            };
            let Ok(doc) = serde_json::from_str::<serde_json::Value>(&session_json) else {
                return false;
            };
            let already_alt = doc
                .get("arguments")
                .and_then(|a| a.get("alt-speed-enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if already_alt {
                return false;
            }

            if self
                .send_transmission_rpc(
                    agent,
                    base_url,
                    config,
                    r#"{"method":"session-set","arguments":{"alt-speed-enabled":true}}"#,
                )
                .is_some()
            {
                self.toggled_alt_speed = true;
                return true;
            }
            false
        }
    }

    fn restore_transmission(&mut self, agent: &ureq::Agent, base_url: &str, config: &AppConfig) {
        if self.toggled_alt_speed {
            let _ = self.send_transmission_rpc(
                agent,
                base_url,
                config,
                r#"{"method":"session-set","arguments":{"alt-speed-enabled":false}}"#,
            );
        }

        if !self.transmission_paused_ids.is_empty() {
            let ids_json =
                serde_json::to_string(&self.transmission_paused_ids).unwrap_or_default();
            let payload = format!(r#"{{"method":"torrent-start","arguments":{{"ids":{}}}}}"#, ids_json);
            let _ = self.send_transmission_rpc(agent, base_url, config, &payload);
        }
    }

    fn send_transmission_rpc(
        &mut self,
        agent: &ureq::Agent,
        base_url: &str,
        config: &AppConfig,
        json_body: &str,
    ) -> Option<String> {
        let url = format!("{}/transmission/rpc", base_url);
        for _attempt in 0..2 {
            let mut req = agent.post(&url).set("Content-Type", "application/json");
            if let Some(sid) = self.transmission_session_id.as_deref() {
                if !sid.is_empty() {
                    req = req.set("X-Transmission-Session-Id", sid);
                }
            }
        if !config.torrent_username.is_empty() || !config.torrent_password.is_empty() {
            req = apply_basic_auth(req, config);
        }

        match req.send_string(json_body) {
            Ok(resp) => {
                return resp.into_string().ok();
            }
            Err(ureq::Error::Status(409, resp)) => {
                if let Some(sid) = resp.header("X-Transmission-Session-Id") {
                    self.transmission_session_id = Some(sid.to_string());
                    continue;
                }
                return None;
            }
            Err(_) => return None,
        }
    }
    None
}

    fn test_utorrent(agent: &ureq::Agent, base_url: &str, config: &AppConfig) -> (bool, String) {
        let root = normalize_utorrent_base(base_url);
        let Some(token) = Self::fetch_utorrent_token(agent, &root, config) else {
            return (false, "uTorrent WebUI не отвечает или неверный логин/пароль".to_string());
        };
        let url = format!("{}/gui/?token={}&action=getsettings", root, token);
        let req = apply_basic_auth(agent.get(&url), config);
        match req.call() {
            Ok(resp) => {
                let status = resp.status();
                if !(200..300).contains(&status) {
                    return (false, format!("uTorrent вернул HTTP {}", status));
                }
                let body = resp.into_string().unwrap_or_default();
                let build = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("build").and_then(|b| b.as_i64()));
                match build {
                    Some(b) => (true, format!("Подключено к uTorrent (сборка {})", b)),
                    None => (true, "Связь с uTorrent WebUI установлена".to_string()),
                }
            }
            Err(ureq::Error::Status(code, _)) => (false, format!("uTorrent вернул HTTP {}", code)),
            Err(e) => (false, format!("Ошибка: {}", e)),
        }
    }

    fn fetch_utorrent_token(
        agent: &ureq::Agent,
        root: &str,
        config: &AppConfig,
    ) -> Option<String> {
        let url = format!("{}/gui/token.html", root);
        let req = apply_basic_auth(agent.get(&url), config);
        let resp = req.call().ok()?;
        if !(200..300).contains(&resp.status()) {
            return None;
        }
        let html = resp.into_string().ok()?;
        parse_utorrent_token(&html)
    }

    fn engage_utorrent(
        &mut self,
        agent: &ureq::Agent,
        base_url: &str,
        config: &AppConfig,
    ) -> bool {
        let root = normalize_utorrent_base(base_url);
        let Some(token) = Self::fetch_utorrent_token(agent, &root, config) else {
            return false;
        };

        if config.torrent_action_mode.eq_ignore_ascii_case("PauseAll") {
            let list_url = format!("{}/gui/?token={}&list=1", root, token);
            let Ok(resp) = apply_basic_auth(agent.get(&list_url), config).call() else {
                return false;
            };
            let Ok(body) = resp.into_string() else {
                return false;
            };
            let Ok(doc) = serde_json::from_str::<serde_json::Value>(&body) else {
                return false;
            };
            let Some(torrents) = doc.get("torrents").and_then(|t| t.as_array()) else {
                return false;
            };

            let mut hashes = Vec::new();
            for item in torrents {
                let Some(arr) = item.as_array() else {
                    continue;
                };
                let hash = arr.first().and_then(|v| v.as_str()).unwrap_or("");
                let status = arr.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
                // Bit 1 = Started, Bit 32 = Paused
                if !hash.is_empty() && (status & 1) != 0 && (status & 32) == 0 {
                    hashes.push(hash.to_string());
                }
            }

            if hashes.is_empty() {
                return false;
            }

            if Self::send_utorrent_hashes(agent, &root, &token, "pause", &hashes, config) {
                self.paused_hashes = hashes;
                return true;
            }
            false
        } else {
            let get_url = format!("{}/gui/?token={}&action=getsettings", root, token);
            let Ok(resp) = apply_basic_auth(agent.get(&get_url), config).call() else {
                return false;
            };
            let Ok(body) = resp.into_string() else {
                return false;
            };
            let Ok(doc) = serde_json::from_str::<serde_json::Value>(&body) else {
                return false;
            };
            let Some((orig_dl, orig_ul)) = parse_utorrent_rates(&doc) else {
                return false;
            };

            let mut target_dl = (config.network_throttle_limit_kbps.clamp(16, 512)) as i64;
            if orig_dl > 0 && orig_dl < target_dl {
                target_dl = orig_dl;
            }
            let mut target_ul = (target_dl / 2).max(16);
            if orig_ul > 0 && orig_ul < target_ul {
                target_ul = orig_ul;
            }

            if orig_dl == target_dl && orig_ul == target_ul {
                return false;
            }

            if Self::set_utorrent_rates(agent, &root, &token, target_dl, target_ul, config) {
                self.utorrent_original_rates = Some((orig_dl, orig_ul));
                self.toggled_alt_speed = true;
                return true;
            }
            false
        }
    }

    fn restore_utorrent(&self, agent: &ureq::Agent, base_url: &str, config: &AppConfig) {
        let root = normalize_utorrent_base(base_url);
        let Some(token) = Self::fetch_utorrent_token(agent, &root, config) else {
            return;
        };

        if let Some((orig_dl, orig_ul)) = self.utorrent_original_rates {
            let _ = Self::set_utorrent_rates(agent, &root, &token, orig_dl, orig_ul, config);
        }

        if !self.paused_hashes.is_empty() {
            let _ = Self::send_utorrent_hashes(
                agent,
                &root,
                &token,
                "unpause",
                &self.paused_hashes,
                config,
            );
        }
    }

    fn set_utorrent_rates(
        agent: &ureq::Agent,
        root: &str,
        token: &str,
        dl_rate: i64,
        ul_rate: i64,
        config: &AppConfig,
    ) -> bool {
        let url = format!(
            "{}/gui/?token={}&action=setsetting&s=max_dl_rate&v={}&s=max_ul_rate&v={}",
            root, token, dl_rate, ul_rate
        );
        apply_basic_auth(agent.get(&url), config)
            .call()
            .is_ok_and(|r| (200..300).contains(&r.status()))
    }

    fn send_utorrent_hashes(
        agent: &ureq::Agent,
        root: &str,
        token: &str,
        action: &str,
        hashes: &[String],
        config: &AppConfig,
    ) -> bool {
        if hashes.is_empty() {
            return false;
        }
        for chunk in hashes.chunks(25) {
            let mut url = format!("{}/gui/?token={}&action={}", root, token, action);
            for h in chunk {
                url.push_str("&hash=");
                url.push_str(h);
            }
            let ok = apply_basic_auth(agent.get(&url), config)
                .call()
                .is_ok_and(|r| (200..300).contains(&r.status()));
            if !ok {
                return false;
            }
        }
        true
    }
}

fn apply_basic_auth(req: ureq::Request, config: &AppConfig) -> ureq::Request {
    if config.torrent_username.is_empty() && config.torrent_password.is_empty() {
        return req;
    }
    let creds = STANDARD.encode(format!(
        "{}:{}",
        config.torrent_username, config.torrent_password
    ));
    req.set("Authorization", &format!("Basic {}", creds))
}

pub fn normalize_utorrent_base(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.to_ascii_lowercase().ends_with("/gui") {
        trimmed[..trimmed.len() - 4].trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn parse_utorrent_token(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let idx = lower
        .find("id='token'")
        .or_else(|| lower.find("id=\"token\""))?;
    let after_attr = &html[idx..];
    let gt_rel = after_attr.find('>')?;
    let content = &after_attr[gt_rel + 1..];
    let end_rel = content.find('<')?;
    let token = content[..end_rel].trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

fn parse_utorrent_rates(doc: &serde_json::Value) -> Option<(i64, i64)> {
    let settings = doc.get("settings")?.as_array()?;
    let mut dl = None;
    let mut ul = None;
    for entry in settings {
        let Some(arr) = entry.as_array() else {
            continue;
        };
        let key = arr.first().and_then(|v| v.as_str()).unwrap_or("");
        let raw_val = arr.get(2).and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        });
        if key == "max_dl_rate" {
            dl = raw_val;
        } else if key == "max_ul_rate" {
            ul = raw_val;
        }
    }
    if dl.is_none() && ul.is_none() {
        return None;
    }
    Some((dl.unwrap_or(0), ul.unwrap_or(0)))
}

fn create_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(3))
        .redirects(0)
        .build()
}

pub fn validate_torrent_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Укажите URL веб-интерфейса".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL веб-интерфейса содержит недопустимые символы".to_string());
    }
    let normalized = normalize_base_url(trimmed);
    let lower = normalized.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("https://") {
        r
    } else {
        return Err("Поддерживаются только http:// и https:// URL".to_string());
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("Некорректный адрес веб-интерфейса".to_string());
    }
    Ok(normalized)
}

fn normalize_base_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    let lower = s.to_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        s = format!("http://{}", s);
    }
    s.trim_end_matches('/').to_string()
}
