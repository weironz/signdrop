use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/weironz/signdrop/releases/latest";

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub html_url: String,
    pub setup_asset_url: Option<String>,
    pub setup_asset_name: Option<String>,
    pub portable_asset_url: Option<String>,
    pub portable_asset_name: Option<String>,
    pub sha256sums_url: Option<String>,
}

#[derive(Debug, Clone)]
pub enum UpdateCheckResult {
    UpToDate { current: String, latest: String },
    UpdateAvailable(ReleaseInfo),
}

#[derive(Deserialize)]
struct GithubReleaseApi {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAssetApi>,
}

#[derive(Deserialize)]
struct GithubAssetApi {
    name: String,
    browser_download_url: String,
}

fn parse_semver_triple(v: &str) -> Option<(u64, u64, u64)> {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let main_part = clean.split(['-', '+']).next()?;
    let mut parts = main_part.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// Returns `true` if `latest` is strictly newer than `current` (e.g. `v0.1.2` > `0.1.1`).
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver_triple(current), parse_semver_triple(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

fn curl_cmd() -> Command {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("curl.exe");
        c.creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = Command::new("curl");

    cmd.args(["-fsSL", "--connect-timeout", "10", "--max-time", "120"]);
    cmd
}

/// Query GitHub Releases API for the latest published version of SignDrop.
/// Only invoked on explicit user action (zero background telemetry on startup).
pub fn check_for_update(current_version: &str) -> Result<UpdateCheckResult> {
    let ua = format!("SignDrop/{current_version}");
    let output = curl_cmd()
        .args([
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {ua}"),
            GITHUB_LATEST_RELEASE_API,
        ])
        .output()
        .context("无法调用系统 curl 检查更新")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("请求 GitHub 更新接口失败: {}", stderr.trim());
    }

    let api: GithubReleaseApi =
        serde_json::from_slice(&output.stdout).context("解析 GitHub Release 响应失败")?;

    let latest_clean = api
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();

    if !is_newer_version(current_version, &latest_clean) {
        return Ok(UpdateCheckResult::UpToDate {
            current: current_version.trim_start_matches(['v', 'V']).to_string(),
            latest: latest_clean,
        });
    }

    let mut setup_asset_url = None;
    let mut setup_asset_name = None;
    let mut portable_asset_url = None;
    let mut portable_asset_name = None;
    let mut sha256sums_url = None;

    for asset in api.assets {
        let lower = asset.name.to_ascii_lowercase();
        if lower.ends_with("-windows-x86_64-setup.exe") {
            setup_asset_name = Some(asset.name);
            setup_asset_url = Some(asset.browser_download_url);
        } else if lower.ends_with("-windows-x86_64-portable.zip") {
            portable_asset_name = Some(asset.name);
            portable_asset_url = Some(asset.browser_download_url);
        } else if lower == "sha256sums.txt" {
            sha256sums_url = Some(asset.browser_download_url);
        }
    }

    Ok(UpdateCheckResult::UpdateAvailable(ReleaseInfo {
        version: latest_clean,
        tag_name: api.tag_name,
        html_url: api.html_url,
        setup_asset_url,
        setup_asset_name,
        portable_asset_url,
        portable_asset_name,
        sha256sums_url,
    }))
}

fn download_file(url: &str, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = dest.with_extension("part");
    let status = curl_cmd()
        .args(["-o"])
        .arg(&part)
        .arg(url)
        .status()
        .with_context(|| format!("下载更新文件失败: {url}"))?;

    if !status.success() {
        let _ = fs::remove_file(&part);
        bail!("下载更新文件失败（退出码 {:?}）", status.code());
    }
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&part, dest)?;
    Ok(())
}

fn verify_sha256(file_path: &Path, expected_hex: &str) -> Result<()> {
    let bytes = fs::read(file_path).context("读取已下载更新包失败")?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual_hex = format!("{:x}", hasher.finalize());
    if !actual_hex.eq_ignore_ascii_case(expected_hex.trim()) {
        bail!(
            "安装包 SHA-256 校验失败（期望 {}，实际 {}）",
            expected_hex.trim(),
            actual_hex
        );
    }
    Ok(())
}

fn parse_expected_sha256(sums_text: &str, filename: &str) -> Option<String> {
    for line in sums_text.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        if name.eq_ignore_ascii_case(filename) {
            return Some(hash.to_string());
        }
    }
    None
}

