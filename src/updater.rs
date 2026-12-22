//! Self-updater backed by GitHub Releases.
//!
//! Checks `https://api.github.com/repos/seiei-n/kiriterm/releases/latest`,
//! downloads the macOS `.app` zip archive, verifies the extracted bundle,
//! atomically swaps it into place (with rollback on error), and schedules a
//! relaunch.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

pub const REPO_SLUG: &str = "seiei-n/kiriterm";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Metadata for an available GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub download_url: Option<String>,
}

/// Result of checking GitHub Releases for a newer version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    UpToDate { current: String },
    Available(ReleaseInfo),
}

/// UI-facing update state displayed in the Settings overlay and tab bar.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseInfo),
    Installing(String),
    Restarting(String),
    Error(String),
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// Parsed semantic version (major.minor.patch + optional prerelease flag).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: bool,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch, !self.prerelease).cmp(&(
            other.major,
            other.minor,
            other.patch,
            !other.prerelease,
        ))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Parse a tag or version string such as `"v0.2.0"`, `"0.2.0"`, or `"v0.2.0-rc.1"`.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let (core, prerelease) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let core = core.split_once('+').map(|(c, _)| c).unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

/// Returns `true` when `latest` is strictly newer than `current`.
pub fn is_newer(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

/// Choose the best macOS bundle `.zip` asset from a GitHub Release.
fn pick_macos_zip_asset(assets: &[GitHubAsset]) -> Option<String> {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    let zips: Vec<&GitHubAsset> = assets
        .iter()
        .filter(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
        .collect();
    if zips.is_empty() {
        return None;
    }
    // 1. Exact architecture match (e.g. KiriTerm-0.2.0-macos-arm64.zip)
    if let Some(a) = zips.iter().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        lower.contains(arch) && (lower.contains("macos") || lower.contains("darwin"))
    }) {
        return Some(a.browser_download_url.clone());
    }
    // 2. Universal macOS zip
    if let Some(a) = zips.iter().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        lower.contains("universal") || lower.contains("macos") || lower.contains("darwin")
    }) {
        return Some(a.browser_download_url.clone());
    }
    // 3. Any KiriTerm .zip fallback
    zips.first().map(|a| a.browser_download_url.clone())
}

/// Parse a GitHub Releases API JSON response and compare against `current_version`.
pub fn parse_release_json(json: &str, current_version: &str) -> Result<UpdateCheck> {
    let release: GitHubRelease =
        serde_json::from_str(json).context("invalid GitHub release JSON")?;
    if release.draft || release.prerelease {
        return Ok(UpdateCheck::UpToDate {
            current: current_version.to_string(),
        });
    }
    let version = release
        .tag_name
        .trim()
        .strip_prefix('v')
        .unwrap_or(release.tag_name.trim())
        .to_string();
    if is_newer(current_version, &version) {
        let download_url = pick_macos_zip_asset(&release.assets);
        Ok(UpdateCheck::Available(ReleaseInfo {
            version,
            tag: release.tag_name,
            html_url: if release.html_url.is_empty() {
                format!("https://github.com/{REPO_SLUG}/releases/latest")
            } else {
                release.html_url
            },
            download_url,
        }))
    } else {
        Ok(UpdateCheck::UpToDate {
            current: current_version.to_string(),
        })
    }
}

