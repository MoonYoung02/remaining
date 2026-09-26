use crate::engine::FetchOptions;
use crate::engine::accounts::AccountContext;
use crate::engine::snapshot::{
    CreditBalance, FetchSource, ProviderId, ProviderResult, ProviderStatus, QuotaUnit, QuotaWindow,
    UsageMetric, WindowType,
};
use crate::utils::{network_error_message, read_home_file};
use serde_json::Value;

const DEFAULT_API_SERVER_URL: &str = "https://server.codeium.com";
const USER_STATUS_PATH: &str = "/exa.seat_management_pb.SeatManagementService/GetUserStatus";
// The Connect service requires client-identifying metadata; the Devin CLI
// identifies itself as the "devin" extension inside the "devin-cli" IDE.
const DEVIN_IDE_NAME: &str = "devin-cli";
const DEVIN_EXTENSION_NAME: &str = "devin";
const DEVIN_CLIENT_VERSION: &str = "3000.11.3";

struct DevinCredentials {
    token: String,
    api_server_url: String,
    source_label: String,
    org_id: Option<String>,
}

pub async fn fetch(options: &FetchOptions, account: &AccountContext) -> ProviderResult {
    let id = ProviderId::Devin;

    let credentials = match resolve_credentials(account) {
        Some(credentials) => credentials,
        None => {
            return auth_result(
                id,
                "No Devin credentials found. Run `devin auth login`, set DEVIN_API_TOKEN, or configure an account token",
                None,
            );
        }
    };

    let url = format!(
        "{}{}",
        credentials.api_server_url.trim_end_matches('/'),
        USER_STATUS_PATH
    );
    // The service requires client-identifying metadata; `org_id` scopes the
    // response to a team when the account configures one. `cli_version` can
    // override the reported Devin CLI version if the service starts gating on it.
    let client_version = account
        .setting_str(&["cli_version", "cliVersion"])
        .unwrap_or_else(|| DEVIN_CLIENT_VERSION.to_string());
    let mut metadata = serde_json::json!({
        "api_key": credentials.token,
        "ide_name": DEVIN_IDE_NAME,
        "ide_version": client_version,
        "extension_name": DEVIN_EXTENSION_NAME,
        "extension_version": client_version,
    });
    if let Some(org_id) = credentials.org_id.as_deref() {
        metadata["org_id"] = serde_json::Value::String(org_id.to_string());
    }

    let client = reqwest::Client::new();
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", credentials.token))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("User-Agent", "remaining")
        .json(&serde_json::json!({ "metadata": metadata }))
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
        return auth_result(
            id,
            "Devin session token was rejected. Run `devin auth login` again.",
            Some(credentials.source_label),
        );
    }

    let body: Value = match serde_json::from_str(&body_text) {
        Ok(body) => body,
        Err(_) if !status.is_success() => {
            return ProviderResult::unavailable(
                id,
                format!("Devin usage API returned HTTP {}", status.as_u16()),
            );
        }
        Err(_) => {
            return ProviderResult::unavailable(id, "Devin usage API returned invalid JSON");
        }
    };

    // Connect-RPC errors arrive as {"code": "...", "message": "..."} objects.
    if let Some(code) = body.get("code").and_then(Value::as_str) {
        let detail = body
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty());
        let message = match detail {
            Some(detail) => format!("Devin usage API error: {code} ({detail})"),
            None => format!("Devin usage API error: {code}"),
        };
        if code == "unauthenticated" || code == "permission_denied" {
            return auth_result(id, message, Some(credentials.source_label));
        }
        return ProviderResult::unavailable(id, message);
    }

    if !status.is_success() {
        return ProviderResult::unavailable(
            id,
            format!("Devin usage API returned HTTP {}", status.as_u16()),
        );
    }

    parse_user_status(&body, &credentials)
}

/// Credential priority:
/// 1. account `token`/`api_key` or `token_env`/`api_key_env` settings
/// 2. `windsurf_api_key` in the account's `credentials_file` (explicit)
/// 3. `DEVIN_API_TOKEN`, `DEVIN_SESSION_TOKEN`, or `DEVIN_API_KEY`
/// 4. `windsurf_api_key` in `~/.local/share/devin/credentials.toml`
fn resolve_credentials(account: &AccountContext) -> Option<DevinCredentials> {
    let config_org_id = read_config_org_id(account);

    if let Some(token) = account
        .setting_str(&["token", "api_key", "apiKey", "session_token"])
        .or_else(|| account.setting_env(&["token_env", "api_key_env", "apiKeyEnv"]))
    {
        return Some(DevinCredentials {
            token,
            api_server_url: resolve_server_url(account, None),
            source_label: "configured token".to_string(),
            org_id: account
                .setting_str(&["org_id", "orgId"])
                .or_else(|| config_org_id.clone()),
        });
    }

    // An explicit credentials_file outranks the shared environment token so
    // named accounts can hold distinct sessions.
    if account
        .setting(&["credentials_file", "auth_file"])
        .is_some()
    {
        if let Some(credentials) = resolve_credentials_file(account, config_org_id.clone()) {
            return Some(credentials);
        }
    }

    if let Some(token) = read_env_trim(&["DEVIN_API_TOKEN", "DEVIN_SESSION_TOKEN", "DEVIN_API_KEY"])
    {
        return Some(DevinCredentials {
            token,
            api_server_url: resolve_server_url(account, None),
            source_label: "DEVIN_API_TOKEN".to_string(),
            org_id: account
                .setting_str(&["org_id", "orgId"])
                .or_else(|| config_org_id.clone()),
        });
    }

    resolve_credentials_file(account, config_org_id)
}

