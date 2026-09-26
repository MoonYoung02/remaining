use crate::engine::FetchOptions;
use crate::engine::accounts::AccountContext;
use crate::engine::snapshot::{
    FetchSource, ProviderId, ProviderResult, ProviderStatus, QuotaWindow, WindowType,
};
use crate::utils::{find_home_file, read_home_file};
use regex_lite::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

const ANTIGRAVITY_RPC_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const CLOUDCODE_QUOTA_URL: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary";

pub async fn fetch(options: &FetchOptions, account: &AccountContext) -> ProviderResult {
    let id = ProviderId::Antigravity;

    // 1. Try local Language Server (Live session from Antigravity CLI or IDE)
    let candidate_urls = discover_language_server_urls(account);
    let client = reqwest::Client::new();
    let probe_timeout = Duration::from_millis(1500).min(*options.timeout);

    for base_url in candidate_urls {
        let endpoint = format!("{}{}", base_url.trim_end_matches('/'), ANTIGRAVITY_RPC_PATH);
        let resp_res = client
            .post(&endpoint)
            .header("Content-Type", "application/json")
            .body("{}")
            .timeout(probe_timeout)
            .send()
            .await;

        if let Ok(resp) = resp_res {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<Value>().await {
                    let parsed = parse_quota_summary(
                        &body,
                        Some("Antigravity".to_string()),
                        "Language Server".to_string(),
                    );
                    if parsed.status == ProviderStatus::Available {
                        return parsed;
                    }
                }
            }
        }
    }

    // 2. Try standalone Google CloudCode API with OAuth token if available
    if let Some(res) = try_fetch_via_cloudcode(&client, options, account).await {
        return res;
    }

    // 3. If neither succeeded, prompt user to launch agy or Antigravity
    ProviderResult {
        provider: id,
        name: "Antigravity".to_string(),
        status: ProviderStatus::AuthRequired,
        error: Some(
            "No active Antigravity session found. Run `agy` or open Antigravity.".to_string(),
        ),
        plan: None,
        source: Some(FetchSource::Cli),
        source_label: Some("~/.gemini/antigravity-cli".to_string()),
        windows: vec![],
        credits: vec![],
        metrics: vec![],
        account: None,
        key: None,
        identity: None,
        fetched_at: chrono::Local::now(),
    }
}