/// Find the enclosing `.app` bundle directory for an executable path
/// (e.g. `/Applications/KiriTerm.app/Contents/MacOS/kiriterm` -> `/Applications/KiriTerm.app`).
pub fn app_bundle_for_exe(exe: &Path) -> Option<PathBuf> {
    for ancestor in exe.ancestors() {
        if ancestor
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

/// Resolve the `.app` bundle that is currently running, if launched from a bundle.
pub fn current_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let canonical = exe.canonicalize().unwrap_or(exe);
    app_bundle_for_exe(&canonical)
}

/// Query GitHub Releases for the latest stable KiriTerm version.
pub fn check_for_updates() -> Result<UpdateCheck> {
    let url = format!("https://api.github.com/repos/{REPO_SLUG}/releases/latest");
    let user_agent = format!("KiriTerm/{CURRENT_VERSION}");
    let output = Command::new("/usr/bin/curl")
        .args([
            "-sSL",
            "--connect-timeout",
            "5",
            "--max-time",
            "15",
            "-w",
            "\n%{http_code}",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {user_agent}"),
            &url,
        ])
        .output()
        .context("failed to run curl")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("update check failed: {}", stderr.trim());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let (body, status_line) = stdout
        .rsplit_once('\n')
        .ok_or_else(|| anyhow!("unexpected response from GitHub API"))?;
    let status_code: u16 = status_line.trim().parse().unwrap_or(0);

    // A brand-new repository with no published releases yet returns HTTP 404.
    if status_code == 404 {
        return Ok(UpdateCheck::UpToDate {
            current: CURRENT_VERSION.to_string(),
        });
    }
    if status_code != 200 {
        bail!("GitHub API returned HTTP {status_code}");
    }

    parse_release_json(body, CURRENT_VERSION)
}

/// Download the release zip, verify the extracted `KiriTerm.app`, and replace
/// the currently installed `.app` bundle (with rollback on error).
pub fn install_update(release: &ReleaseInfo) -> Result<PathBuf> {
    let target_app = current_app_bundle().ok_or_else(|| {
        anyhow!(
            "self-update requires running from KiriTerm.app (download manually from {})",
            release.html_url
        )
    })?;
    let download_url = release.download_url.as_deref().ok_or_else(|| {
        anyhow!(
            "release {} has no macOS .zip asset (see {})",
            release.tag,
            release.html_url
        )
    })?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let work_dir = std::env::temp_dir().join(format!(
        "kiriterm-update-{}-{stamp}",
        std::process::id()
    ));
    let extract_dir = work_dir.join("extracted");
    std::fs::create_dir_all(&extract_dir)
        .with_context(|| format!("failed to create {}", extract_dir.display()))?;

    let result = (|| -> Result<PathBuf> {
        let zip_path = work_dir.join("KiriTerm.zip");
        let user_agent = format!("KiriTerm/{CURRENT_VERSION}");
        let status = Command::new("/usr/bin/curl")
            .args([
                "-fsSL",
                "--connect-timeout",
                "10",
                "--max-time",
                "120",
                "-H",
                &format!("User-Agent: {user_agent}"),
                "-o",
            ])
            .arg(&zip_path)
            .arg(download_url)
            .status()
            .context("failed to run curl")?;
        if !status.success() {
            bail!("failed to download update archive");
        }

        // `ditto` preserves macOS resource forks, symlinks, and code signatures.
        let status = Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(&zip_path)
            .arg(&extract_dir)
            .status()
            .context("failed to run ditto")?;
        if !status.success() {
            bail!("failed to extract update archive");
        }

        let staged_app = find_app_bundle(&extract_dir)
            .ok_or_else(|| anyhow!("update archive did not contain KiriTerm.app"))?;
        let staged_bin = staged_app.join("Contents/MacOS/kiriterm");
        if !staged_bin.is_file() {
            bail!("extracted bundle is missing Contents/MacOS/kiriterm");
        }

        // Verify code signature integrity (works for both Developer ID and ad-hoc).
        let sig_ok = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&staged_app)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !sig_ok {
            bail!("downloaded KiriTerm.app failed code signature verification");
        }

        replace_app_bundle(&staged_app, &target_app)?;
        Ok(target_app)
    })();

    let _ = std::fs::remove_dir_all(&work_dir);
    result
}

fn find_app_bundle(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("KiriTerm.app");
    if direct.is_dir() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        {
            return Some(path);
        }
    }
    None
}

