use crate::engine::FetchOptions;
use crate::engine::accounts::AccountContext;
use crate::engine::snapshot::{
    FetchSource, ProviderId, ProviderResult, ProviderStatus, QuotaUnit, QuotaWindow, UsageMetric,
    WindowType,
};
use crate::utils::{find_home_file, network_error_message};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_BETA_HEADER: &str = "oauth-2025-04-20";
const CLAUDE_TOKEN_URL: &str = "https://console.anthropic.com/v1/oauth/token";
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_REFRESH_BUFFER_SECONDS: i64 = 120;

#[derive(Clone)]
struct ClaudeCredentials {
    access_token: String,
    expires_at_epoch: Option<i64>,
    scopes: Vec<String>,
    plan: Option<String>,
    source_label: String,
    refresh_token: Option<String>,
}

pub async fn fetch(options: &FetchOptions, account: &AccountContext) -> ProviderResult {
    let id = ProviderId::Claude;
    // Configured accounts may point at another credentials file
    // (`{"credentials_file": "~/other/.credentials.json"}`).
    let custom_path = account.setting_path(&["credentials_file", "auth_file"]);
    let source_label = if custom_path.is_some() {
        "configured credentials_file"
    } else {
        "~/.claude/.credentials.json"
    };
    let path = match custom_path.or_else(|| find_home_file(".claude/.credentials.json")) {
        Some(path) => path,
        None => {
            return auth_result(
                id,
                "No Claude Code credentials found. Run `claude` to sign in.",
                None,
                None,
            );
        }
    };
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(_) => {
            return auth_result(id, "Could not read Claude credentials file", None, None);
        }
    };
    let mut credentials = match parse_credentials(&content, source_label) {
        Ok(credentials) => credentials,
        Err(message) => return auth_result(id, message, None, None),
    };

    let client = reqwest::Client::new();
    let needs_refresh = credentials.expires_at_epoch.is_some_and(|expires| {
        expires <= chrono::Utc::now().timestamp() + CLAUDE_REFRESH_BUFFER_SECONDS
    });
    if needs_refresh {
        if let Some(refreshed) =
            refresh_claude_credentials(&client, &credentials, &path, &content, &options.timeout)
                .await
        {
            credentials = refreshed;
        }
    }

    if credentials
        .expires_at_epoch
        .is_some_and(|expires| expires <= chrono::Utc::now().timestamp())
    {
        return auth_result(
            id,
            "Claude OAuth token is expired. Run `claude` to refresh the login.",
            credentials.plan,
            Some(credentials.source_label),
        );
    }

    if !credentials.scopes.is_empty()
        && !credentials
            .scopes
            .iter()
            .any(|scope| scope == "user:profile")
    {
        return auth_result(
            id,
            "Claude OAuth token is missing the user:profile scope. Run `claude setup-token`.",
            credentials.plan,
            Some(credentials.source_label),
        );
    }

    let response = client
        .get(CLAUDE_USAGE_URL)
        .header(
            "Authorization",
            format!("Bearer {}", credentials.access_token),
        )
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("anthropic-beta", CLAUDE_BETA_HEADER)
        .header("User-Agent", "claude-code/2.1.0")
        .timeout(*options.timeout.as_ref())
        .send()
        .await;

    let response = match response {
        Ok(response) => response,
        Err(error) => return ProviderResult::network_error(id, network_error_message(&error)),
    };
    let status = response.status();
    let body_text = match response.text().await {
        Ok(body) => body,
        Err(error) => return ProviderResult::unavailable(id, network_error_message(&error)),
    };

    if status.as_u16() == 401 || status.as_u16() == 403 {
        let message = if status.as_u16() == 403 && body_text.contains("user:profile") {
            "Claude OAuth token does not meet the user:profile scope requirement. Run `claude setup-token`."
        } else {
            "Claude OAuth authentication failed. Run `claude` to re-authenticate."
        };
        return auth_result(
            id,
            message,
            credentials.plan,
            Some(credentials.source_label),
        );
    }
    if status.as_u16() == 429 {
        return unavailable_result(
            id,
            "Claude usage API is rate limited. Try again in a few minutes.",
            credentials.plan,
            credentials.source_label,
        );
    }
    if !status.is_success() {
        return unavailable_result(
            id,
            format!("Claude usage API returned HTTP {}", status.as_u16()),
            credentials.plan,
            credentials.source_label,
        );
    }

    let body: Value = match serde_json::from_str(&body_text) {
        Ok(body) => body,
        Err(_) => {
            return unavailable_result(
                id,
                "Claude usage API returned invalid JSON",
                credentials.plan,
                credentials.source_label,
            );
        }
    };

    parse_usage_response(&body, credentials.plan, credentials.source_label)
}

