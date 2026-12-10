use crate::engine::FetchOptions;
use crate::engine::accounts::{self, AccountContext};
use crate::engine::snapshot::{
    AccountIdentity, CreditBalance, FetchSource, ProviderId, ProviderResult, ProviderStatus,
    QuotaUnit, QuotaWindow, UsageMetric, WindowType,
};
use crate::utils::network_error_message;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

// `cedar_ember=1` asks for the limit-reset grants block. The server only fills
// it for requests that identify as the Claude Code CLI; any other User-Agent
// gets `eligible: false, ineligible_reason: "surface"`.
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1";
const CLAUDE_USAGE_USER_AGENT: &str = "claude-cli/2.1.322 (external, cli)";
const CLAUDE_BETA_HEADER: &str = "oauth-2025-04-20";
const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_REFRESH_BUFFER_SECONDS: i64 = 120;
/// A refresh lock older than this is left over from a crashed process.
const REFRESH_LOCK_STALE_SECONDS: u64 = 60;
const REFRESH_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone)]
struct ClaudeCredentials {
    access_token: String,
    expires_at_epoch: Option<i64>,
    scopes: Vec<String>,
    plan: Option<String>,
    source_label: String,
    refresh_token: Option<String>,
    refresh_expires_at_epoch: Option<i64>,
}

/// Where one account's Claude Code login lives and who may refresh it.
#[derive(Debug, Clone)]
pub struct CredentialSource {
    pub credentials: PathBuf,
    /// Claude Code's `.claude.json` beside the login, which names the account.
    pub metadata: Option<PathBuf>,
    pub label: String,
    /// Only a login that `remaining` owns is refreshed here. Claude Code's own
    /// login (`~/.claude`) is read-only: rotating its refresh token under a
    /// running `claude` session could sign that session out.
    pub owned: bool,
    pub account_name: Option<String>,
}

impl CredentialSource {
    pub fn resolve(account: &AccountContext) -> Self {
        let id = ProviderId::Claude;
        let explicit_refresh = account
            .setting(&["refresh"])
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(dir) = account.setting_path(&["config_dir", "claude_config_dir"]) {
            return Self {
                credentials: dir.join(".credentials.json"),
                metadata: Some(metadata_for_dir(&dir)),
                label: accounts::collapse_home(&dir),
                owned: explicit_refresh || accounts::is_managed_path(id, &dir),
                account_name: account.name.clone(),
            };
        }
        if let Some(file) = account.setting_path(&["credentials_file", "auth_file"]) {
            return Self {
                metadata: file.parent().map(metadata_for_dir),
                label: accounts::collapse_home(&file),
                owned: explicit_refresh || accounts::is_managed_path(id, &file),
                credentials: file,
                account_name: account.name.clone(),
            };
        }
        Self::ambient(account.name.clone(), explicit_refresh)
    }

    /// Claude Code's current login: `$CLAUDE_CONFIG_DIR` or `~/.claude`.
    ///
    /// A `CLAUDE_CONFIG_DIR` inside `remaining`'s account dirs comes from a
    /// session started for a named account, which is checked on its own; the
    /// default login then stays `~/.claude` instead of turning into a twin of
    /// that account and dropping `~/.claude` from the results.
    fn ambient(account_name: Option<String>, explicit_refresh: bool) -> Self {
        let home = crate::utils::home_dir().unwrap_or_default();
        match ambient_config_dir(std::env::var_os("CLAUDE_CONFIG_DIR")) {
            Some(dir) => Self {
                credentials: dir.join(".credentials.json"),
                metadata: Some(dir.join(".claude.json")),
                label: accounts::collapse_home(&dir),
                owned: explicit_refresh,
                account_name,
            },
            None => Self {
                credentials: home.join(".claude/.credentials.json"),
                metadata: Some(home.join(".claude.json")),
                label: "~/.claude/.credentials.json".to_string(),
                owned: explicit_refresh,
                account_name,
            },
        }
    }