fn resolve_credentials_file(
    account: &AccountContext,
    config_org_id: Option<String>,
) -> Option<DevinCredentials> {
    let credentials_path = match account.setting_path(&["credentials_file", "auth_file"]) {
        Some(path) => Some(path),
        None => crate::utils::find_home_file(".local/share/devin/credentials.toml"),
    };
    let content = credentials_path.and_then(|path| std::fs::read_to_string(path).ok())?;
    let table = parse_simple_toml(&content);
    let token = table
        .get("windsurf_api_key")
        .or_else(|| table.get("api_key"))
        .cloned()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())?;
    let api_server_url = resolve_server_url(account, table.get("api_server_url").cloned());
    let source_label = if account
        .setting(&["credentials_file", "auth_file"])
        .is_some()
    {
        "configured credentials_file"
    } else {
        "~/.local/share/devin/credentials.toml"
    };

    Some(DevinCredentials {
        token,
        api_server_url,
        source_label: source_label.to_string(),
        org_id: account.setting_str(&["org_id", "orgId"]).or(config_org_id),
    })
}

fn resolve_server_url(account: &AccountContext, file_url: Option<String>) -> String {
    account
        .setting_str(&["api_server_url", "apiServerUrl"])
        .or_else(|| read_env_trim(&["DEVIN_API_SERVER_URL"]))
        .or(file_url)
        .unwrap_or_else(|| DEFAULT_API_SERVER_URL.to_string())
}

/// Org id from the account settings or the Devin CLI config
/// (`~/.config/devin/config.json` → `devin.org_id`).
fn read_config_org_id(account: &AccountContext) -> Option<String> {
    let content = match account.setting_path(&["config_file", "configFile"]) {
        Some(path) => std::fs::read_to_string(path).ok(),
        None => read_home_file(".config/devin/config.json"),
    }?;
    let config: Value = serde_json::from_str(&content).ok()?;
    config
        .get("devin")
        .and_then(|devin| devin.get("org_id").or_else(|| devin.get("orgId")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|org| !org.is_empty())
        .map(str::to_string)
}

/// The credentials file is a flat `key = "value"` TOML; parse it without a
/// TOML dependency. Sections and comments are ignored.
fn parse_simple_toml(content: &str) -> std::collections::HashMap<String, String> {
    let mut table = std::collections::HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = raw_value
            .split('#')
            .next()
            .unwrap_or(raw_value)
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        table.insert(key.to_string(), value);
    }
    table
}

fn parse_user_status(body: &Value, credentials: &DevinCredentials) -> ProviderResult {
    let id = ProviderId::Devin;
    let user_status = body.get("userStatus").unwrap_or(body);
    let plan_status = user_status
        .get("planStatus")
        .or_else(|| user_status.get("plan_status"));

    let Some(plan_status) = plan_status.filter(|value| !value.is_null()) else {
        return ProviderResult::unavailable(id, "No plan status in Devin usage response");
    };

    let plan_info = plan_status
        .get("planInfo")
        .or_else(|| plan_status.get("plan_info"));
    let plan_name = plan_info
        .and_then(|info| first_string(info, &["planName", "plan_name"]))
        .unwrap_or_else(|| "Devin".to_string());
    let plan = Some(devin_plan_label(&plan_name));

    let mut windows = Vec::new();

    // Self-serve Devin plans enforce daily and weekly quota percentages.
    let hide_weekly = plan_info
        .and_then(|info| {
            info.get("hideWeeklyQuota")
                .or_else(|| info.get("hide_weekly_quota"))
        })
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(window) = quota_window(
        plan_status,
        &[
            "dailyQuotaRemainingPercent",
            "daily_quota_remaining_percent",
        ],
        &["dailyQuotaResetAtUnix", "daily_quota_reset_at_unix"],
        "Daily",
        WindowType::Daily,
    ) {
        windows.push(window);
    }
    if !hide_weekly {
        if let Some(window) = quota_window(
            plan_status,
            &[
                "weeklyQuotaRemainingPercent",
                "weekly_quota_remaining_percent",
            ],
            &["weeklyQuotaResetAtUnix", "weekly_quota_reset_at_unix"],
            "Weekly",
            WindowType::Weekly,
        ) {
            windows.push(window);
        }
    }

    let credits = plan_credits(plan_status, plan_info);
    let metrics = plan_metrics(plan_status);

    if windows.is_empty() && credits.is_empty() && metrics.is_empty() {
        return ProviderResult::unavailable(id, "No quota data found in Devin usage response");
    }

    ProviderResult {
        provider: id,
        name: "Devin".to_string(),
        status: ProviderStatus::Available,
        error: None,
        plan,
        source: Some(FetchSource::OAuthApi),
        source_label: Some(credentials.source_label.clone()),
        windows,
        credits,
        metrics,
        account: None,
        key: None,
        identity: None,
        fetched_at: chrono::Local::now(),
    }
}