fn parse_credentials(content: &str, source_label: &str) -> Result<ClaudeCredentials, String> {
    let root: Value = serde_json::from_str(content)
        .map_err(|_| "Invalid ~/.claude/.credentials.json".to_string())?;
    let oauth = root
        .get("claudeAiOauth")
        .or_else(|| root.get("claude_ai_oauth"))
        .ok_or_else(|| {
            "Claude Code OAuth credentials are missing. Run `claude` to sign in.".to_string()
        })?;
    let access_token = first_string(oauth, &["accessToken", "access_token"]).ok_or_else(|| {
        "Claude OAuth access token is missing. Run `claude` to sign in.".to_string()
    })?;
    let expires_at_epoch = first_number(oauth, &["expiresAt", "expires_at"]).map(|value| {
        let epoch = value.round() as i64;
        if epoch > 10_000_000_000 {
            epoch / 1000
        } else {
            epoch
        }
    });
    let scopes = oauth
        .get("scopes")
        .and_then(Value::as_array)
        .map(|scopes| {
            scopes
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let subscription_type = first_string(oauth, &["subscriptionType", "subscription_type"]);
    let rate_limit_tier = first_string(oauth, &["rateLimitTier", "rate_limit_tier"]);
    let refresh_token = first_string(oauth, &["refreshToken", "refresh_token"]);

    Ok(ClaudeCredentials {
        access_token,
        expires_at_epoch,
        scopes,
        plan: claude_plan(subscription_type.as_deref(), rate_limit_tier.as_deref()),
        source_label: source_label.to_string(),
        refresh_token,
    })
}

async fn refresh_claude_credentials(
    client: &reqwest::Client,
    credentials: &ClaudeCredentials,
    path: &Path,
    original_content: &str,
    timeout: &std::time::Duration,
) -> Option<ClaudeCredentials> {
    let refresh_token = credentials.refresh_token.as_deref()?;

    let response = client
        .post(CLAUDE_TOKEN_URL)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": CLAUDE_CLIENT_ID,
        }))
        .timeout(*timeout)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response
        .text()
        .await
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())?;
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)?
        .to_string();
    let new_refresh_token = first_string(&body, &["refresh_token"]);
    let expires_in = first_number(&body, &["expires_in"]).unwrap_or(3600.0);
    let expires_at_epoch = chrono::Utc::now().timestamp() + expires_in.round() as i64;

    if let Ok(current) = std::fs::read_to_string(path) {
        if current != original_content {
            return parse_credentials(&current, &credentials.source_label).ok();
        }
    }

    let mut root: Value = serde_json::from_str(original_content).ok()?;
    let key = if root.get("claudeAiOauth").is_some() {
        "claudeAiOauth"
    } else {
        "claude_ai_oauth"
    };
    let oauth = root.get_mut(key)?.as_object_mut()?;
    oauth.insert(
        "accessToken".to_string(),
        Value::String(access_token.clone()),
    );
    oauth.insert(
        "expiresAt".to_string(),
        Value::from(expires_at_epoch * 1000),
    );
    if let Some(new_refresh_token) = new_refresh_token.clone() {
        oauth.insert("refreshToken".to_string(), Value::String(new_refresh_token));
    }

    write_private_json(path, &root).ok()?;

    Some(ClaudeCredentials {
        access_token,
        expires_at_epoch: Some(expires_at_epoch),
        scopes: credentials.scopes.clone(),
        plan: credentials.plan.clone(),
        source_label: credentials.source_label.clone(),
        refresh_token: new_refresh_token.or_else(|| credentials.refresh_token.clone()),
    })
}