fn discover_language_server_urls(account: &AccountContext) -> Vec<String> {
    let mut urls = Vec::new();
    let mut seen_ports = HashSet::new();

    // A configured account may point at a specific Language Server
    // (`{"ls_address": "localhost:38637"}`), checked before auto-discovery.
    if let Some(addr) = account
        .setting_str(&["ls_address", "lsAddress"])
        .or_else(|| {
            std::env::var("ANTIGRAVITY_LS_ADDRESS")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
    {
        let trimmed = addr.trim();
        let url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_string()
        } else {
            format!("http://{}", trimmed)
        };
        urls.push(url);
    }

    let re = Regex::new(r"Language server listening on random port at (\d+) for HTTP\b").ok();

    if let Some(ref re) = re {
        // Check ~/.gemini/antigravity-cli/log/cli-*.log
        if let Some(log_dir) = find_home_file(".gemini/antigravity-cli/log") {
            if let Ok(entries) = std::fs::read_dir(log_dir) {
                let mut files: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("cli-") && n.ends_with(".log"))
                    })
                    .collect();
                files.sort_by(|a, b| b.cmp(a)); // newest first

                for log_file in files.into_iter().take(3) {
                    if let Ok(content) = std::fs::read_to_string(&log_file) {
                        for cap in re.captures_iter(&content) {
                            if let Some(port_match) = cap.get(1) {
                                if let Ok(port) = port_match.as_str().parse::<u16>() {
                                    if seen_ports.insert(port) {
                                        urls.push(format!("http://127.0.0.1:{}", port));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Check ~/.config/Antigravity/logs/*/ls-main.log
        if let Some(ide_logs) = find_home_file(".config/Antigravity/logs") {
            if let Ok(entries) = std::fs::read_dir(ide_logs) {
                let mut session_dirs: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.is_dir())
                    .collect();
                session_dirs.sort_by(|a, b| b.cmp(a));

                for dir in session_dirs.into_iter().take(3) {
                    let ls_log = dir.join("ls-main.log");
                    if ls_log.exists() {
                        if let Ok(content) = std::fs::read_to_string(&ls_log) {
                            for cap in re.captures_iter(&content) {
                                if let Some(port_match) = cap.get(1) {
                                    if let Ok(port) = port_match.as_str().parse::<u16>() {
                                        if seen_ports.insert(port) {
                                            urls.push(format!("http://127.0.0.1:{}", port));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    urls
}

async fn try_fetch_via_cloudcode(
    client: &reqwest::Client,
    options: &FetchOptions,
    account: &AccountContext,
) -> Option<ProviderResult> {
    // `{"credentials_file": "~/other/oauth_creds.json"}` selects another
    // CloudCode OAuth credential for this account.
    let auth_content = match account.setting_path(&["credentials_file", "auth_file"]) {
        Some(path) => std::fs::read_to_string(path).ok()?,
        None => read_home_file(".gemini/oauth_creds.json")?,
    };
    let creds: Value = serde_json::from_str(&auth_content).ok()?;
    let access_token = creds.get("access_token")?.as_str()?;

    let resp = client
        .post(CLOUDCODE_QUOTA_URL)
        .header("Authorization", format!("Bearer {}", access_token))
        .header("Content-Type", "application/json")
        .body("{}")
        .timeout(*options.timeout)
        .send()
        .await
        .ok()?;

    if resp.status().is_success() {
        let body = resp.json::<Value>().await.ok()?;
        let parsed = parse_quota_summary(
            &body,
            Some("Google AI".to_string()),
            "~/.gemini/oauth_creds.json".to_string(),
        );
        if parsed.status == ProviderStatus::Available {
            return Some(parsed);
        }
    }

    None
}

pub fn parse_quota_summary(
    body: &Value,
    plan: Option<String>,
    source_label: String,
) -> ProviderResult {
    let id = ProviderId::Antigravity;
    let mut windows = Vec::new();
    let mut seen_labels = HashSet::new();

    let root = body.get("response").unwrap_or(body);
    let groups = root.get("groups").and_then(Value::as_array);

    if let Some(groups) = groups {
        for group in groups {
            let group_name = group
                .get("displayName")
                .or_else(|| group.get("display_name"))
                .and_then(Value::as_str)
                .unwrap_or("");

            let group_prefix = if group_name.to_ascii_lowercase().contains("gemini") {
                "Gemini"
            } else if group_name.to_ascii_lowercase().contains("claude")
                || group_name.to_ascii_lowercase().contains("gpt")
                || group_name.to_ascii_lowercase().contains("3p")
            {
                "Claude/GPT"
            } else if !group_name.is_empty() {
                group_name
            } else {
                "Model"
            };

            let buckets = group.get("buckets").and_then(Value::as_array);
            if let Some(buckets) = buckets {
                for bucket in buckets {
                    let window_str = bucket
                        .get("window")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();

                    let bucket_id = bucket
                        .get("bucketId")
                        .or_else(|| bucket.get("bucket_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();

                    let (wtype, window_suffix) = if window_str == "5h" || bucket_id.contains("5h") {
                        (WindowType::FiveHours, "5-hour")
                    } else if window_str == "weekly" || bucket_id.contains("weekly") {
                        (WindowType::Weekly, "weekly")
                    } else if window_str == "monthly" || bucket_id.contains("monthly") {
                        (WindowType::Monthly, "monthly")
                    } else {
                        (WindowType::Other, "quota")
                    };

                    let label = format!("{} {}", group_prefix, window_suffix);
                    if !seen_labels.insert(label.clone()) {
                        continue;
                    }

                    let reset_time_str = bucket
                        .get("resetTime")
                        .or_else(|| bucket.get("reset_time"))
                        .and_then(Value::as_str);

                    let resets_at_epoch = reset_time_str.and_then(parse_reset_epoch);

                    // proto3 JSON omits a zero `remainingFraction`: a bucket
                    // with a reset time but no fraction is used up.
                    let remaining_fraction = bucket
                        .get("remainingFraction")
                        .or_else(|| bucket.get("remaining_fraction"))
                        .and_then(Value::as_f64)
                        .or_else(|| reset_time_str.map(|_| 0.0))
                        .map(|f| f.clamp(0.0, 1.0));

                    let used_percent =
                        remaining_fraction.map(|frac| ((1.0 - frac) * 100.0).clamp(0.0, 100.0));
                    let remaining = remaining_fraction
                        .map(|frac| (frac * 100.0).round() as i64)
                        .unwrap_or(0);

                    windows.push(QuotaWindow {
                        wtype,
                        label,
                        used_percent,
                        limit: 100,
                        remaining,
                        resets_at_epoch,
                        resets_at_str: None,
                        has_real_remaining: false,
                        is_synthetic: false,
                    });
                }
            }
        }
    }

    if windows.is_empty() {
        return ProviderResult::unavailable(id, "No quota data found in Antigravity response");
    }

    ProviderResult {
        provider: id,
        name: "Antigravity".to_string(),
        status: ProviderStatus::Available,
        error: None,
        plan,
        source: Some(FetchSource::Cli),
        source_label: Some(source_label),
        windows,
        credits: vec![],
        metrics: vec![],
        account: None,
        key: None,
        identity: None,
        fetched_at: chrono::Local::now(),
    }
}

fn parse_reset_epoch(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.timestamp())
        .ok()
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
                .map(|dt| dt.and_utc().timestamp())
                .ok()
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn parses_antigravity_quota_summary_fixture() {
        let fixture = include_str!("../../tests/fixtures/antigravity/quota-summary.json");
        let body: Value = serde_json::from_str(fixture).expect("valid JSON fixture");
        let result = parse_quota_summary(
            &body,
            Some("Antigravity".to_string()),
            "Language Server".to_string(),
        );

        assert_eq!(result.status, ProviderStatus::Available);
        assert_eq!(result.windows.len(), 4);

        let gemini_weekly = result
            .windows
            .iter()
            .find(|w| w.label == "Gemini weekly")
            .expect("Gemini weekly window");
        assert_eq!(gemini_weekly.wtype, WindowType::Weekly);
        assert_eq!(gemini_weekly.remaining, 99);
        assert!(gemini_weekly.used_percent.is_some());
        assert_eq!(gemini_weekly.resets_at_epoch, Some(1789194674));

        let gemini_5h = result
            .windows
            .iter()
            .find(|w| w.label == "Gemini 5-hour")
            .expect("Gemini 5-hour window");
        assert_eq!(gemini_5h.wtype, WindowType::FiveHours);
        assert_eq!(gemini_5h.remaining, 97);
        assert_eq!(gemini_5h.resets_at_epoch, Some(1788607874));

        let claude_5h = result
            .windows
            .iter()
            .find(|w| w.label == "Claude/GPT 5-hour")
            .expect("Claude/GPT 5-hour window");
        assert_eq!(claude_5h.wtype, WindowType::FiveHours);
        assert_eq!(claude_5h.remaining, 100);
    }

    #[test]
    fn bucket_without_fraction_but_with_reset_time_is_exhausted() {
        let body = serde_json::json!({"response": {"groups": [{
            "displayName": "Gemini Models",
            "buckets": [{
                "bucketId": "gemini-5h",
                "window": "5h",
                "resetTime": "2026-09-05T11:31:14Z"
            }]
        }]}});
        let result = parse_quota_summary(&body, None, "Language Server".to_string());
        assert_eq!(result.windows.len(), 1);
        assert_eq!(result.windows[0].used_percent, Some(100.0));
        assert_eq!(result.windows[0].remaining, 0);
    }
}