/// Devin reports quota as a *remaining* percentage; invert it for used%.
///
/// The response is proto3 JSON, which omits fields at their zero value: an
/// exhausted window arrives as a reset time without a percentage. A window
/// whose reset time is present therefore counts as 0% remaining.
fn quota_window(
    plan_status: &Value,
    remaining_keys: &[&str],
    reset_keys: &[&str],
    label: &str,
    wtype: WindowType,
) -> Option<QuotaWindow> {
    let resets_at_epoch = first_epoch(plan_status, reset_keys);
    let remaining_percent =
        first_number(plan_status, remaining_keys).or_else(|| resets_at_epoch.map(|_| 0.0))?;
    let used_percent = (100.0 - remaining_percent).clamp(0.0, 100.0);
    Some(QuotaWindow {
        wtype,
        label: label.to_string(),
        used_percent: Some(used_percent),
        limit: 100,
        remaining: remaining_percent.clamp(0.0, 100.0).round() as i64,
        resets_at_epoch,
        resets_at_str: None,
        has_real_remaining: false,
        is_synthetic: false,
    })
}

/// Credit balances when the plan meters them; `-1` marks unlimited pools.
fn plan_credits(plan_status: &Value, plan_info: Option<&Value>) -> Vec<CreditBalance> {
    let mut credits = Vec::new();
    let mut push = |label: &str, remaining: Option<i64>, total: Option<i64>| {
        // `-1` is the server's "unlimited" marker, not a real balance.
        let remaining = remaining.filter(|value| *value >= 0);
        let total = total.filter(|value| *value >= 0);
        if remaining.is_some() || total.is_some() {
            credits.push(CreditBalance {
                label: label.to_string(),
                remaining,
                total,
                unit: QuotaUnit::Credits,
                expires_at_epoch: None,
                source_label: Some("GetUserStatus".to_string()),
            });
        }
    };

    push(
        "Prompt credits",
        first_i64(
            plan_status,
            &["availablePromptCredits", "available_prompt_credits"],
        ),
        plan_info
            .and_then(|info| first_i64(info, &["monthlyPromptCredits", "monthly_prompt_credits"])),
    );
    push(
        "Flow credits",
        first_i64(
            plan_status,
            &["availableFlowCredits", "available_flow_credits"],
        ),
        plan_info.and_then(|info| first_i64(info, &["monthlyFlowCredits", "monthly_flow_credits"])),
    );
    push(
        "Flex credits",
        first_i64(
            plan_status,
            &["availableFlexCredits", "available_flex_credits"],
        ),
        plan_info.and_then(|info| {
            first_i64(
                info,
                &[
                    "monthlyFlexCreditPurchaseAmount",
                    "monthly_flex_credit_purchase_amount",
                ],
            )
        }),
    );
    credits
}

fn plan_metrics(plan_status: &Value) -> Vec<UsageMetric> {
    let mut metrics = Vec::new();
    if let Some(micros) = first_i64(
        plan_status,
        &["overageBalanceMicros", "overage_balance_micros"],
    ) {
        metrics.push(UsageMetric {
            label: "Extra usage balance".to_string(),
            value: micros as f64 / 1_000_000.0,
            unit: QuotaUnit::Usd,
            period: None,
            source_label: Some("GetUserStatus".to_string()),
        });
    }
    metrics
}

fn devin_plan_label(plan_name: &str) -> String {
    let trimmed = plan_name.trim();
    if trimmed.is_empty() {
        return "Devin".to_string();
    }
    if trimmed.to_ascii_lowercase().contains("devin") {
        trimmed.to_string()
    } else {
        format!("Devin {}", trimmed)
    }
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
            .or_else(|| value.as_i64().map(|v| v as f64))
            .or_else(|| value.as_u64().map(|v| v as f64))
            .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
            .filter(|number| number.is_finite())
    })
}