/// Download, SHA-256 verify, and launch the updater for `release`.
///
/// Once this returns `Ok`, the caller should exit immediately so the updater can replace
/// the running executable and relaunch the updated version.
pub fn download_and_apply_update(release: &ReleaseInfo, is_portable: bool) -> Result<PathBuf> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (release, is_portable);
        bail!("当前平台暂不支持自动安装更新，请前往 GitHub Releases 手动下载");
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        let update_dir = std::env::temp_dir()
            .join("SignDrop-Update")
            .join(&release.tag_name);
        fs::create_dir_all(&update_dir)?;

        // Fetch SHA256SUMS.txt if published
        let sums_text = if let Some(ref sums_url) = release.sha256sums_url {
            let sums_path = update_dir.join("SHA256SUMS.txt");
            download_file(sums_url, &sums_path)?;
            Some(fs::read_to_string(&sums_path).unwrap_or_default())
        } else {
            None
        };

        if is_portable
            && let (Some(url), Some(name)) =
                (&release.portable_asset_url, &release.portable_asset_name)
        {
            let zip_path = update_dir.join(name);
            download_file(url, &zip_path)?;
            if let Some(ref sums) = sums_text
                && let Some(expected) = parse_expected_sha256(sums, name)
            {
                verify_sha256(&zip_path, &expected)?;
            }

            let exe_path = std::env::current_exe().context("无法获取当前可执行文件路径")?;
            let install_dir = exe_path
                .parent()
                .context("无法解析当前便携版目录")?
                .to_path_buf();

            let script_path = update_dir.join("apply-portable-update.ps1");
            let script = format!(
                r#"$ErrorActionPreference = 'Stop'
Start-Sleep -Milliseconds 500
Get-Process -Name 'SignDrop','signdrop-desktop' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 400
$extractDir = '{extract}'
if (Test-Path $extractDir) {{ Remove-Item -Recurse -Force $extractDir }}
Expand-Archive -Path '{zip}' -DestinationPath $extractDir -Force
Get-ChildItem -Path $extractDir | Where-Object {{ $_.Name -ne 'data' }} | ForEach-Object {{
    Copy-Item -Path $_.FullName -Destination '{target}' -Recurse -Force
}}
$newExe = Join-Path '{target}' 'SignDrop.exe'
if (Test-Path $newExe) {{ Start-Process -FilePath $newExe }}
"#,
                extract = update_dir
                    .join("extracted")
                    .display()
                    .to_string()
                    .replace('\'', "''"),
                zip = zip_path.display().to_string().replace('\'', "''"),
                target = install_dir.display().to_string().replace('\'', "''"),
            );
            fs::write(&script_path, script)?;

            Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-WindowStyle",
                    "Hidden",
                    "-File",
                ])
                .arg(&script_path)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .context("启动便携版自动更新脚本失败")?;

            return Ok(zip_path);
        }

        // Standard Windows Setup installer upgrade
        let (Some(url), Some(name)) = (&release.setup_asset_url, &release.setup_asset_name) else {
            bail!("新版本中未找到 Windows 安装包，请访问 {}", release.html_url);
        };
        let setup_path = update_dir.join(name);
        download_file(url, &setup_path)?;
        if let Some(ref sums) = sums_text
            && let Some(expected) = parse_expected_sha256(sums, name)
        {
            verify_sha256(&setup_path, &expected)?;
        }

        // Force-close any running instances and run silent Inno Setup upgrade (which auto-relaunches SignDrop.exe)
        Command::new(&setup_path)
            .args([
                "/SILENT",
                "/CLOSEAPPLICATIONS",
                "/FORCECLOSEAPPLICATIONS",
                "/NORESTART",
            ])
            .spawn()
            .context("启动新版本安装程序失败")?;

        Ok(setup_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("0.1.1", "v0.1.2"));
        assert!(is_newer_version("0.1.2", "0.2.0"));
        assert!(is_newer_version("0.9.9", "1.0.0"));
        assert!(!is_newer_version("0.1.2", "v0.1.2"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
    }

    #[test]
    fn parses_sha256sums_correctly() {
        let txt = "aaaa1111  SignDrop-v0.1.2-windows-x86_64-setup.exe\nbbbb2222  SignDrop-v0.1.2-windows-x86_64-portable.zip\n";
        assert_eq!(
            parse_expected_sha256(txt, "SignDrop-v0.1.2-windows-x86_64-setup.exe").as_deref(),
            Some("aaaa1111")
        );
        assert_eq!(parse_expected_sha256(txt, "missing.exe"), None);
    }
}
