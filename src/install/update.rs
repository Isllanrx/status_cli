use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use super::shim;
use crate::shared::telemetry;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const REPO: &str = "Isllanrx/status_cli";
const MAX_SECONDS: &str = "120";
const AUTO_EVERY_MS: u64 = 60 * 60 * 1000;
const AUTO_STAMP: &str = "auto-update.stamp";
pub const NO_AUTO_UPDATE: &str = "STATUS_CLI_NO_AUTO_UPDATE";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

pub fn run() -> Result<String, String> {
    let current = env!("CARGO_PKG_VERSION");
    let tag = latest_tag()?;
    let latest = tag.trim_start_matches('v');
    let latest_version = version(latest).ok_or_else(|| format!("unreadable release tag {tag}"))?;
    if version(current).is_some_and(|current| latest_version <= current) {
        return Ok(format!("status_cli {current} is up to date (latest release {latest})"));
    }
    let asset = asset(env::consts::OS, env::consts::ARCH)
        .ok_or_else(|| format!("no release asset for {} {}", env::consts::OS, env::consts::ARCH))?;
    let base = env::var("STATUS_CLI_BASE_URL")
        .unwrap_or_else(|_| format!("https://github.com/{REPO}/releases/download/{tag}"));
    let sums = String::from_utf8_lossy(&fetch(&format!("{base}/SHA256SUMS"))?).into_owned();
    let expected = checksum(&sums, asset).ok_or_else(|| format!("no checksum published for {asset}"))?;
    let binary = fetch(&format!("{base}/{asset}"))?;
    if hex(&Sha256::digest(&binary)) != expected.to_ascii_lowercase() {
        return Err(format!("checksum mismatch for {asset}"));
    }
    let target = env::current_exe().map_err(|err| format!("cannot locate the running binary: {err}"))?;
    replace(&target, &binary)?;
    let hint = shim::refresh(&target).map(|hint| format!("; {hint}")).unwrap_or_default();
    Ok(format!("Updated status_cli {current} -> {latest} at {}{hint}", target.display()))
}

pub fn auto(dir: &Path, now: u64) {
    if env::var_os(NO_AUTO_UPDATE).is_some() {
        return;
    }
    crate::shared::schedule(dir, AUTO_STAMP, AUTO_EVERY_MS, now, "update.auto", &["update"]);
}

fn discard_old(old: &Path) {
    if let Err(err) = fs::remove_file(old)
        && !matches!(err.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied)
    {
        telemetry::error("update", format_args!("{}: {err}", old.display()));
    }
}

fn latest_tag() -> Result<String, String> {
    if let Ok(url) = env::var("STATUS_CLI_RELEASE_URL") {
        return api_tag(&url);
    }
    api_tag(&format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .or_else(|api| redirect_tag().map_err(|redirect| format!("{api}; fallback {redirect}")))
}

fn api_tag(url: &str) -> Result<String, String> {
    let release: Release =
        serde_json::from_slice(&fetch(url)?).map_err(|err| format!("unreadable release from {url}: {err}"))?;
    Ok(release.tag_name)
}

fn redirect_tag() -> Result<String, String> {
    let url = format!("https://github.com/{REPO}/releases/latest");
    let out = crate::shared::hidden(Command::new("curl"))
        .args(["-fsSI", "--proto", "=https", "--retry", "3", "--max-time", MAX_SECONDS, &url])
        .output()
        .map_err(|err| format!("curl is required to update: {err}"))?;
    if !out.status.success() {
        return Err(format!("release lookup failed: {url}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    redirected_tag(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| format!("no release tag in the redirect of {url}"))
}

fn redirected_tag(headers: &str) -> Option<String> {
    let location = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("location").then(|| value.trim())
    })?;
    let (_, tag) = location.rsplit_once("/releases/tag/")?;
    let plain = !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b));
    plain.then(|| tag.to_owned())
}

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let out = crate::shared::hidden(Command::new("curl"))
        .args(["-fsSL", "--retry", "3", "--max-time", MAX_SECONDS, url])
        .output()
        .map_err(|err| format!("curl is required to update: {err}"))?;
    if !out.status.success() {
        return Err(format!("download failed: {url}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

fn version(text: &str) -> Option<Vec<u64>> {
    text.split(['-', '+']).next()?.split('.').map(|part| part.parse().ok()).collect()
}

fn asset(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("windows", "x86_64") => "status_cli-x86_64-pc-windows-msvc.exe",
        ("windows", "aarch64") => "status_cli-aarch64-pc-windows-msvc.exe",
        ("linux", "x86_64") => "status_cli-x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "status_cli-aarch64-unknown-linux-musl",
        ("macos", _) => "status_cli-universal-apple-darwin",
        _ => return None,
    })
}

fn checksum<'a>(sums: &'a str, asset: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let digest = fields.next()?;
        (fields.next()?.trim_start_matches('*') == asset).then_some(digest)
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn replace(target: &Path, binary: &[u8]) -> Result<(), String> {
    let staged = target.with_extension("new");
    let old = target.with_extension("old");
    discard_old(&old);
    fs::write(&staged, binary).map_err(|err| format!("cannot write {}: {err}", staged.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("cannot mark {} executable: {err}", staged.display()))?;
    }
    let runs = Command::new(&staged).arg("--version").output().is_ok_and(|out| out.status.success());
    if !runs {
        telemetry::remove("update", &staged);
        return Err(format!("downloaded binary does not run on this system: {}", staged.display()));
    }
    if cfg!(windows) {
        fs::rename(target, &old).map_err(|err| format!("cannot move {} aside: {err}", target.display()))?;
    }
    if let Err(err) = fs::rename(&staged, target) {
        if cfg!(windows) {
            telemetry::logged(
                "update.rollback",
                fs::rename(&old, target).map_err(|err| format!("{}: {err}", target.display())),
            );
        }
        telemetry::remove("update", &staged);
        return Err(format!("cannot install {}: {err}", target.display()));
    }
    discard_old(&old);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_tag_comes_from_the_release_redirect() {
        let headers = "HTTP/2 302\r\nserver: github.com\r\nLocation: https://github.com/Isllanrx/status_cli/releases/tag/v1.11.0\r\n";
        assert_eq!(redirected_tag(headers).as_deref(), Some("v1.11.0"));
        assert_eq!(redirected_tag("HTTP/2 200\r\n"), None);
        assert_eq!(redirected_tag("location: https://github.com/x/releases/tag/v1/../evil"), None);
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(version("1.10.0") > version("1.9.3"));
        assert_eq!(version("1.2.0-rc.1"), Some(vec![1, 2, 0]));
        assert_eq!(version("latest"), None);
    }

    #[test]
    fn picks_the_published_asset_per_platform() {
        assert_eq!(asset("windows", "x86_64"), Some("status_cli-x86_64-pc-windows-msvc.exe"));
        assert_eq!(asset("linux", "aarch64"), Some("status_cli-aarch64-unknown-linux-musl"));
        assert_eq!(asset("macos", "aarch64"), Some("status_cli-universal-apple-darwin"));
        assert_eq!(asset("freebsd", "x86_64"), None);
    }

    #[test]
    fn finds_the_checksum_of_the_asset() {
        let sums = "aa  status_cli-x86_64-unknown-linux-musl\nBB *status_cli-x86_64-pc-windows-msvc.exe\n";
        assert_eq!(checksum(sums, "status_cli-x86_64-pc-windows-msvc.exe"), Some("BB"));
        assert_eq!(checksum(sums, "status_cli-universal-apple-darwin"), None);
    }
}
