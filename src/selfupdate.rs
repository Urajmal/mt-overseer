//! App updates from GitHub Releases: check the latest release, download its
//! `mt-overseer.exe` and swap it in place of the running exe.
//!
//! Publishing a release: bump `version` in Cargo.toml, build, then
//! `gh release create vX.Y.Z target/release/mt-overseer.exe --title vX.Y.Z --notes "..."`.
//! Works only while the repository (or its releases) is public: GitHub answers 404 otherwise.

use std::path::PathBuf;
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO: &str = "Urajmal/mt-overseer";
pub const AUTHOR: &str = "Urajmal";
pub const LICENSE: &str = "Proprietary, all rights reserved (not open-source yet)";
const ASSET: &str = "mt-overseer.exe";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub notes: String,
    asset_url: Option<String>,
    asset_size: u64,
}

impl Release {
    pub fn is_newer(&self) -> bool {
        parse(&self.version) > parse(VERSION)
    }
    pub fn can_install(&self) -> bool {
        self.asset_url.is_some()
    }
}

fn parse(v: &str) -> Vec<u64> {
    v.trim_start_matches(['v', 'V'])
        .split(['.', '-'])
        .map_while(|p| p.parse().ok())
        .collect()
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("mt-overseer/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())
}

/// The latest published release on GitHub.
pub fn check() -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = client()?
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|e| format!("Cannot reach GitHub: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("No public release on GitHub (the repository is private or has no releases)".into());
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub answered {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().map_err(|e| format!("Bad answer from GitHub: {e}"))?;
    let asset = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(ASSET))));
    Ok(Release {
        version: v["tag_name"].as_str().unwrap_or("?").trim_start_matches(['v', 'V']).to_string(),
        url: v["html_url"].as_str().unwrap_or_default().to_string(),
        notes: v["body"].as_str().unwrap_or_default().to_string(),
        asset_url: asset.and_then(|a| a["browser_download_url"].as_str()).map(String::from),
        asset_size: asset.and_then(|a| a["size"].as_u64()).unwrap_or(0),
    })
}

fn old_path(exe: &std::path::Path) -> PathBuf {
    exe.with_extension("old.exe")
}

/// Downloads the release exe and puts it in place of the running one (Windows lets a
/// running exe be renamed). The new version runs after a restart.
pub fn install(r: &Release) -> Result<(), String> {
    let url = r.asset_url.as_deref().ok_or("The release has no mt-overseer.exe")?;
    let data = client()?
        .get(url)
        .send()
        .and_then(|x| x.error_for_status())
        .and_then(|x| x.bytes())
        .map_err(|e| format!("Download failed: {e}"))?;
    if data.len() < 100_000 || (r.asset_size > 0 && data.len() as u64 != r.asset_size) || !data.starts_with(b"MZ") {
        return Err(format!("Downloaded file looks wrong ({} bytes)", data.len()));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new = exe.with_extension("new.exe");
    let old = old_path(&exe);
    std::fs::write(&new, &data).map_err(|e| format!("Cannot write {}: {e}", new.display()))?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("Cannot move the running exe aside: {e}"))?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("Cannot put the new exe in place: {e}"));
    }
    Ok(())
}

/// Starts the (new) exe again; the caller then closes this window.
pub fn restart() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Removes the exe left over from the last update.
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(old_path(&exe));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_compare() {
        assert!(parse("v0.10.0") > parse("0.9.3"));
        assert!(parse("1.0.0") > parse("0.99"));
        assert!(parse("0.2.0") == parse("v0.2.0"));
    }
}