/// Swap `staged_app` into `target_app` using a sibling backup with rollback.
pub(crate) fn replace_app_bundle(staged_app: &Path, target_app: &Path) -> Result<()> {
    let parent = target_app
        .parent()
        .ok_or_else(|| anyhow!("invalid app bundle path {}", target_app.display()))?;
    let name = target_app
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("KiriTerm.app");
    let backup = parent.join(format!(".{name}.backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&backup);

    // Stage into the destination directory first so the final swap is a fast
    // same-filesystem rename (even when /tmp and /Applications are separate volumes).
    let incoming = parent.join(format!(".{name}.new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&incoming);
    let copy_status = Command::new("/usr/bin/ditto")
        .arg(staged_app)
        .arg(&incoming)
        .status()
        .context("failed to copy updated app bundle")?;
    if !copy_status.success() {
        let _ = std::fs::remove_dir_all(&incoming);
        bail!(
            "cannot write to {} (check directory permissions)",
            parent.display()
        );
    }

    if target_app.exists() {
        if let Err(err) = std::fs::rename(target_app, &backup) {
            let _ = std::fs::remove_dir_all(&incoming);
            return Err(err).with_context(|| {
                format!("failed to back up {}", target_app.display())
            });
        }
    }

    if let Err(err) = std::fs::rename(&incoming, target_app) {
        // Roll back to the previous working app bundle.
        if backup.exists() {
            let _ = std::fs::rename(&backup, target_app);
        }
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(err).with_context(|| {
            format!("failed to install {}", target_app.display())
        });
    }

    let _ = std::fs::remove_dir_all(&backup);
    Ok(())
}

/// Spawn a detached helper that opens the updated `.app` right after the
/// current process exits.
pub fn schedule_relaunch(app_path: &Path) -> Result<()> {
    Command::new("/bin/sh")
        .args(["-c", "sleep 0.4; open -n \"$1\"", "kiriterm-relaunch"])
        .arg(app_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("failed to schedule relaunch")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer("0.1.0", "0.2.0"));
        assert!(is_newer("0.1.0", "v0.1.1"));
        assert!(is_newer("0.1.9", "0.1.10"));
        assert!(is_newer("0.2.0-rc.1", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.1.9"));
        assert!(!is_newer("0.2.0", "0.2.0-beta.1"));
    }

    #[test]
    fn parses_github_release_and_picks_macos_zip() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/seiei-n/kiriterm/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "KiriTerm-0.2.0-checksums.txt",
                    "browser_download_url": "https://example.com/checksums.txt"
                },
                {
                    "name": "KiriTerm-0.2.0-macos-arm64.zip",
                    "browser_download_url": "https://example.com/KiriTerm-0.2.0-macos-arm64.zip"
                }
            ]
        }"#;

        let check = parse_release_json(json, "0.1.0").unwrap();
        assert_eq!(
            check,
            UpdateCheck::Available(ReleaseInfo {
                version: "0.2.0".into(),
                tag: "v0.2.0".into(),
                html_url: "https://github.com/seiei-n/kiriterm/releases/tag/v0.2.0".into(),
                download_url: Some("https://example.com/KiriTerm-0.2.0-macos-arm64.zip".into()),
            })
        );

        let same = parse_release_json(json, "0.2.0").unwrap();
        assert_eq!(same, UpdateCheck::UpToDate { current: "0.2.0".into() });
    }

    #[test]
    fn detects_enclosing_app_bundle() {
        assert_eq!(
            app_bundle_for_exe(Path::new("/Applications/KiriTerm.app/Contents/MacOS/kiriterm")),
            Some(PathBuf::from("/Applications/KiriTerm.app"))
        );
        assert_eq!(
            app_bundle_for_exe(Path::new("/Users/dev/kiriterm/target/release/kiriterm")),
            None
        );
    }

    #[test]
    fn swaps_app_bundle_atomically() {
        let base = std::env::temp_dir().join(format!("kiriterm-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let staged = base.join("staged/KiriTerm.app");
        let target = base.join("apps/KiriTerm.app");
        std::fs::create_dir_all(staged.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(target.join("Contents/MacOS")).unwrap();
        std::fs::write(target.join("Contents/MacOS/kiriterm"), b"old").unwrap();
        std::fs::write(staged.join("Contents/MacOS/kiriterm"), b"new").unwrap();

        replace_app_bundle(&staged, &target).unwrap();
        assert_eq!(
            std::fs::read(target.join("Contents/MacOS/kiriterm")).unwrap(),
            b"new"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
