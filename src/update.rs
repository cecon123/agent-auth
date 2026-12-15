use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const GITHUB_REPO: &str = "cecon123/agent-auth";
pub const CHECKSUMS_ASSET: &str = "checksums.txt";
const MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct UpdateOutcome {
    pub current_version: String,
    pub latest_version: String,
    pub updated: bool,
    pub check_only: bool,
    pub asset_name: String,
    pub binary_path: String,
}

pub fn extract_tag_from_location(location: &str) -> Option<String> {
    let trimmed = location.trim();
    let without_query = trimmed.split(['?', '#']).next()?;
    let (_, tag) = without_query.rsplit_once("/releases/tag/")?;
    let tag = tag.trim_matches('/');
    if tag.is_empty() || tag.contains('/') {
        return None;
    }
    Some(tag.to_owned())
}

pub fn parse_semver(tag: &str) -> Option<(u64, u64, u64)> {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => current.trim().trim_start_matches(['v', 'V'])
            != latest.trim().trim_start_matches(['v', 'V']),
    }
}

pub fn current_platform_asset() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("agent-auth-linux-x86_64"),
        ("linux", "aarch64") => Ok("agent-auth-linux-aarch64"),
        ("windows", "x86_64") => Ok("agent-auth-windows-x86_64.exe"),
        (os, arch) => Err(format!(
            "No prebuilt release binary for {os}/{arch}. Update via 'cargo install --git https://github.com/{GITHUB_REPO} --force'."
        )),
    }
}

pub fn parse_checksum_for_asset(checksums_text: &str, asset_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        if file == asset_name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_lowercase());
        }
    }
    None
}

pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), String> {
    let actual: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual != expected_hex.trim().to_lowercase() {
        return Err(format!(
            "SHA-256 checksum mismatch for downloaded binary (expected {expected_hex}, got {actual})"
        ));
    }
    Ok(())
}

pub fn replace_binary_atomic(target_exe: &Path, new_bytes: &[u8]) -> Result<(), String> {
    let parent = target_exe.parent().unwrap_or_else(|| Path::new("."));
    let stem = target_exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("agent-auth");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{stem}.update.{}.{nanos}", std::process::id()));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o755);
    }
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("Failed to stage update binary in {}: {e}", parent.display()))?;
    if let Err(e) = f.write_all(new_bytes).and_then(|_| f.sync_all()) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to write staged binary: {e}"));
    }
    drop(f);

    #[cfg(windows)]
    {
        // Running .exe on Windows cannot be overwritten directly, but CAN be renamed aside.
        let backup = parent.join(format!("{stem}.old"));
        if backup.exists() {
            let _ = fs::remove_file(&backup);
        }
        if target_exe.exists() {
            fs::rename(target_exe, &backup).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                format!(
                    "Failed to move running binary aside ({}): {e}",
                    target_exe.display()
                )
            })?;
        }
        if let Err(e) = fs::rename(&tmp, target_exe) {
            let _ = fs::rename(&backup, target_exe);
            let _ = fs::remove_file(&tmp);
            return Err(format!("Failed to install updated binary: {e}"));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::rename(&tmp, target_exe).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!(
                "Failed to replace binary {} (try running with appropriate permissions): {e}",
                target_exe.display()
            )
        })
    }
}

fn build_http_agent(max_redirects: u32) -> ureq::Agent {
    let builder = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .max_redirects(max_redirects)
        .user_agent(format!("agent-auth/{}", env!("CARGO_PKG_VERSION")));
    #[cfg(windows)]
    let builder = builder.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    ureq::Agent::new_with_config(builder.build())
}

fn resolve_latest_release_tag() -> Result<String, String> {
    // Use github.com/releases/latest redirect instead of api.github.com to avoid
    // unauthenticated 60 req/hr IP rate limits (HTTP 403).
    let no_redirect_agent = build_http_agent(0);
    let url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let resp = no_redirect_agent
        .head(&url)
        .call()
        .map_err(|e| format!("Failed to check GitHub Releases: {e}"))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Err(format!(
            "No published release found at https://github.com/{GITHUB_REPO}/releases yet. You can update from git with: cargo install --git https://github.com/{GITHUB_REPO} --force"
        ));
    }
    if (300..400).contains(&status) {
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| "GitHub Releases redirect missing Location header".to_owned())?;
        return extract_tag_from_location(location).ok_or_else(|| {
            format!(
                "No published release found at https://github.com/{GITHUB_REPO}/releases yet. You can update from git with: cargo install --git https://github.com/{GITHUB_REPO} --force"
            )
        });
    }
    Err(format!("GitHub Releases check returned HTTP {status}"))
}