fn write_private_json(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Claude credentials file has no parent directory".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create Claude credentials directory: {}", error))?;
    let temporary = parent.join(format!(
        ".credentials.json.remaining-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| format!("Could not stage Claude credentials file: {}", error))?;
        let bytes = serde_json::to_vec_pretty(value)
            .map_err(|error| format!("Could not encode Claude credentials file: {}", error))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| format!("Could not write Claude credentials file: {}", error))?;
        std::fs::rename(&temporary, path)
            .map_err(|error| format!("Could not replace Claude credentials file: {}", error))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

fn parse_usage_response(
    body: &Value,
    plan: Option<String>,
    source_label: String,
) -> ProviderResult {
    let id = ProviderId::Claude;
    let mut windows = Vec::new();
    let mut labels = HashSet::new();

    push_window(
        &mut windows,
        &mut labels,
        body.get("five_hour"),
        "5h",
        WindowType::FiveHours,
    );
    push_window(
        &mut windows,
        &mut labels,
        body.get("seven_day"),
        "Weekly",
        WindowType::Weekly,
    );
    for (key, label) in [
        ("seven_day_sonnet", "Weekly (Sonnet)"),
        ("seven_day_opus", "Weekly (Opus)"),
        ("seven_day_oauth_apps", "Weekly (OAuth apps)"),
    ] {
        push_window(
            &mut windows,
            &mut labels,
            body.get(key),
            label,
            WindowType::Weekly,
        );
    }

    let routines = [
        "seven_day_routines",
        "seven_day_claude_routines",
        "claude_routines",
        "routines",
        "routine",
        "seven_day_cowork",
        "cowork",
    ]
    .iter()
    .find_map(|key| body.get(*key).filter(|value| !value.is_null()));
    push_window(
        &mut windows,
        &mut labels,
        routines,
        "Weekly (Routines)",
        WindowType::Weekly,
    );

    append_scoped_weekly_windows(body, &mut windows, &mut labels);
    let metrics = extra_usage_metrics(body, &source_label);

    if windows.is_empty() && metrics.is_empty() {
        return unavailable_result(
            id,
            "No quota data found in Claude usage response",
            plan,
            source_label,
        );
    }

    ProviderResult {
        provider: id,
        name: "Claude".to_string(),
        status: ProviderStatus::Available,
        error: None,
        plan,
        source: Some(FetchSource::OAuthApi),
        source_label: Some(source_label),
        windows,
        credits: vec![],
        metrics,
        account: None,
        fetched_at: chrono::Local::now(),
    }
}

fn push_window(
    windows: &mut Vec<QuotaWindow>,
    labels: &mut HashSet<String>,
    value: Option<&Value>,
    label: &str,
    wtype: WindowType,
) {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return;
    };
    let Some(used_percent) = first_number(value, &["utilization", "percent"])
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(0.0, 100.0))
    else {
        return;
    };
    if !labels.insert(label.to_string()) {
        return;
    }
    windows.push(QuotaWindow {
        wtype,
        label: label.to_string(),
        used_percent: Some(used_percent),
        limit: 100,
        remaining: (100.0 - used_percent).round() as i64,
        resets_at_epoch: first_string(value, &["resets_at", "resetsAt"])
            .as_deref()
            .and_then(parse_reset_epoch),
        resets_at_str: None,
        has_real_remaining: false,
        is_synthetic: false,
    });
}

fn append_scoped_weekly_windows(
    body: &Value,
    windows: &mut Vec<QuotaWindow>,
    labels: &mut HashSet<String>,
) {
    let Some(limits) = body.get("limits").and_then(Value::as_array) else {
        return;
    };
    for limit in limits {
        let kind = first_string(limit, &["kind"]).unwrap_or_default();
        let group = first_string(limit, &["group"]).unwrap_or_default();
        if !kind.to_ascii_lowercase().contains("weekly") && !group.eq_ignore_ascii_case("weekly") {
            continue;
        }
        let model = limit
            .get("scope")
            .and_then(|scope| scope.get("model"))
            .and_then(|model| first_string(model, &["display_name", "displayName", "id"]));
        let Some(model) = model.filter(|model| !model.trim().is_empty()) else {
            continue;
        };
        let label = format!("Weekly ({})", model.trim());
        push_window(windows, labels, Some(limit), &label, WindowType::Weekly);
    }
}

fn extra_usage_metrics(body: &Value, source_label: &str) -> Vec<UsageMetric> {
    let Some(extra) = body.get("extra_usage").filter(|value| !value.is_null()) else {
        return vec![];
    };
    if extra.get("is_enabled").and_then(Value::as_bool) == Some(false) {
        return vec![];
    }

    let mut metrics = Vec::new();
    if let Some(value) = first_number(extra, &["used_credits", "usedCredits"]) {
        metrics.push(UsageMetric {
            label: "Extra usage spent".to_string(),
            value: value / 100.0,
            unit: QuotaUnit::Usd,
            period: Some("Monthly".to_string()),
            source_label: Some(source_label.to_string()),
        });
    }
    if let Some(value) = first_number(extra, &["monthly_limit", "monthlyLimit"]) {
        metrics.push(UsageMetric {
            label: "Extra usage limit".to_string(),
            value: value / 100.0,
            unit: QuotaUnit::Usd,
            period: Some("Monthly".to_string()),
            source_label: Some(source_label.to_string()),
        });
    }
    metrics
}

fn parse_reset_epoch(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value.trim())
        .ok()
        .map(|date| date.timestamp())
}

fn claude_plan(subscription_type: Option<&str>, rate_limit_tier: Option<&str>) -> Option<String> {
    let combined = [subscription_type, rate_limit_tier]
        .into_iter()
        .flatten()
        .map(|value| value.trim().to_ascii_lowercase())
        .collect::<Vec<_>>();
    for (needle, label) in [
        ("max", "Claude Max"),
        ("pro", "Claude Pro"),
        ("team", "Claude Team"),
        ("enterprise", "Claude Enterprise"),
        ("ultra", "Claude Ultra"),
    ] {
        if combined.iter().any(|value| value.contains(needle)) {
            if needle == "max" {
                if let Some(multiplier) = rate_limit_tier.and_then(max_multiplier) {
                    return Some(format!("{label} {multiplier}"));
                }
            }
            return Some(label.to_string());
        }
    }
    None
}

