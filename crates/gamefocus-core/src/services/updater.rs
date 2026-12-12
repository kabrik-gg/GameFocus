use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::native::win32::winhttp_get_https;

pub const GITHUB_API_HOST: &str = "api.github.com";
pub const GITHUB_LATEST_RELEASE_PATH: &str = "/repos/kabrik-gg/GameFocus/releases/latest";
pub const ALLOWED_RELEASE_URL_PREFIX: &str = "https://github.com/kabrik-gg/GameFocus/";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub installer_url: Option<String>,
    pub release_name: String,
    pub published_at: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct GitHubReleaseJson {
    tag_name: String,
    html_url: String,
    name: String,
    published_at: String,
    assets: Vec<GitHubAssetJson>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct GitHubAssetJson {
    name: String,
    browser_download_url: String,
}

fn parse_semver_tuple(raw: &str) -> (u64, u64, u64) {
    let clean = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let mut parts = clean.split('.');
    let major = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    (major, minor, patch)
}

pub fn compare_semver(current: &str, latest: &str) -> Ordering {
    parse_semver_tuple(current).cmp(&parse_semver_tuple(latest))
}

pub fn parse_github_release_json(
    body: &[u8],
    current_version: &str,
) -> Result<UpdateCheckResult, String> {
    let parsed: GitHubReleaseJson = serde_json::from_slice(body)
        .map_err(|_| "Не удалось разобрать ответ GitHub Releases".to_string())?;
    let latest_version = parsed.tag_name.trim().to_string();
    if latest_version.is_empty() {
        return Err("В ответе GitHub отсутствует версия релиза".to_string());
    }
    let release_url = if parsed.html_url.starts_with(ALLOWED_RELEASE_URL_PREFIX) {
        parsed.html_url
    } else {
        format!("{}releases/latest", ALLOWED_RELEASE_URL_PREFIX)
    };
    let installer_url = parsed
        .assets
        .into_iter()
        .find(|a| {
            let lower = a.name.to_lowercase();
            lower.starts_with("gamefocus_setup")
                && lower.ends_with(".exe")
                && a.browser_download_url.starts_with(ALLOWED_RELEASE_URL_PREFIX)
        })
        .map(|a| a.browser_download_url);

    let update_available = compare_semver(current_version, &latest_version) == Ordering::Less;

    Ok(UpdateCheckResult {
        current_version: current_version.trim().trim_start_matches(['v', 'V']).to_string(),
        latest_version,
        update_available,
        release_url,
        installer_url,
        release_name: parsed.name,
        published_at: parsed.published_at,
    })
}

pub fn check_latest_release(current_version: &str) -> Result<UpdateCheckResult, String> {
    let body = winhttp_get_https(
        GITHUB_API_HOST,
        GITHUB_LATEST_RELEASE_PATH,
        "GameFocus-Updater/1.0",
        12_000,
        512 * 1024,
    )?;
    parse_github_release_json(&body, current_version)
}