pub fn run_update(
    check_only: bool,
    version: Option<&str>,
    force: bool,
) -> Result<UpdateOutcome, String> {
    let current_version = env!("CARGO_PKG_VERSION").to_owned();
    let asset_name = current_platform_asset()?;
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("Failed to locate current executable: {e}"))?;
    // Resolve symlinks (e.g. if invoked via `agy-auth update` or `codex-auth update`)
    let target_exe = fs::canonicalize(&exe_path).unwrap_or(exe_path);

    // Clean up any leftover Windows `.old` backup from a previous self-update
    #[cfg(windows)]
    if let (Some(parent), Some(stem)) = (
        target_exe.parent(),
        target_exe.file_name().and_then(|s| s.to_str()),
    ) {
        let _ = fs::remove_file(parent.join(format!("{stem}.old")));
    }

    let tag_name = match version {
        Some(tag) => {
            let trimmed = tag.trim();
            if trimmed.is_empty()
                || trimmed.contains('/')
                || trimmed.contains('\\')
                || trimmed.contains("..")
                || trimmed.chars().any(char::is_whitespace)
            {
                return Err(format!("Invalid release version tag '{tag}'"));
            }
            let core = trimmed.trim_start_matches(['v', 'V']);
            format!("v{core}")
        }
        None => resolve_latest_release_tag()?,
    };
    let latest_version = tag_name.trim_start_matches(['v', 'V']).to_owned();

    let needs_update =
        force || version.is_some() || is_newer_version(&current_version, &latest_version);
    if check_only || !needs_update {
        return Ok(UpdateOutcome {
            current_version,
            latest_version,
            updated: false,
            check_only,
            asset_name: asset_name.to_owned(),
            binary_path: target_exe.display().to_string(),
        });
    }

    let agent = build_http_agent(10);
    let base_url = format!("https://github.com/{GITHUB_REPO}/releases/download/{tag_name}");
    let checksums_url = format!("{base_url}/{CHECKSUMS_ASSET}");
    let binary_url = format!("{base_url}/{asset_name}");

    let mut cs_resp = agent
        .get(&checksums_url)
        .call()
        .map_err(|e| format!("Failed to download {CHECKSUMS_ASSET}: {e}"))?;
    let cs_status = cs_resp.status().as_u16();
    if cs_status == 404 {
        return Err(format!(
            "Release {tag_name} is missing '{CHECKSUMS_ASSET}' (or release does not exist)."
        ));
    }
    if !(200..300).contains(&cs_status) {
        return Err(format!(
            "Failed to download {CHECKSUMS_ASSET} (HTTP {cs_status})"
        ));
    }
    let checksums_text = cs_resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed to read {CHECKSUMS_ASSET}: {e}"))?;
    let expected_sha = parse_checksum_for_asset(&checksums_text, asset_name).ok_or_else(|| {
        format!("No SHA-256 entry for '{asset_name}' found in {CHECKSUMS_ASSET}")
    })?;

    let mut bin_resp = agent
        .get(&binary_url)
        .call()
        .map_err(|e| format!("Failed to download {asset_name}: {e}"))?;
    let bin_status = bin_resp.status().as_u16();
    if bin_status == 404 {
        return Err(format!(
            "Release {tag_name} does not contain asset '{asset_name}'."
        ));
    }
    if !(200..300).contains(&bin_status) {
        return Err(format!(
            "Failed to download {asset_name} (HTTP {bin_status})"
        ));
    }
    let bytes = bin_resp
        .body_mut()
        .with_config()
        .limit(MAX_BINARY_BYTES)
        .read_to_vec()
        .map_err(|e| format!("Failed to read downloaded binary: {e}"))?;

    verify_sha256(&bytes, &expected_sha)?;
    replace_binary_atomic(&target_exe, &bytes)?;

    Ok(UpdateOutcome {
        current_version,
        latest_version,
        updated: true,
        check_only: false,
        asset_name: asset_name.to_owned(),
        binary_path: target_exe.display().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_extract_tag_from_location() {
        assert_eq!(
            extract_tag_from_location("https://github.com/cecon123/agent-auth/releases/tag/v0.1.0")
                .as_deref(),
            Some("v0.1.0")
        );
        assert_eq!(
            extract_tag_from_location(
                "https://github.com/cecon123/agent-auth/releases/tag/v1.2.3?ref=x"
            )
            .as_deref(),
            Some("v1.2.3")
        );
        assert_eq!(
            extract_tag_from_location("https://github.com/cecon123/agent-auth/releases"),
            None
        );
    }

    #[test]
    fn test_semver_comparison() {
        assert_eq!(parse_semver("v0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_semver("1.10.3"), Some((1, 10, 3)));
        assert_eq!(parse_semver("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("invalid"), None);

        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.9", "v0.2.0"));
        assert!(is_newer_version("0.9.9", "v1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.1", "v0.2.0"));
    }

    #[test]
    fn test_checksum_parsing_and_verification() {
        let data = b"hello agent-auth binary";
        let expected = "4f8d2b6c2e2c8a28a6c1c42f1947c5d26a7d3975c7f99e4b457054f305b1b5e0";
        // Compute real sha256 to avoid brittle hardcoded guess
        use sha2::{Digest, Sha256};
        let real_hex: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let text = format!(
            "{expected}  agent-auth-windows-x86_64.exe\n{real_hex}  *agent-auth-linux-x86_64\n"
        );
        assert_eq!(
            parse_checksum_for_asset(&text, "agent-auth-linux-x86_64").as_deref(),
            Some(real_hex.as_str())
        );
        assert_eq!(parse_checksum_for_asset(&text, "missing-asset"), None);

        assert!(verify_sha256(data, &real_hex).is_ok());
        assert!(verify_sha256(b"tampered", &real_hex).is_err());
    }

    #[test]
    fn test_replace_binary_atomic_updates_file_and_sets_executable() {
        let tmp = TempDir::new().unwrap();
        let exe = tmp.path().join("agent-auth");
        std::fs::write(&exe, b"old-binary").unwrap();

        replace_binary_atomic(&exe, b"new-binary-v2").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new-binary-v2");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
    }
}