    fn relogin_hint(&self) -> String {
        match (&self.account_name, self.owned) {
            (Some(name), true) => format!("Run `remaining account login claude {}`.", name),
            _ => "Run `claude` to sign in again.".to_string(),
        }
    }
}

/// The `CLAUDE_CONFIG_DIR` that names Claude Code's default login, or `None`
/// for `~/.claude`. See [`CredentialSource::ambient`].
fn ambient_config_dir(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .filter(|dir| !accounts::is_managed_path(ProviderId::Claude, dir))
}

/// `.claude.json` for a config dir. Claude Code keeps it inside the dir when
/// `CLAUDE_CONFIG_DIR` is set, but beside it (`~/.claude.json`) for the
/// default `~/.claude`.
fn metadata_for_dir(dir: &Path) -> PathBuf {
    let inside = dir.join(".claude.json");
    if inside.exists() {
        return inside;
    }
    match (dir.parent(), dir.file_name()) {
        (Some(parent), Some(name)) if name == ".claude" => parent.join(".claude.json"),
        _ => inside,
    }
}

/// Snapshot of one login for `remaining account list`.
pub struct LoginStatus {
    pub identity: Option<AccountIdentity>,
    pub plan: Option<String>,
    pub access_expires_at: Option<i64>,
    pub refresh_expires_at: Option<i64>,
    pub error: Option<String>,
}

pub fn login_status(source: &CredentialSource) -> LoginStatus {
    let identity = source.metadata.as_deref().and_then(read_identity);
    match read_credentials_content(source)
        .map_err(|_| "not signed in".to_string())
        .and_then(|(content, label, _origin)| parse_credentials(&content, &label))
    {
        Ok(credentials) => LoginStatus {
            identity,
            plan: credentials.plan,
            access_expires_at: credentials.expires_at_epoch,
            refresh_expires_at: credentials.refresh_expires_at_epoch,
            error: None,
        },
        Err(error) => LoginStatus {
            identity,
            plan: None,
            access_expires_at: None,
            refresh_expires_at: None,
            error: Some(error),
        },
    }
}

/// Reads the signed-in account from Claude Code's `.claude.json`.
pub fn read_identity(metadata: &Path) -> Option<AccountIdentity> {
    let content = std::fs::read_to_string(metadata).ok()?;
    let root: Value = serde_json::from_str(&content).ok()?;
    let account = root.get("oauthAccount")?;
    let account_id = first_string(account, &["accountUuid"])?;
    let organization_id = first_string(account, &["organizationUuid"]).unwrap_or_default();
    Some(AccountIdentity {
        id: format!("{}:{}", account_id, organization_id),
        email: first_string(account, &["emailAddress"]),
        organization: first_string(account, &["organizationName"]),
    })
}

/// Whether the organization is a shared workspace (Team/Enterprise) rather
/// than a personal subscription, judged from `.claude.json`.
pub fn is_shared_organization(metadata: &Path) -> bool {
    std::fs::read_to_string(metadata)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|root| first_string(&root["oauthAccount"], &["organizationType"]))
        .is_some_and(|kind| kind.contains("team") || kind.contains("enterprise"))
}

pub async fn fetch(options: &FetchOptions, account: &AccountContext) -> ProviderResult {
    let source = CredentialSource::resolve(account);
    let client = reqwest::Client::new();
    let (mut result, access_token) = fetch_usage(&client, options, &source).await;
    result.identity = source.metadata.as_deref().and_then(read_identity);
    if result.identity.is_none()
        && let Some(token) = access_token
    {
        result.identity = fetch_profile_identity(&client, &token, options).await;
    }
    result
}

