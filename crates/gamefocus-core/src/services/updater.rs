use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::native::win32::winhttp_get_https;

pub const GITHUB_API_HOST: &str = "api.github.com";
pub const GITHUB_LATEST_RELEASE_PATH: &str = "/repos/kabrik-gg/GameFocus/releases/latest";
pub const ALLOWED_RELEASE_URL_PREFIX: &str = "https://github.com/kabrik-gg/GameFocus/";
pub const ALLOWED_RELEASE_RELEASES_PREFIX: &str = "https://github.com/kabrik-gg/GameFocus/releases/";

pub fn is_safe_release_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !trimmed.starts_with(ALLOWED_RELEASE_RELEASES_PREFIX)
        || trimmed.contains("..")
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
    {
        return false;
    }
    trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '/' | ':' | '.' | '-' | '_' | '~' | '%' | '+' | '?' | '=' | '&' | '#'
            )
    })
}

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

fn parse_semver_parts(raw: &str) -> ((u64, u64, u64), Option<String>) {
    let without_build = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split('+')
        .next()
        .unwrap_or("");
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p.trim().to_string()).filter(|s| !s.is_empty())),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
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
    ((major, minor, patch), pre)
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let a_ids: Vec<&str> = a.split('.').collect();
    let b_ids: Vec<&str> = b.split('.').collect();
    for (ia, ib) in a_ids.iter().zip(b_ids.iter()) {
        let na = ia.parse::<u64>();
        let nb = ib.parse::<u64>();
        let ord = match (na, nb) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => ia.cmp(ib),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a_ids.len().cmp(&b_ids.len())
}

pub fn compare_semver(current: &str, latest: &str) -> Ordering {
    let (c_core, c_pre) = parse_semver_parts(current);
    let (l_core, l_pre) = parse_semver_parts(latest);
    match c_core.cmp(&l_core) {
        Ordering::Equal => match (c_pre.as_deref(), l_pre.as_deref()) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => compare_prerelease(a, b),
        },
        other => other,
    }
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
    let release_url = if is_safe_release_url(&parsed.html_url) {
        parsed.html_url.trim().to_string()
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
                && is_safe_release_url(&a.browser_download_url)
        })
        .map(|a| a.browser_download_url.trim().to_string());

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