fn max_multiplier(value: &str) -> Option<&str> {
    value
        .split(|character: char| !character.is_ascii_alphanumeric())
        .find(|part| {
            part.len() > 1
                && part.ends_with('x')
                && part[..part.len() - 1]
                    .chars()
                    .all(|character| character.is_ascii_digit())
        })
}

fn first_string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    })
}

fn first_number(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        let value = value.get(*key)?;
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
    })
}

fn auth_result(
    id: ProviderId,
    message: impl Into<String>,
    plan: Option<String>,
    source_label: Option<String>,
) -> ProviderResult {
    ProviderResult {
        provider: id,
        name: "Claude".to_string(),
        status: ProviderStatus::AuthRequired,
        error: Some(message.into()),
        plan,
        source: Some(FetchSource::OAuthApi),
        source_label,
        windows: vec![],
        credits: vec![],
        metrics: vec![],
        account: None,
        fetched_at: chrono::Local::now(),
    }
}

fn unavailable_result(
    id: ProviderId,
    message: impl Into<String>,
    plan: Option<String>,
    source_label: String,
) -> ProviderResult {
    ProviderResult {
        provider: id,
        name: "Claude".to_string(),
        status: ProviderStatus::Unavailable,
        error: Some(message.into()),
        plan,
        source: Some(FetchSource::OAuthApi),
        source_label: Some(source_label),
        windows: vec![],
        credits: vec![],
        metrics: vec![],
        account: None,
        fetched_at: chrono::Local::now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_code_credentials_without_exposing_secret_fields() {
        let content = r#"{
            "claudeAiOauth": {
                "accessToken": "test-access-token",
                "refreshToken": "test-refresh-token",
                "expiresAt": 4102444800000,
                "scopes": ["user:profile"],
                "rateLimitTier": "default_raven",
                "subscriptionType": "team"
            }
        }"#;

        let credentials = parse_credentials(content, "test").unwrap();

        assert_eq!(credentials.access_token, "test-access-token");
        assert_eq!(credentials.expires_at_epoch, Some(4_102_444_800));
        assert_eq!(credentials.scopes, vec!["user:profile"]);
        assert_eq!(credentials.plan.as_deref(), Some("Claude Team"));
        assert_eq!(credentials.source_label, "test");
    }

    #[test]
    fn parses_usage_windows_scoped_limits_and_extra_usage() {
        let body: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/claude/oauth-usage.json"))
                .unwrap();

        let result =
            parse_usage_response(&body, Some("Claude Team".to_string()), "test".to_string());

        assert_eq!(result.status, ProviderStatus::Available);
        assert_eq!(result.plan.as_deref(), Some("Claude Team"));
        assert_eq!(result.windows.len(), 5);
        assert_eq!(result.windows[0].wtype, WindowType::FiveHours);
        assert_eq!(result.windows[0].used_percent, Some(12.5));
        assert_eq!(result.windows[1].wtype, WindowType::Weekly);
        assert!(
            result
                .windows
                .iter()
                .any(|window| window.label == "Weekly (Fable 5)")
        );
        assert_eq!(result.metrics.len(), 2);
        assert_eq!(result.metrics[0].value, 3.25);
        assert_eq!(result.metrics[1].value, 20.5);
    }

    #[test]
    fn weekly_only_response_does_not_create_a_five_hour_window() {
        let body = serde_json::json!({
            "five_hour": null,
            "seven_day": {
                "utilization": 30,
                "resets_at": "2026-07-20T00:00:00Z"
            }
        });

        let result = parse_usage_response(&body, None, "test".to_string());

        assert_eq!(result.windows.len(), 1);
        assert_eq!(result.windows[0].wtype, WindowType::Weekly);
        assert_eq!(result.windows[0].label, "Weekly");
    }

    #[test]
    fn maps_subscription_type_before_rate_limit_tier() {
        assert_eq!(
            claude_plan(Some("team"), Some("default_raven")).as_deref(),
            Some("Claude Team")
        );
        assert_eq!(
            claude_plan(None, Some("default_claude_max_20x")).as_deref(),
            Some("Claude Max 20x")
        );
    }

    #[test]
    fn clamps_invalid_percentages() {
        let body = serde_json::json!({
            "five_hour": { "utilization": 140 },
            "seven_day": { "utilization": -3 }
        });

        let result = parse_usage_response(&body, None, "test".to_string());

        assert_eq!(result.windows[0].used_percent, Some(100.0));
        assert_eq!(result.windows[1].used_percent, Some(0.0));
    }
}
