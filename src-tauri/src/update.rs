//! Lightweight GitHub Releases update checker (uses the existing `reqwest::Client`).

use std::time::Duration;

use serde::{Deserialize, Serialize};

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/polestar-HF/glint/releases/latest";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    pub notes: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Queries GitHub Releases `latest` and compares against `current_version`.
pub async fn check_latest(
    http: &reqwest::Client,
    current_version: &str,
) -> Result<UpdateInfo, String> {
    let resp = http
        .get(LATEST_RELEASE_API)
        .header(
            reqwest::header::USER_AGENT,
            format!("Glint/{current_version}"),
        )
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("network error: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub API HTTP {}", resp.status().as_u16()));
    }

    let release: GithubRelease = resp
        .json()
        .await
        .map_err(|e| format!("invalid release payload: {e}"))?;
    Ok(info_from_release(current_version, release))
}

fn info_from_release(current_version: &str, release: GithubRelease) -> UpdateInfo {
    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let current = current_version
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let has_update = is_newer(&current, &latest_version);
    let installer_url = pick_installer_url(&release.assets);
    let notes = release.body.unwrap_or_default().trim().to_string();

    UpdateInfo {
        current_version: current,
        latest_version,
        has_update,
        release_url: release.html_url,
        installer_url,
        published_at: release.published_at,
        notes,
    }
}

fn pick_installer_url(assets: &[GithubAsset]) -> Option<String> {
    assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with("-setup.exe"))
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
        })
        .map(|a| a.browser_download_url.clone())
}

#[derive(Debug, PartialEq, Eq)]
struct Semver {
    major: u64,
    minor: u64,
    patch: u64,
    /// `None` for stable releases (which sort newer than any prerelease of the same triplet).
    prerelease: Option<String>,
}

fn parse_semver(raw: &str) -> Option<Semver> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let s = s.split('+').next().unwrap_or(s);
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (s, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some(Semver {
        major,
        minor,
        patch,
        prerelease: pre,
    })
}

/// Returns true when `latest` is strictly newer than `current`.
pub fn is_newer(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (parse_semver(current), parse_semver(latest)) else {
        return false;
    };
    let cur_core = (cur.major, cur.minor, cur.patch);
    let lat_core = (lat.major, lat.minor, lat.patch);
    if lat_core != cur_core {
        return lat_core > cur_core;
    }
    match (cur.prerelease, lat.prerelease) {
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(b)) => b > a,
        (None, None) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_including_prereleases() {
        assert!(is_newer("0.2.8", "0.2.9"));
        assert!(is_newer("v0.2.8", "v0.3.0"));
        assert!(is_newer("0.2.8", "1.0.0"));
        assert!(!is_newer("0.2.8", "0.2.8"));
        assert!(!is_newer("0.2.9", "0.2.8"));
        assert!(is_newer("0.2.9-rc.1", "0.2.9"));
        assert!(!is_newer("0.2.9", "0.2.9-rc.1"));
        assert!(is_newer("0.2.9-rc.1", "0.2.9-rc.2"));
        assert!(!is_newer("invalid", "0.2.9"));
    }

    #[test]
    fn extracts_installer_asset_from_release_payload() {
        let rel: GithubRelease = serde_json::from_str(
            r#"{
                "tag_name": "v0.2.9",
                "html_url": "https://github.com/polestar-HF/glint/releases/tag/v0.2.9",
                "published_at": "2026-11-30T10:00:00Z",
                "body": "Highlights",
                "assets": [
                    {"name": "Glint_0.2.9_x64-portable.zip", "browser_download_url": "https://example.com/p.zip"},
                    {"name": "Glint_0.2.9_x64-setup.exe", "browser_download_url": "https://example.com/setup.exe"}
                ]
            }"#,
        )
        .unwrap();
        let info = info_from_release("0.2.8", rel);
        assert!(info.has_update);
        assert_eq!(info.latest_version, "0.2.9");
        assert_eq!(
            info.installer_url.as_deref(),
            Some("https://example.com/setup.exe")
        );
    }
}
