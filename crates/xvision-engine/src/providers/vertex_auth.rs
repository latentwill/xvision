//! Local Google Vertex AI authentication using ADC / gcloud OAuth2.
//!
//! Resolves short-lived Google Cloud OAuth2 bearer tokens from local
//! Application Default Credentials (`adc.json` / `application_default_credentials.json`)
//! or `gcloud auth print-access-token`, allowing local Xvision instances to
//! call Vertex AI endpoints billed to the operator's Google Cloud credits.
//!
//! All HTTP token exchanges pin IPv4 to avoid macOS IPv6 stalls to Google APIs.
//! Bearer tokens are cached in memory for 35 minutes and never logged.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use reqwest::Url;

const TOKEN_CACHE_TTL: Duration = Duration::from_secs(35 * 60);
const TOKEN_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
const GCLOUD_CMD_TIMEOUT: Duration = Duration::from_secs(15);
const OAUTH2_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

static TOKEN_CACHE: OnceLock<Mutex<HashMap<String, (String, Instant)>>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ts-export",
    ts(export, export_to = "../../../frontend/web/src/api/types.gen/")
)]
pub struct VertexAuthStatus {
    pub available: bool,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_account: Option<String>,
}

/// Returns `true` when `base_url` points at a Google Vertex AI endpoint.
pub fn is_vertex_ai_endpoint(base_url: &str) -> bool {
    let Ok(url) = Url::parse(base_url.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    lower == "aiplatform.googleapis.com"
        || (lower.ends_with("-aiplatform.googleapis.com")
            && lower.len() > "-aiplatform.googleapis.com".len())
        || lower.ends_with(".aiplatform.googleapis.com")
}

/// Build a `reqwest::Client` pinned to IPv4 so Google API calls on macOS do
/// not stall on broken IPv6 routes.
pub fn build_ipv4_http_client(
    timeout: Duration,
    connect_timeout: Duration,
) -> std::result::Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .build()
}

fn gcloud_config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CLOUDSDK_CONFIG") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    dirs::home_dir().map(|h| h.join(".config").join("gcloud"))
}

fn parse_gcloud_core_ini(raw: &str) -> (Option<String>, Option<String>) {
    let mut in_core = false;
    let mut project = None;
    let mut account = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_core = trimmed.eq_ignore_ascii_case("[core]");
            continue;
        }
        if !in_core {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            if key.eq_ignore_ascii_case("project") {
                project = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("account") {
                account = Some(val.to_string());
            }
        }
    }
    (project, account)
}

/// Detect default `(gcp_project, gcp_account)` from environment variables and
/// local `~/.config/gcloud` configuration files without spawning subprocesses.
pub fn detect_gcloud_defaults() -> (Option<String>, Option<String>) {
    let env_project = ["GCP_PROJECT", "GOOGLE_CLOUD_PROJECT", "CLOUDSDK_CORE_PROJECT"]
        .iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        });
    let env_account = std::env::var("CLOUDSDK_CORE_ACCOUNT")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    let (file_project, file_account) = if let Some(cfg_dir) = gcloud_config_dir() {
        let active = std::fs::read_to_string(cfg_dir.join("active_config"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string());
        let cfg_file = cfg_dir
            .join("configurations")
            .join(format!("config_{active}"));
        std::fs::read_to_string(cfg_file)
            .ok()
            .map(|raw| parse_gcloud_core_ini(&raw))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    (env_project.or(file_project), env_account.or(file_account))
}

fn candidate_adc_paths(account: Option<&str>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(explicit) = std::env::var("GOOGLE_APPLICATION_CREDENTIALS") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            paths.push(PathBuf::from(trimmed));
        }
    }
    if let Some(cfg_dir) = gcloud_config_dir() {
        if let Some(acct) = account.map(str::trim).filter(|s| !s.is_empty()) {
            paths.push(cfg_dir.join("legacy_credentials").join(acct).join("adc.json"));
        }
        paths.push(cfg_dir.join("application_default_credentials.json"));
    }
    paths
}

fn gcloud_in_path() -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let bin = dir.join("gcloud");
        bin.is_file()
    })
}

fn is_valid_adc_refresh_file(path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.get("refresh_token")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
        && val
            .get("client_id")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
        && val
            .get("client_secret")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
}

/// Inspect local Vertex AI credential availability without performing network
/// calls or exposing any secrets.
pub fn check_vertex_adc_status(account: Option<&str>) -> VertexAuthStatus {
    let (detected_project, detected_account) = detect_gcloud_defaults();
    let effective_account = account
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| detected_account.clone());

    for env_name in ["VERTEX_AI_ACCESS_TOKEN", "GOOGLE_OAUTH_ACCESS_TOKEN"] {
        if std::env::var(env_name)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
        {
            return VertexAuthStatus {
                available: true,
                source: "env".to_string(),
                detected_project,
                detected_account: effective_account,
            };
        }
    }

    if candidate_adc_paths(effective_account.as_deref())
        .into_iter()
        .any(|p| is_valid_adc_refresh_file(&p))
    {
        return VertexAuthStatus {
            available: true,
            source: "adc".to_string(),
            detected_project,
            detected_account: effective_account,
        };
    }

    if gcloud_in_path() {
        return VertexAuthStatus {
            available: true,
            source: "gcloud".to_string(),
            detected_project,
            detected_account: effective_account,
        };
    }

    VertexAuthStatus {
        available: false,
        source: "none".to_string(),
        detected_project,
        detected_account: effective_account,
    }
}

#[derive(Deserialize)]
struct AdcRefreshCredentials {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: Option<String>,
}