async fn fetch_usage(
    client: &reqwest::Client,
    options: &FetchOptions,
    source: &CredentialSource,
) -> (ProviderResult, Option<String>) {
    let id = ProviderId::Claude;
    let (content, source_label, _origin) = match read_credentials_content(source) {
        Ok(loaded) => loaded,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let message = format!("No Claude Code login found. {}", source.relogin_hint());
            return (
                auth_result(id, message, None, Some(source.label.clone())),
                None,
            );
        }
        Err(_) => {
            let result = auth_result(id, "Could not read Claude credentials file", None, None);
            return (result, None);
        }
    };
    let mut credentials = match parse_credentials(&content, &source_label) {
        Ok(credentials) => credentials,
        Err(message) => return (auth_result(id, message, None, None), None),
    };

    let can_refresh = source.owned || options.refresh_ambient_tokens;
    if credentials.is_expiring() && can_refresh {
        match refresh_claude_credentials(client, &credentials, source, &options.timeout).await {
            Ok(refreshed) => credentials = refreshed,
            Err(RefreshError::Rejected) => {
                let message = format!("Claude login has expired. {}", source.relogin_hint());
                return (
                    auth_result(
                        id,
                        message,
                        credentials.plan,
                        Some(credentials.source_label),
                    ),
                    None,
                );
            }
            // Transient failures fall through: the old token may still work.
            Err(RefreshError::Failed(_)) => {}
        }
    }

    if credentials
        .expires_at_epoch
        .is_some_and(|expires| expires <= chrono::Utc::now().timestamp())
    {
        let message = if can_refresh {
            format!(
                "Claude login token could not be refreshed. {}",
                source.relogin_hint()
            )
        } else {
            "Claude Code login token is expired. Run `claude` once to refresh it, or let `remaining` refresh it with `\"refresh\": true` on the account in the config.".to_string()
        };
        return (
            auth_result(
                id,
                message,
                credentials.plan,
                Some(credentials.source_label),
            ),
            None,
        );
    }

    if !credentials.scopes.is_empty()
        && !credentials
            .scopes
            .iter()
            .any(|scope| scope == "user:profile")
    {
        return (
            auth_result(
                id,
                "Claude OAuth token is missing the user:profile scope. Run `claude setup-token`.",
                credentials.plan,
                Some(credentials.source_label),
            ),
            None,
        );
    }

    let access_token = credentials.access_token.clone();
    let result = fetch_usage_with_token(client, options, credentials, source).await;
    (result, Some(access_token))
}

async fn fetch_usage_with_token(
    client: &reqwest::Client,
    options: &FetchOptions,
    credentials: ClaudeCredentials,
    source: &CredentialSource,
) -> ProviderResult {
    let id = ProviderId::Claude;
    let response = client
        .get(CLAUDE_USAGE_URL)
        .header(
            "Authorization",
            format!("Bearer {}", credentials.access_token),
        )
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("anthropic-beta", CLAUDE_BETA_HEADER)
        .header("User-Agent", CLAUDE_USAGE_USER_AGENT)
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
            &format!(
                "Claude OAuth authentication failed. {}",
                source.relogin_hint()
            )
        };
        return auth_result(
            id,
            message.to_string(),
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
    let refresh_expires_at_epoch = first_number(oauth, &["refreshTokenExpiresAt"])
        .map(|value| (value / 1000.0).round() as i64);

    Ok(ClaudeCredentials {
        access_token,
        expires_at_epoch,
        scopes,
        plan: claude_plan(subscription_type.as_deref(), rate_limit_tier.as_deref()),
        source_label: source_label.to_string(),
        refresh_token,
        refresh_expires_at_epoch,
    })
}

impl ClaudeCredentials {
    fn is_expiring(&self) -> bool {
        self.expires_at_epoch.is_some_and(|expires| {
            expires <= chrono::Utc::now().timestamp() + CLAUDE_REFRESH_BUFFER_SECONDS
        })
    }
}

async fn fetch_profile_identity(
    client: &reqwest::Client,
    access_token: &str,
    options: &FetchOptions,
) -> Option<AccountIdentity> {
    let response = client
        .get(CLAUDE_PROFILE_URL)
        .header("Authorization", format!("Bearer {}", access_token))
        .header("Accept", "application/json")
        .header("anthropic-beta", CLAUDE_BETA_HEADER)
        .header("User-Agent", "claude-code/2.1.0")
        .timeout(*options.timeout.as_ref())
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response.json().await.ok()?;
    parse_profile_identity(&body)
}

