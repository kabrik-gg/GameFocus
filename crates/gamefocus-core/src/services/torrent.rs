use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

use crate::models::AppConfig;

#[derive(Debug, Default)]
pub struct TorrentControlService {
    toggled_alt_speed: bool,
    paused_hashes: Vec<String>,
    transmission_paused_ids: Vec<i64>,
    transmission_session_id: Option<String>,
}

impl TorrentControlService {
    pub fn is_controlled(&self) -> bool {
        self.toggled_alt_speed
            || !self.paused_hashes.is_empty()
            || !self.transmission_paused_ids.is_empty()
    }

    pub fn test_connection(&mut self, config: &AppConfig) -> (bool, String) {
        if config.torrent_web_ui_url.trim().is_empty() {
            return (false, "Укажите URL веб-интерфейса".to_string());
        }

        let base_url = normalize_base_url(&config.torrent_web_ui_url);
        let agent = create_agent();

        if config.torrent_client_type.eq_ignore_ascii_case("Transmission") {
            let res = self.send_transmission_rpc(&agent, &base_url, config, r#"{"method":"session-get"}"#);
            if res.is_some() {
                (true, "Связь с Transmission установлена".to_string())
            } else {
                (false, "Transmission не отвечает".to_string())
            }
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
        if !config.torrent_control_enabled || config.torrent_web_ui_url.trim().is_empty() {
            return false;
        }

        let base_url = normalize_base_url(&config.torrent_web_ui_url);
        let agent = create_agent();

        if config.torrent_client_type.eq_ignore_ascii_case("Transmission") {
            self.engage_transmission(&agent, &base_url, config)
        } else {
            self.engage_qbittorrent(&agent, &base_url, config)
        }
    }

    pub fn restore(&mut self, config: &AppConfig) {
        if !self.is_controlled() || config.torrent_web_ui_url.trim().is_empty() {
            self.toggled_alt_speed = false;
            self.paused_hashes.clear();
            self.transmission_paused_ids.clear();
            return;
        }

        let base_url = normalize_base_url(&config.torrent_web_ui_url);
        let agent = create_agent();

        if config.torrent_client_type.eq_ignore_ascii_case("Transmission") {
            self.restore_transmission(&agent, &base_url, config);
        } else {
            self.restore_qbittorrent(&agent, &base_url, config);
        }

        self.toggled_alt_speed = false;
        self.paused_hashes.clear();
        self.transmission_paused_ids.clear();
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
                .get(&format!("{}/api/v2/torrents/info?filter=active", base_url))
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
            if text.trim() == "0" {
                if agent
                    .post(&format!("{}/api/v2/transfer/toggleSpeedLimitsMode", base_url))
                    .call()
                    .is_ok()
                {
                    self.toggled_alt_speed = true;
                    return true;
                }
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
                let creds =
                    STANDARD.encode(format!("{}:{}", config.torrent_username, config.torrent_password));
                req = req.set("Authorization", &format!("Basic {}", creds));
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
}

fn create_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(3))
        .build()
}

fn normalize_base_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    let lower = s.to_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        s = format!("http://{}", s);
    }
    s.trim_end_matches('/').to_string()
}