async fn exchange_adc_refresh_token(path: &Path) -> Result<String> {
    let raw = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("read ADC file {}", path.display()))?;
    let creds: AdcRefreshCredentials = serde_json::from_str(&raw)
        .with_context(|| format!("parse ADC refresh credentials in {}", path.display()))?;
    let client = build_ipv4_http_client(TOKEN_EXCHANGE_TIMEOUT, TOKEN_EXCHANGE_TIMEOUT)
        .context("build IPv4 OAuth2 HTTP client")?;
    let resp = client
        .post(OAUTH2_TOKEN_URL)
        .json(&serde_json::json!({
            "client_id": creds.client_id,
            "client_secret": creds.client_secret,
            "refresh_token": creds.refresh_token,
            "grant_type": "refresh_token",
        }))
        .send()
        .await
        .context("exchange Google ADC refresh token")?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("OAuth2 token exchange failed ({status}): {body}");
    }
    let parsed: OAuthTokenResponse = resp
        .json()
        .await
        .context("decode OAuth2 token exchange JSON")?;
    let token = parsed
        .access_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .context("OAuth2 token exchange returned empty access_token")?;
    Ok(token)
}

async fn gcloud_print_access_token(account: Option<&str>) -> Result<String> {
    let mut cmd = tokio::process::Command::new("gcloud");
    if let Some(acct) = account.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg(format!("--account={acct}"));
    }
    cmd.args(["auth", "print-access-token"]);
    let output = tokio::time::timeout(GCLOUD_CMD_TIMEOUT, cmd.output())
        .await
        .context("timed out waiting for `gcloud auth print-access-token`")?
        .context("failed to execute `gcloud auth print-access-token`")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "`gcloud auth print-access-token` exited with {}: {}",
            output.status,
            stderr.trim()
        );
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if token.is_empty() {
        anyhow::bail!("`gcloud auth print-access-token` returned an empty token");
    }
    Ok(token)
}

/// Resolve a short-lived Google Cloud OAuth2 access token for local Vertex AI
/// calls. Uses a 35-minute in-memory cache unless `force_refresh` is set.
pub async fn resolve_vertex_access_token(
    account: Option<&str>,
    force_refresh: bool,
) -> Result<String> {
    let (_, detected_account) = detect_gcloud_defaults();
    let effective_account = account
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(detected_account);
    let cache_key = effective_account.clone().unwrap_or_default();

    if !force_refresh {
        let lock = TOKEN_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = lock.lock() {
            if let Some((tok, ts)) = guard.get(&cache_key) {
                if ts.elapsed() < TOKEN_CACHE_TTL {
                    return Ok(tok.clone());
                }
            }
        }
    }

    for env_name in ["VERTEX_AI_ACCESS_TOKEN", "GOOGLE_OAUTH_ACCESS_TOKEN"] {
        if let Ok(tok) = std::env::var(env_name) {
            let trimmed = tok.trim().to_string();
            if !trimmed.is_empty() {
                return Ok(trimmed);
            }
        }
    }

    let mut errors = Vec::new();
    for path in candidate_adc_paths(effective_account.as_deref()) {
        if !path.is_file() {
            continue;
        }
        match exchange_adc_refresh_token(&path).await {
            Ok(tok) => {
                let lock = TOKEN_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
                if let Ok(mut guard) = lock.lock() {
                    guard.insert(cache_key, (tok.clone(), Instant::now()));
                }
                return Ok(tok);
            }
            Err(err) => {
                errors.push(format!("{}: {err}", path.display()));
            }
        }
    }

    match gcloud_print_access_token(effective_account.as_deref()).await {
        Ok(tok) => {
            let lock = TOKEN_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(mut guard) = lock.lock() {
                guard.insert(cache_key, (tok.clone(), Instant::now()));
            }
            Ok(tok)
        }
        Err(err) => {
            errors.push(err.to_string());
            anyhow::bail!(
                "unable to resolve Vertex AI OAuth2 access token via ADC or gcloud ({}). \
                 Run `gcloud auth application-default login` or `gcloud auth login`.",
                errors.join("; ")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_vertex_ai_endpoints() {
        assert!(is_vertex_ai_endpoint(
            "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi"
        ));
        assert!(is_vertex_ai_endpoint(
            "https://us-central1-aiplatform.googleapis.com/v1/projects/p/locations/us-central1/endpoints/openapi"
        ));
        assert!(!is_vertex_ai_endpoint(
            "https://generativelanguage.googleapis.com/v1beta/openai"
        ));
        assert!(!is_vertex_ai_endpoint("https://api.openai.com/v1"));
        assert!(!is_vertex_ai_endpoint("not-a-url"));
    }

    #[test]
    fn parses_gcloud_core_ini() {
        let ini = r#"
[compute]
region = us-central1

[core]
account = trader@example.com
project = my-gcp-project
disable_usage_reporting = True
"#;
        let (proj, acct) = parse_gcloud_core_ini(ini);
        assert_eq!(proj.as_deref(), Some("my-gcp-project"));
        assert_eq!(acct.as_deref(), Some("trader@example.com"));
    }

    #[test]
    fn validates_adc_refresh_file_shape() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("adc.json");
        std::fs::write(
            &good,
            r#"{"client_id":"cid","client_secret":"csec","refresh_token":"rtok","type":"authorized_user"}"#,
        )
        .unwrap();
        assert!(is_valid_adc_refresh_file(&good));

        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, r#"{"client_id":"cid"}"#).unwrap();
        assert!(!is_valid_adc_refresh_file(&bad));
    }
}
