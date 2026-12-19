use std::net::{Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::models::AppConfig;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", default)]
pub struct TorrentRecoverySnapshot {
    pub client_type: String,
    pub web_ui_url: String,
    pub toggled_alt_speed: bool,
    pub paused_hashes: Vec<String>,
    pub transmission_paused_hashes: Vec<String>,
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
    transmission_paused_hashes: Vec<String>,
    transmission_paused_ids: Vec<i64>,
    transmission_session_id: Option<String>,
    utorrent_original_rates: Option<(i64, i64)>,
    last_engage_failure_utc: Option<DateTime<Utc>>,
    consecutive_engage_failures: u32,
    last_failed_target: Option<(String, String)>,
}

impl TorrentControlService {
    pub fn is_controlled(&self) -> bool {
        self.toggled_alt_speed
            || !self.paused_hashes.is_empty()
            || !self.transmission_paused_hashes.is_empty()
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
            transmission_paused_hashes: self.transmission_paused_hashes.clone(),
            transmission_paused_ids: self.transmission_paused_ids.clone(),
            utorrent_original_rates: self.utorrent_original_rates,
        })
    }

    pub fn hydrate_pending_recovery(&mut self, snap: &TorrentRecoverySnapshot) {
        self.engaged_client_type = Some(snap.client_type.clone());
        // Old journals may contain a query or fragment. Keep the original host and path.
        let saved_endpoint = snap.web_ui_url.split(['?', '#']).next().unwrap_or_default();
        self.engaged_web_ui_url = Some(validate_torrent_url(saved_endpoint).unwrap_or_default());
        self.toggled_alt_speed = snap.toggled_alt_speed;
        self.paused_hashes = snap.paused_hashes.clone();
        self.transmission_paused_hashes = snap.transmission_paused_hashes.clone();
        self.transmission_paused_ids = snap.transmission_paused_ids.clone();
        self.utorrent_original_rates = snap.utorrent_original_rates;
    }

    pub fn restore_from_snapshot(&mut self, snap: &TorrentRecoverySnapshot, config: &AppConfig) {
        self.hydrate_pending_recovery(snap);
        self.restore(config);
    }

    pub fn test_connection(&mut self, config: &AppConfig) -> (bool, String) {
        self.clear_engage_backoff();
        let base_url = match validate_torrent_endpoint(&config.torrent_web_ui_url, config) {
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

    pub fn clear_engage_backoff(&mut self) {
        self.last_engage_failure_utc = None;
        self.consecutive_engage_failures = 0;
        self.last_failed_target = None;
    }

    fn is_engage_backed_off(&self, client_type: &str, base_url: &str, now: DateTime<Utc>) -> bool {
        let Some(failed_at) = self.last_engage_failure_utc else {
            return false;
        };
        let Some((ref prev_client, ref prev_url)) = self.last_failed_target else {
            return false;
        };
        if !prev_client.eq_ignore_ascii_case(client_type) || prev_url != base_url {
            return false;
        }
        let exp = self.consecutive_engage_failures.saturating_sub(1).min(4);
        let backoff_secs = (10i64 * (1i64 << exp)).min(60);
        (now - failed_at).num_seconds() < backoff_secs
    }

    pub fn engage(&mut self, config: &AppConfig) -> bool {
        if !config.torrent_control_enabled || self.is_controlled() {
            return false;
        }
        let Ok(base_url) = validate_torrent_endpoint(&config.torrent_web_ui_url, config) else {
            return false;
        };
        let now = Utc::now();
        if self.is_engage_backed_off(&config.torrent_client_type, &base_url, now) {
            return false;
        }
        let agent = create_agent();

        let engaged = if config.torrent_client_type.eq_ignore_ascii_case("Transmission") {
            self.engage_transmission(&agent, &base_url, config)
        } else if config.torrent_client_type.eq_ignore_ascii_case("uTorrent") {
            self.engage_utorrent(&agent, &base_url, config)
        } else {
            self.engage_qbittorrent(&agent, &base_url, config)
        };
        if engaged {
            self.clear_engage_backoff();
            self.engaged_client_type = Some(config.torrent_client_type.clone());
            self.engaged_web_ui_url = Some(base_url);
            self.engaged_username = Some(config.torrent_username.clone());
            self.engaged_password = Some(config.torrent_password.clone());
        } else {
            let same_target = self.last_failed_target.as_ref().is_some_and(|(c, u)| {
                c.eq_ignore_ascii_case(&config.torrent_client_type) && u == &base_url
            });
            self.consecutive_engage_failures = if same_target {
                self.consecutive_engage_failures.saturating_add(1)
            } else {
                1
            };
            self.last_failed_target = Some((config.torrent_client_type.clone(), base_url));
            self.last_engage_failure_utc = Some(now);
        }
        engaged
    }

    pub fn restore(&mut self, config: &AppConfig) -> bool {
        if self.is_controlled() {
            let target_url = self.engaged_web_ui_url.as_deref().unwrap_or(&config.torrent_web_ui_url);
            let target_client = self.engaged_client_type.as_deref().unwrap_or(&config.torrent_client_type);
            let mut auth_cfg = config.clone();
            if let Some(ref user) = self.engaged_username {
                auth_cfg.torrent_username = user.clone();
            }
            if let Some(ref pass) = self.engaged_password {
                auth_cfg.torrent_password = pass.clone();
            }
            let Ok(base_url) = validate_torrent_endpoint(target_url, &auth_cfg) else {
                return false;
            };
            let agent = create_agent();

            if target_client.eq_ignore_ascii_case("Transmission") {
                self.restore_transmission(&agent, &base_url, &auth_cfg);
            } else if target_client.eq_ignore_ascii_case("uTorrent") {
                self.restore_utorrent(&agent, &base_url, &auth_cfg);
            } else {
                self.restore_qbittorrent(&agent, &base_url, &auth_cfg);
            }
            if self.is_controlled() {
                return false;
            }
        }

        self.engaged_client_type = None;
        self.engaged_web_ui_url = None;
        self.engaged_username = None;
        self.engaged_password = None;
        self.transmission_session_id = None;
        true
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

    fn restore_qbittorrent(&mut self, agent: &ureq::Agent, base_url: &str, config: &AppConfig) {
        if !Self::login_qbittorrent(agent, base_url, config) {
            return;
        }

        if self.toggled_alt_speed {
            let mode = agent
                .get(&format!("{}/api/v2/transfer/speedLimitsMode", base_url))
                .call()
                .ok()
                .and_then(|response| response.into_string().ok());
            match mode.as_deref().map(str::trim) {
                Some("0") => self.toggled_alt_speed = false,
                Some("1") if agent
                    .post(&format!("{}/api/v2/transfer/toggleSpeedLimitsMode", base_url))
                    .call()
                    .is_ok() => self.toggled_alt_speed = false,
                _ => {}
            }
        }

        if !self.paused_hashes.is_empty() {
            let joined = self.paused_hashes.join("|");
            let resumed = agent
                .post(&format!("{}/api/v2/torrents/start", base_url))
                .send_form(&[("hashes", &joined)])
                .is_ok()
                || agent
                    .post(&format!("{}/api/v2/torrents/resume", base_url))
                    .send_form(&[("hashes", &joined)])
                    .is_ok();
            if resumed {
                self.paused_hashes.clear();
            }
        }
    }

    fn login_qbittorrent(agent: &ureq::Agent, base_url: &str, config: &AppConfig) -> bool {
        if !has_torrent_credentials(config) {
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
                r#"{"method":"torrent-get","arguments":{"fields":["id","hashString","status"]}}"#,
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

            let mut active_hashes = Vec::new();
            for t in torrents {
                let status = t.get("status").and_then(|s| s.as_i64()).unwrap_or(0);
                if status != 0 {
                    if let Some(hash) = t
                        .get("hashString")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        active_hashes.push(hash.to_string());
                    }
                }
            }
            if active_hashes.is_empty() {
                return false;
            }
            let ids_json = serde_json::to_string(&active_hashes).unwrap_or_default();
            let payload = format!(r#"{{"method":"torrent-stop","arguments":{{"ids":{}}}}}"#, ids_json);
            if self
                .send_transmission_rpc(agent, base_url, config, &payload)
                .is_some()
            {
                self.transmission_paused_hashes = active_hashes;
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
        if self.toggled_alt_speed && self.send_transmission_rpc(
            agent, base_url, config,
            r#"{"method":"session-set","arguments":{"alt-speed-enabled":false}}"#,
        ).is_some() {
            self.toggled_alt_speed = false;
        }

        if !self.transmission_paused_hashes.is_empty() {
            let ids_json =
                serde_json::to_string(&self.transmission_paused_hashes).unwrap_or_default();
            let payload = format!(
                r#"{{"method":"torrent-start","arguments":{{"ids":{}}}}}"#,
                ids_json
            );
            if self
                .send_transmission_rpc(agent, base_url, config, &payload)
                .is_some()
            {
                self.transmission_paused_hashes.clear();
            }
        }

        if !self.transmission_paused_ids.is_empty() {
            let ids_json = serde_json::to_string(&self.transmission_paused_ids).unwrap_or_default();
            let payload = format!(r#"{{"method":"torrent-start","arguments":{{"ids":{}}}}}"#, ids_json);
            if self.send_transmission_rpc(agent, base_url, config, &payload).is_some() {
                self.transmission_paused_ids.clear();
            }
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
        if has_torrent_credentials(config) {
            req = apply_basic_auth(req, config);
        }

        match req.send_string(json_body) {
            Ok(resp) => {
                let body = resp.into_string().ok()?;
                let rpc: serde_json::Value = serde_json::from_str(&body).ok()?;
                return (rpc.get("result").and_then(|value| value.as_str()) == Some("success"))
                    .then_some(body);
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

            for batch in hashes.chunks(25) {
                if !Self::send_utorrent_hash_batch(agent, &root, &token, "pause", batch, config) {
                    break;
                }
                self.paused_hashes.extend_from_slice(batch);
            }
            !self.paused_hashes.is_empty()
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

    fn restore_utorrent(&mut self, agent: &ureq::Agent, base_url: &str, config: &AppConfig) {
        let root = normalize_utorrent_base(base_url);
        let Some(token) = Self::fetch_utorrent_token(agent, &root, config) else {
            return;
        };

        if let Some((original_dl, original_ul)) = self.utorrent_original_rates {
            if Self::set_utorrent_rates(agent, &root, &token, original_dl, original_ul, config) {
                self.utorrent_original_rates = None;
                self.toggled_alt_speed = false;
            }
        }

        let confirmed_count = self.paused_hashes.chunks(25)
            .take_while(|batch| Self::send_utorrent_hash_batch(agent, &root, &token, "unpause", batch, config))
            .map(<[String]>::len)
            .sum::<usize>();
        self.paused_hashes.drain(..confirmed_count);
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

    fn send_utorrent_hash_batch(
        agent: &ureq::Agent,
        root: &str,
        token: &str,
        action: &str,
        hashes: &[String],
        config: &AppConfig,
    ) -> bool {
        let mut url = format!("{}/gui/?token={}&action={}", root, token, action);
        for hash in hashes {
            url.push_str("&hash=");
            url.push_str(hash);
        }
        apply_basic_auth(agent.get(&url), config)
            .call()
            .is_ok_and(|response| (200..300).contains(&response.status()))
    }

}

fn apply_basic_auth(req: ureq::Request, config: &AppConfig) -> ureq::Request {
    if !has_torrent_credentials(config) {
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

fn has_torrent_credentials(config: &AppConfig) -> bool {
    !config.torrent_username.is_empty() || !config.torrent_password.is_empty()
}

fn create_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(750))
        .timeout(Duration::from_secs(2))
        .redirects(0)
        .try_proxy_from_env(false)
        .resolver(|address: &str| {
            if let Some(port) = address.strip_prefix("localhost:").and_then(|port| port.parse().ok()) {
                return Ok(vec![(Ipv4Addr::LOCALHOST, port).into(), (Ipv6Addr::LOCALHOST, port).into()]);
            }
            address.to_socket_addrs().map(Iterator::collect)
        })
        .build()
}

fn validate_torrent_endpoint(raw: &str, config: &AppConfig) -> Result<String, String> {
    let url = parse_torrent_url(raw)?;
    let loopback = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(host)) => host == "localhost",
        None => false,
    };
    if url.scheme() == "http" && !loopback && has_torrent_credentials(config) {
        return Err("Для подключения с логином или паролем вне этого компьютера требуется HTTPS.".to_string());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

pub fn validate_torrent_url(raw: &str) -> Result<String, String> {
    parse_torrent_url(raw).map(|url| url.as_str().trim_end_matches('/').to_string())
}

fn parse_torrent_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Укажите URL веб-интерфейса".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Err("URL веб-интерфейса содержит недопустимые символы".to_string());
    }
    let (scheme, rest) = trimmed.split_once("://").unwrap_or(("http", trimmed));
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err("Поддерживаются только http:// и https:// URL".to_string());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("Укажите адрес веб-интерфейса без данных для входа".to_string());
    }
    let url = Url::parse(&format!("{scheme}://{rest}"))
        .map_err(|_| "Некорректный адрес веб-интерфейса".to_string())?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Укажите адрес веб-интерфейса без параметров запроса и фрагмента".to_string());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_http_requires_loopback() {
        let config = AppConfig {
            torrent_username: "ExampleUser".into(),
            ..Default::default()
        };
        for url in [
            "http://127.0.0.1:8080/gui",
            "http://[::1]:8080",
            "LOCALHOST:8080",
            "https://torrent.example.org/reverse-proxy",
        ] {
            assert!(validate_torrent_endpoint(url, &config).is_ok(), "{url}");
        }
        for url in [
            "http://192.0.2.10:8080",
            "http://localhost.example.org",
            "http://127.0.0.1.example.org",
            "http://[2001:db8::1]:8080",
        ] {
            assert!(validate_torrent_endpoint(url, &config).unwrap_err().contains("HTTPS"));
        }
        assert!(validate_torrent_endpoint("http://192.0.2.10:8080", &AppConfig::default()).is_ok());
    }

    #[test]
    fn credentials_and_parameters_are_rejected_in_web_ui_addresses() {
        for url in [
            "http://example-user@127.0.0.1",
            "http://@127.0.0.1",
            "http://127.0.0.1/gui?key=EXAMPLE",
            "https://torrent.example.org/gui#EXAMPLE",
        ] {
            assert!(validate_torrent_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn unsafe_remote_endpoint_keeps_recovery_pending_without_saving_url_parameters() {
        let config = AppConfig {
            torrent_control_enabled: true,
            torrent_client_type: "Transmission".into(),
            torrent_web_ui_url: "http://192.0.2.10:8080".into(),
            torrent_password: "EXAMPLE_PASSWORD_NOT_SECRET".into(),
            ..Default::default()
        };
        let mut service = TorrentControlService::default();
        assert!(service.test_connection(&config).1.contains("HTTPS"));
        assert!(!service.engage(&config));

        let journal = TorrentRecoverySnapshot {
            client_type: config.torrent_client_type.clone(),
            web_ui_url: format!("{}/prefix?key=EXAMPLE", config.torrent_web_ui_url),
            transmission_paused_ids: vec![7],
            ..Default::default()
        };
        service.restore_from_snapshot(&journal, &config);
        let pending = service.recovery_snapshot().unwrap();
        assert_eq!(pending.transmission_paused_ids, vec![7]);
        assert_eq!(pending.web_ui_url, "http://192.0.2.10:8080/prefix");

        let invalid = TorrentRecoverySnapshot {
            web_ui_url: "http://example-user@example.org/".into(),
            ..journal
        };
        service.restore_from_snapshot(&invalid, &config);
        assert!(service.recovery_snapshot().unwrap().web_ui_url.is_empty());
    }
}