fn first_i64(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| {
        let value = value.get(*key)?;
        value
            .as_i64()
            .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
            .or_else(|| value.as_f64().map(|v| v.round() as i64))
            .or_else(|| value.as_str()?.trim().parse::<i64>().ok())
    })
}

fn first_epoch(value: &Value, keys: &[&str]) -> Option<i64> {
    first_i64(value, keys).map(|epoch| {
        if epoch > 10_000_000_000 {
            epoch / 1000
        } else {
            epoch
        }
    })
}

fn read_env_trim(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn auth_result(
    id: ProviderId,
    message: impl Into<String>,
    source_label: Option<String>,
) -> ProviderResult {
    ProviderResult {
        provider: id,
        name: "Devin".to_string(),
        status: ProviderStatus::AuthRequired,
        error: Some(message.into()),
        plan: None,
        source: Some(FetchSource::OAuthApi),
        source_label,
        windows: vec![],
        credits: vec![],
        metrics: vec![],
        account: None,
        key: None,
        identity: None,
        fetched_at: chrono::Local::now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> DevinCredentials {
        DevinCredentials {
            token: "token".to_string(),
            api_server_url: DEFAULT_API_SERVER_URL.to_string(),
            source_label: "test".to_string(),
            org_id: None,
        }
    }

    #[test]
    fn parses_daily_and_weekly_quota_windows() {
        let body: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/devin/user-status.json"))
                .unwrap();

        let result = parse_user_status(&body, &credentials());

        assert_eq!(result.status, ProviderStatus::Available);
        assert_eq!(result.plan.as_deref(), Some("Devin Pro"));
        assert_eq!(result.windows.len(), 2);
        let daily = &result.windows[0];
        assert_eq!(daily.wtype, WindowType::Daily);
        assert_eq!(daily.used_percent, Some(18.0));
        assert_eq!(daily.remaining, 82);
        assert_eq!(daily.resets_at_epoch, Some(1_790_236_800));
        let weekly = &result.windows[1];
        assert_eq!(weekly.wtype, WindowType::Weekly);
        assert_eq!(weekly.used_percent, Some(41.0));
    }

    #[test]
    fn omitted_percentage_with_a_reset_time_is_an_exhausted_window() {
        // Live response while running on overage: weekly quota used up, so
        // proto3 JSON drops `weeklyQuotaRemainingPercent` (= 0).
        let body = serde_json::json!({"userStatus": {"planStatus": {
            "planInfo": {"planName": "Pro"},
            "dailyQuotaRemainingPercent": 96,
            "overageBalanceMicros": "6552422",
            "dailyQuotaResetAtUnix": "1790496000",
            "weeklyQuotaResetAtUnix": "1790496000"
        }}});
        let result = parse_user_status(&body, &credentials());
        assert_eq!(result.windows.len(), 2);
        let weekly = &result.windows[1];
        assert_eq!(weekly.wtype, WindowType::Weekly);
        assert_eq!(weekly.used_percent, Some(100.0));
        assert_eq!(weekly.remaining, 0);
        assert_eq!(weekly.resets_at_epoch, Some(1_790_496_000));
    }

    #[test]
    fn window_without_percentage_or_reset_time_is_not_reported() {
        let body = serde_json::json!({"planStatus": {
            "dailyQuotaRemainingPercent": 50,
            "dailyQuotaResetAtUnix": "1790496000"
        }});
        let result = parse_user_status(&body, &credentials());
        assert_eq!(result.windows.len(), 1);
        assert_eq!(result.windows[0].wtype, WindowType::Daily);
    }

    #[test]
    fn skips_unlimited_credit_pools_and_reports_overage() {
        let body: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/devin/user-status.json"))
                .unwrap();

        let result = parse_user_status(&body, &credentials());

        // availablePromptCredits is -1 (unlimited) and must not appear.
        assert!(result.credits.is_empty());
        let overage = result
            .metrics
            .iter()
            .find(|metric| metric.label == "Extra usage balance")
            .unwrap();
        assert_eq!(overage.value, 10.0);
        assert_eq!(overage.unit.as_str(), "usd");
    }

    #[test]
    fn parses_flat_credentials_toml() {
        let content = "windsurf_api_key = \"devin-session-token$abc\"\napi_server_url = \"https://server.codeium.com\"\n# comment\n";
        let table = parse_simple_toml(content);
        assert_eq!(
            table.get("windsurf_api_key").map(String::as_str),
            Some("devin-session-token$abc")
        );
        assert_eq!(
            table.get("api_server_url").map(String::as_str),
            Some("https://server.codeium.com")
        );
    }

    #[test]
    fn expand_home_resolves_tilde_paths() {
        let path = crate::engine::accounts::expand_home("~/devin/credentials.toml");
        assert!(path.ends_with("devin/credentials.toml"));
        assert!(path.is_absolute());
    }
}