fn parse_profile_identity(body: &Value) -> Option<AccountIdentity> {
    let account = body.get("account")?;
    let account_id = first_string(account, &["uuid"])?;
    let organization = body.get("organization");
    let organization_id = organization
        .and_then(|org| first_string(org, &["uuid"]))
        .unwrap_or_default();
    Some(AccountIdentity {
        id: format!("{}:{}", account_id, organization_id),
        email: first_string(account, &["email_address", "email"]),
        organization: organization.and_then(|org| first_string(org, &["name"])),
    })
}

enum RefreshError {
    /// The server refused the refresh token; only a new login helps.
    Rejected,
    Failed(#[allow(dead_code)] String),
}

/// Exclusive lock beside a credentials file, so that the panel and a CLI run
/// never spend the same (possibly single-use) refresh token twice.
struct RefreshLock(PathBuf);

impl RefreshLock {
    async fn acquire(credentials: &Path) -> Option<Self> {
        let path = credentials.with_file_name(".credentials.json.remaining-lock");
        let deadline = std::time::Instant::now() + REFRESH_LOCK_WAIT;
        loop {
            match crate::platform::fs::open_private_new_file(&path) {
                Ok(_) => return Some(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age.as_secs() > REFRESH_LOCK_STALE_SECONDS);
                    if stale {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return None;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for RefreshLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn refresh_claude_credentials(
    client: &reqwest::Client,
    credentials: &ClaudeCredentials,
    source: &CredentialSource,
    timeout: &std::time::Duration,
) -> Result<ClaudeCredentials, RefreshError> {
    let _lock = RefreshLock::acquire(&source.credentials)
        .await
        .ok_or_else(|| RefreshError::Failed("refresh lock busy".to_string()))?;

    // Another process may have refreshed while this one waited for the lock.
    let (content, source_label, origin) = read_credentials_content(source)
        .map_err(|error| RefreshError::Failed(error.to_string()))?;
    let current = parse_credentials(&content, &source_label).map_err(RefreshError::Failed)?;
    if !current.is_expiring() {
        return Ok(current);
    }
    let refresh_token = current
        .refresh_token
        .as_deref()
        .ok_or(RefreshError::Rejected)?;

    let scope = (!current.scopes.is_empty()).then(|| current.scopes.join(" "));
    let (status, text) = post_refresh(client, refresh_token, scope.as_deref(), timeout).await?;
    // A scope the server no longer grants is not a dead login: retry once
    // without it, as Claude Code does.
    let (status, text) = if scope.is_some() && refresh_error_code(&text) == Some("invalid_scope") {
        post_refresh(client, refresh_token, None, timeout).await?
    } else {
        (status, text)
    };
    if status == 401 || (status == 400 && refresh_error_code(&text) == Some("invalid_grant")) {
        return Err(RefreshError::Rejected);
    }
    if !(200..300).contains(&status) {
        return Err(RefreshError::Failed(format!("HTTP {}", status)));
    }
    let body: Value = serde_json::from_str(&text)
        .map_err(|_| RefreshError::Failed("invalid token response".to_string()))?;
    let access_token = first_string(&body, &["access_token"])
        .ok_or_else(|| RefreshError::Failed("token response has no access_token".to_string()))?;
    let new_refresh_token = first_string(&body, &["refresh_token"]);
    let expires_in = first_number(&body, &["expires_in"]).unwrap_or(3600.0);
    let now = chrono::Utc::now().timestamp();
    let expires_at_epoch = now + expires_in.round() as i64;
    let refresh_expires_at_epoch = first_number(&body, &["refresh_token_expires_in"])
        .map(|seconds| now + seconds.round() as i64)
        .or(current.refresh_expires_at_epoch);

    let mut root: Value = serde_json::from_str(&content)
        .map_err(|_| RefreshError::Failed("invalid credentials file".to_string()))?;
    let key = if root.get("claudeAiOauth").is_some() {
        "claudeAiOauth"
    } else {
        "claude_ai_oauth"
    };
    let oauth = root
        .get_mut(key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| RefreshError::Failed("credentials file has no OAuth entry".to_string()))?;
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
    if let Some(refresh_expires) = refresh_expires_at_epoch {
        oauth.insert(
            "refreshTokenExpiresAt".to_string(),
            Value::from(refresh_expires * 1000),
        );
    }
    write_credentials_origin(&source.credentials, &origin, &root).map_err(RefreshError::Failed)?;

    let _ = credentials;
    Ok(ClaudeCredentials {
        access_token,
        expires_at_epoch: Some(expires_at_epoch),
        refresh_token: new_refresh_token.or(current.refresh_token),
        refresh_expires_at_epoch,
        ..current
    })
}

async fn post_refresh(
    client: &reqwest::Client,
    refresh_token: &str,
    scope: Option<&str>,
    timeout: &std::time::Duration,
) -> Result<(u16, String), RefreshError> {
    let mut request = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_CLIENT_ID,
    });
    if let Some(scope) = scope {
        request["scope"] = Value::String(scope.to_string());
    }
    let response = client
        .post(CLAUDE_TOKEN_URL)
        .header("Content-Type", "application/json")
        .json(&request)
        .timeout(*timeout)
        .send()
        .await
        .map_err(|error| RefreshError::Failed(network_error_message(&error)))?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|error| RefreshError::Failed(network_error_message(&error)))?;
    Ok((status, text))
}

/// OAuth `error` code of a token endpoint error body.
fn refresh_error_code(body: &str) -> Option<&'static str> {
    let value: Value = serde_json::from_str(body).ok()?;
    let code = value
        .get("error")
        .and_then(|error| error.as_str().or_else(|| error.get("type")?.as_str()))?;
    ["invalid_grant", "invalid_scope"]
        .into_iter()
        .find(|known| *known == code)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CredentialOrigin {
    File,
    #[cfg(target_os = "macos")]
    MacOsKeychain {
        service: String,
    },
}

fn read_credentials_content(
    source: &CredentialSource,
) -> Result<(String, String, CredentialOrigin), std::io::Error> {
    match std::fs::read_to_string(&source.credentials) {
        Ok(content) => Ok((content, source.label.clone(), CredentialOrigin::File)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(target_os = "macos")]
            if let Some(service) = macos_keychain_service(&source.credentials)
                && let Some(content) = read_macos_keychain(&service)
            {
                return Ok((
                    content,
                    format!("macOS Keychain ({service})"),
                    CredentialOrigin::MacOsKeychain { service },
                ));
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

fn write_credentials_origin(
    path: &Path,
    origin: &CredentialOrigin,
    value: &Value,
) -> Result<(), String> {
    match origin {
        CredentialOrigin::File => write_private_json(path, value),
        #[cfg(target_os = "macos")]
        CredentialOrigin::MacOsKeychain { service } => write_macos_keychain(service, value),
    }
}

fn write_private_json(path: &Path, value: &Value) -> Result<(), String> {
    crate::platform::fs::write_private_json_atomic(path, value)
}

/// Computes the macOS Keychain service name Claude Code uses for a given
/// `.credentials.json` path: `"Claude Code-credentials"` for `~/.claude`, or
/// `"Claude Code-credentials-<sha256(config_dir)[0..8]>"` for a custom
/// `CLAUDE_CONFIG_DIR`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_keychain_service(credentials_path: &Path) -> Option<String> {
    if credentials_path.file_name().and_then(|name| name.to_str()) != Some(".credentials.json") {
        return None;
    }
    let dir = credentials_path.parent()?;
    let default_dir = crate::utils::home_dir().map(|home| home.join(".claude"));
    if default_dir.as_deref() == Some(dir) {
        return Some("Claude Code-credentials".to_string());
    }
    let suffix = sha256_hex_prefix8(dir.to_string_lossy().as_bytes());
    Some(format!("Claude Code-credentials-{suffix}"))
}

#[cfg(target_os = "macos")]
fn read_macos_keychain(service: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-w"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8(output.stdout).ok()?;
    let decoded = decode_keychain_secret(&raw);
    (!decoded.is_empty()).then_some(decoded)
}

#[cfg(target_os = "macos")]
fn write_macos_keychain(service: &str, value: &Value) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let json = serde_json::to_string(value).map_err(|error| error.to_string())?;
    let hex = encode_hex(json.as_bytes());
    let account = find_macos_keychain_account(service)
        .or_else(|| std::env::var("USER").ok().filter(|user| !user.is_empty()))
        .unwrap_or_else(|| "claude".to_string());

    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to launch macOS security tool: {error}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let command = format!(
            "add-generic-password -U -a \"{}\" -s \"{}\" -X {}\n",
            escape_security_arg(&account),
            escape_security_arg(service),
            hex
        );
        stdin
            .write_all(command.as_bytes())
            .map_err(|error| format!("failed to write to macOS security tool: {error}"))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|error| format!("failed waiting on macOS security tool: {error}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || stderr.contains("security:") {
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            "macOS Keychain update failed".to_string()
        } else {
            format!("macOS Keychain update failed: {detail}")
        });
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn find_macos_keychain_account(service: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_keychain_account_attr(&stdout)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_keychain_account_attr(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("\"acct\"<blob>=\"")
            && let Some(account) = rest.strip_suffix('"')
            && !account.is_empty()
        {
            return Some(account.to_string());
        }
    }
    None
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn decode_keychain_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return trimmed.to_string();
    }
    if trimmed.len() >= 2
        && trimmed.len().is_multiple_of(2)
        && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        let mut bytes = Vec::with_capacity(trimmed.len() / 2);
        for chunk in trimmed.as_bytes().chunks_exact(2) {
            if let Ok(text) = std::str::from_utf8(chunk)
                && let Ok(value) = u8::from_str_radix(text, 16)
            {
                bytes.push(value);
            } else {
                return trimmed.to_string();
            }
        }
        if let Ok(decoded) = String::from_utf8(bytes) {
            let decoded_trimmed = decoded.trim();
            if decoded_trimmed.starts_with('{') {
                return decoded_trimmed.to_string();
            }
        }
    }
    trimmed.to_string()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn escape_security_arg(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// First 8 lowercase hex characters of SHA-256(input).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn sha256_hex_prefix8(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = input.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    format!("{:08x}", h[0])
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
    let credits = reset_grant_credits(body, &source_label);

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
        credits,
        metrics,
        account: None,
        key: None,
        identity: None,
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

/// Limit-reset grants from the `cedar_ember` block, one credit per grant that
/// still has resets left. Labels name the windows a reset clears, using the same
/// names as the quota windows ("Weekly", "Weekly (Fable)").
fn reset_grant_credits(body: &Value, source_label: &str) -> Vec<CreditBalance> {
    let Some(block) = body.get("cedar_ember").filter(|value| value.is_object()) else {
        return vec![];
    };
    if block.get("eligible").and_then(Value::as_bool) != Some(true) {
        return vec![];
    }
    let Some(grants) = block.get("grants").and_then(Value::as_array) else {
        return vec![];
    };

    let scoped_model = body
        .get("limits")
        .and_then(Value::as_array)
        .and_then(|limits| {
            limits.iter().find_map(|limit| {
                limit
                    .get("scope")
                    .and_then(|scope| scope.get("model"))
                    .and_then(|model| first_string(model, &["display_name", "displayName", "id"]))
                    .filter(|model| !model.trim().is_empty())
            })
        });

    grants
        .iter()
        .filter_map(|grant| {
            let remaining = grant.get("resets_left").and_then(Value::as_i64)?;
            if remaining <= 0 || grant.get("paused").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let total = grant.get("resets_total").and_then(Value::as_i64);
            let clears: Vec<String> = grant
                .get("clears")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|key| match key {
                            "five_hour" => "5h".to_string(),
                            "seven_day" => "Weekly".to_string(),
                            "seven_day_overage_included" => match &scoped_model {
                                Some(model) => format!("Weekly ({})", model.trim()),
                                None => "Weekly (scoped)".to_string(),
                            },
                            other => other.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let label = if clears.is_empty() {
                first_string(grant, &["label", "id"]).unwrap_or_else(|| "Reset".to_string())
            } else {
                format!("Reset {}", clears.join(" + "))
            };
            Some(CreditBalance {
                label,
                remaining: Some(remaining),
                total,
                unit: QuotaUnit::Credits,
                expires_at_epoch: first_string(grant, &["ends_at"])
                    .as_deref()
                    .and_then(parse_reset_epoch),
                source_label: Some(source_label.to_string()),
            })
        })
        .collect()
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
            if needle == "max"
                && let Some(multiplier) = rate_limit_tier.and_then(max_multiplier)
            {
                return Some(format!("{label} {multiplier}"));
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
        key: None,
        identity: None,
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
        key: None,
        identity: None,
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
    fn reads_account_identity_from_claude_json() {
        let dir = std::env::temp_dir().join(format!("remaining-claude-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let metadata = dir.join(".claude.json");
        std::fs::write(
            &metadata,
            r#"{"oauthAccount": {"accountUuid": "acc", "organizationUuid": "org",
                "emailAddress": "me@example.com", "organizationName": "Team Org",
                "organizationType": "claude_team"}}"#,
        )
        .unwrap();
        let identity = read_identity(&metadata).unwrap();
        assert_eq!(identity.id, "acc:org");
        assert_eq!(identity.email.as_deref(), Some("me@example.com"));
        assert_eq!(identity.organization.as_deref(), Some("Team Org"));
        assert!(is_shared_organization(&metadata));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn classifies_token_endpoint_errors() {
        assert_eq!(
            refresh_error_code(r#"{"error": "invalid_grant", "error_description": "x"}"#),
            Some("invalid_grant")
        );
        assert_eq!(
            refresh_error_code(r#"{"error": {"type": "invalid_scope"}}"#),
            Some("invalid_scope")
        );
        assert_eq!(refresh_error_code(r#"{"error": "server_error"}"#), None);
        assert_eq!(refresh_error_code("<html>"), None);
    }

    #[test]
    fn same_email_in_two_organizations_is_two_accounts() {
        let personal = parse_profile_identity(&serde_json::json!({
            "account": {"uuid": "acc", "email": "me@example.com"},
            "organization": {"uuid": "org-personal", "name": "Personal"}
        }))
        .unwrap();
        let team = parse_profile_identity(&serde_json::json!({
            "account": {"uuid": "acc", "email": "me@example.com"},
            "organization": {"uuid": "org-team", "name": "Team"}
        }))
        .unwrap();
        assert_ne!(personal.id, team.id);
    }

    #[test]
    fn ambient_login_is_never_refreshed_but_named_managed_dirs_are() {
        let ambient = CredentialSource::resolve(&AccountContext::unnamed());
        assert!(!ambient.owned);

        let foreign = AccountContext {
            name: Some("work".to_string()),
            settings: serde_json::json!({"config_dir": "/opt/somewhere/claude"}),
        };
        let source = CredentialSource::resolve(&foreign);
        assert!(!source.owned);
        assert_eq!(
            source.credentials,
            PathBuf::from("/opt/somewhere/claude/.credentials.json")
        );

        let opted_in = AccountContext {
            name: Some("work".to_string()),
            settings: serde_json::json!({"config_dir": "/opt/somewhere/claude", "refresh": true}),
        };
        assert!(CredentialSource::resolve(&opted_in).owned);

        let ambient_opted_in = AccountContext {
            name: None,
            settings: serde_json::json!({"refresh": true}),
        };
        assert!(CredentialSource::resolve(&ambient_opted_in).owned);
    }

    #[test]
    fn managed_config_dir_does_not_replace_the_default_login() {
        assert_eq!(ambient_config_dir(None), None);
        assert_eq!(ambient_config_dir(Some("".into())), None);
        assert_eq!(
            ambient_config_dir(Some("/opt/somewhere/claude".into())),
            Some(PathBuf::from("/opt/somewhere/claude"))
        );
        let managed = accounts::managed_root(ProviderId::Claude)
            .unwrap()
            .join("team");
        assert_eq!(ambient_config_dir(Some(managed.into_os_string())), None);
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
    fn parses_cedar_ember_reset_grants_as_credits() {
        let body = serde_json::json!({
            "seven_day": {"utilization": 100.0, "resets_at": "2026-11-11T03:00:00+00:00"},
            "limits": [
                {"kind": "weekly_all", "group": "weekly", "percent": 100, "scope": null},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 0,
                 "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}}
            ],
            "cedar_ember": {
                "eligible": true,
                "grants": [
                    {"id": "full-reset-2611", "label": "One full limit reset (November 2026)",
                     "resets_total": 1, "resets_left": 1,
                     "ends_at": "2026-12-10T22:00:00+00:00",
                     "clears": ["seven_day", "seven_day_overage_included"], "paused": false},
                    {"id": "launch-2610-fable", "label": "Fable reset",
                     "resets_total": 1, "resets_left": 1,
                     "ends_at": "2027-03-09T07:59:00+00:00",
                     "clears": ["seven_day_overage_included"], "paused": false},
                    {"id": "spent", "resets_total": 1, "resets_left": 0,
                     "clears": ["seven_day"], "paused": false}
                ]
            }
        });

        let result = parse_usage_response(&body, None, "test".to_string());

        assert_eq!(result.credits.len(), 2);
        assert_eq!(result.credits[0].label, "Reset Weekly + Weekly (Fable)");
        assert_eq!(result.credits[0].remaining, Some(1));
        assert_eq!(result.credits[0].total, Some(1));
        assert_eq!(result.credits[0].expires_at_epoch, Some(1796940000));
        assert_eq!(result.credits[1].label, "Reset Weekly (Fable)");
    }

    #[test]
    fn ineligible_cedar_ember_yields_no_credits() {
        let body = serde_json::json!({
            "seven_day": {"utilization": 10.0, "resets_at": "2026-11-11T03:00:00+00:00"},
            "cedar_ember": {"eligible": false, "ineligible_reason": "surface", "grants": []}
        });

        let result = parse_usage_response(&body, None, "test".to_string());

        assert!(result.credits.is_empty());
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

    #[test]
    fn computes_macos_keychain_service_names() {
        let default_creds = crate::utils::home_dir()
            .unwrap()
            .join(".claude/.credentials.json");
        assert_eq!(
            macos_keychain_service(&default_creds).as_deref(),
            Some("Claude Code-credentials")
        );

        let custom_creds = PathBuf::from("/tmp/custom-claude/.credentials.json");
        assert_eq!(
            macos_keychain_service(&custom_creds).as_deref(),
            Some(format!(
                "Claude Code-credentials-{}",
                sha256_hex_prefix8(b"/tmp/custom-claude")
            ))
            .as_deref()
        );

        let custom_file = PathBuf::from("/tmp/custom-claude/other.json");
        assert_eq!(macos_keychain_service(&custom_file), None);
    }

    #[test]
    fn decodes_plain_and_hex_keychain_secrets() {
        let json = r#"{"claudeAiOauth":{"accessToken":"tok"}}"#;
        assert_eq!(decode_keychain_secret(json), json);
        assert_eq!(decode_keychain_secret(&encode_hex(json.as_bytes())), json);
    }

    #[test]
    fn parses_security_account_attribute_and_sha256() {
        let sample = "attributes:\n    \"acct\"<blob>=\"moonyoung\"\n    \"svce\"<blob>=\"Claude Code-credentials\"\n";
        assert_eq!(
            parse_keychain_account_attr(sample).as_deref(),
            Some("moonyoung")
        );
        assert_eq!(sha256_hex_prefix8(b""), "e3b0c442");
        assert_eq!(sha256_hex_prefix8(b"abc"), "ba7816bf");
    }
}
