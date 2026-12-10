use crate::engine::FetchOptions;
use crate::engine::accounts::AccountContext;
use crate::engine::snapshot::{
    AccountIdentity, FetchSource, ProviderId, ProviderResult, ProviderStatus, QuotaWindow,
    WindowType,
};
use crate::utils::{find_home_file, read_home_file};
use regex_lite::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ANTIGRAVITY_RPC_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const CLOUDCODE_QUOTA_URL: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary";

fn live_quota_cache_path() -> PathBuf {
    std::env::temp_dir().join("agy_live_quota.json")
}

/// How long a statusline or probe cache counts as live, before agy is asked again.
const LIVE_CACHE_MAX_AGE: Duration = Duration::from_secs(120);

/// Default gap between two `agy` usage probes of one account.
///
/// Every agy run starts its self-updater, which runs `agy --version` without
/// hiding its console window, so on Windows each probe flashes a window that
/// `CREATE_NO_WINDOW` on our own spawn cannot suppress. The desktop app
/// refreshes every five minutes by default; probing agy at most every 30
/// minutes (and serving the last answer in between) keeps that to a minimum.
const DEFAULT_CLI_PROBE_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Environment override for the probe gap in seconds; `0` turns the probe off.
const CLI_PROBE_INTERVAL_ENV: &str = "REMAINING_AGY_PROBE_INTERVAL_SECS";

/// The gap between agy probes for an account, or `None` when probing is off.
///
/// Read from the account's `cli_probe_interval_secs` setting, then
/// `REMAINING_AGY_PROBE_INTERVAL_SECS`; `"cli_probe": false` or a gap of 0
/// turns the probe off.
fn cli_probe_interval(account: &AccountContext) -> Option<Duration> {
    if account
        .setting(&["cli_probe", "cliProbe"])
        .and_then(Value::as_bool)
        == Some(false)
    {
        return None;
    }
    let secs = account
        .setting(&["cli_probe_interval_secs", "cliProbeIntervalSecs"])
        .and_then(Value::as_u64)
        .or_else(|| {
            std::env::var(CLI_PROBE_INTERVAL_ENV)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
        });
    match secs {
        Some(0) => None,
        Some(secs) => Some(Duration::from_secs(secs)),
        None => Some(DEFAULT_CLI_PROBE_INTERVAL),
    }
}

/// Stamp file whose mtime records the last agy probe of a cache's account.
fn probe_stamp_path(cache: &Path) -> PathBuf {
    let mut name = cache.file_name().unwrap_or_default().to_os_string();
    name.push(".probe");
    cache.with_file_name(name)
}

/// Whether the last probe recorded in `stamp` is at least `interval` old.
/// Shared by every `remaining` process through the file, so CLI runs, the
/// statusline fallback and the desktop app do not each probe on their own.
fn probe_due(stamp: &Path, interval: Duration) -> bool {
    std::fs::metadata(stamp)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_none_or(|elapsed| elapsed >= interval)
}

/// Records a probe attempt, successful or not, so a failing agy is not rerun
/// on every refresh either.
///
/// The time is set explicitly: rewriting an empty file with nothing does not
/// move its mtime on Windows, which left the stamp at the first probe and let
/// every refresh after the first interval probe again.
fn mark_probe(stamp: &Path) {
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(stamp)
        .and_then(|file| file.set_modified(std::time::SystemTime::now()));
}

pub async fn fetch(options: &FetchOptions, account: &AccountContext) -> ProviderResult {
    // An account added with `remaining account add antigravity` lives in its
    // own home; only a probe run as that account can see its quota.
    if let Some(home) = account.setting_path(&["home"]) {
        return fetch_account_home(options, account, home).await;
    }

    // Name agy's own login by its email, so it reads apart from added accounts.
    let mut result = fetch_default(options, account).await;
    if result.identity.is_none() {
        result.identity = crate::utils::home_dir()
            .and_then(|home| super::antigravity_account::signed_in_email(&home))
            .map(|email| AccountIdentity {
                id: format!("google:{}", email),
                email: Some(email),
                organization: None,
            });
    }
    result
}

async fn fetch_default(options: &FetchOptions, account: &AccountContext) -> ProviderResult {
    let id = ProviderId::Antigravity;

    // 1. Try local cache (from active session statusline or recent CLI execution)
    let cache = live_quota_cache_path();
    if let Some(cached) = try_fetch_from_cache(&cache, LIVE_CACHE_MAX_AGE) {
        return cached;
    }

    // 2. Try local Language Server (Live session from Antigravity CLI or IDE)
    let candidate_urls = discover_language_server_urls(account);
    let client = reqwest::Client::new();
    let probe_timeout = Duration::from_millis(1500).min(*options.timeout);

    let csrf_token = std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok().or_else(|| {
        account
            .setting_str(&["csrf_token", "csrfToken"])
            .map(|s| s.to_string())
    });

    for base_url in candidate_urls {
        let endpoint = format!("{}{}", base_url.trim_end_matches('/'), ANTIGRAVITY_RPC_PATH);
        let mut req = client
            .post(&endpoint)
            .header("Content-Type", "application/json")
            .body("{}")
            .timeout(probe_timeout);

        if let Some(ref csrf) = csrf_token {
            req = req.header("x-codeium-csrf-token", csrf);
        }

        let resp_res = req.send().await;

        if let Ok(resp) = resp_res
            && resp.status().is_success()
            && let Ok(body) = resp.json::<Value>().await
        {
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

    // 3. Try Antigravity CLI print mode (`agy --output-format json --print "/usage"`),
    //    at most once per probe interval; in between, the last answer stands.
    if let Some(interval) = cli_probe_interval(account) {
        let stamp = probe_stamp_path(&cache);
        if probe_due(&stamp, interval) {
            mark_probe(&stamp);
            if let Some(cli_res) = try_fetch_via_cli(*options.timeout).await {
                return cli_res;
            }
        } else if let Some(cached) = try_fetch_from_cache(&cache, interval) {
            return cached;
        }
    }

    // 4. Try standalone Google CloudCode API with OAuth token if available (Enterprise fallback)
    if let Some(res) = try_fetch_via_cloudcode(&client, options, account).await {
        return res;
    }

    // 5. If none succeeded, prompt user to launch agy or Antigravity
    ProviderResult {
        provider: id,
        name: "Antigravity".to_string(),
        status: ProviderStatus::AuthRequired,
        error: Some(
            "No active Antigravity session or CLI found. Run `agy` or open Antigravity."
                .to_string(),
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

/// The quota cached in `path` while it is at most `max_age` old, dated by
/// when it was written.
fn try_fetch_from_cache(path: &Path, max_age: Duration) -> Option<ProviderResult> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let elapsed = modified.elapsed().ok()?;
    if elapsed > max_age {
        return None;
    }

    let content = std::fs::read_to_string(path).ok()?;
    let body: Value = serde_json::from_str(&content).ok()?;
    let mut parsed = parse_quota_summary(&body, None, "Antigravity Cache".to_string());

    if parsed.status == ProviderStatus::Available {
        parsed.fetched_at = chrono::DateTime::<chrono::Local>::from(modified);
        Some(parsed)
    } else {
        None
    }
}

fn find_agy_binary() -> Option<PathBuf> {
    Some(super::antigravity_account::agy_program())
}

async fn try_fetch_via_cli(timeout: Duration) -> Option<ProviderResult> {
    let agy_bin = find_agy_binary()?;

    tokio::task::spawn_blocking(move || {
        let stdout = super::antigravity_account::with_default_credential(|| {
            run_agy_usage(&agy_bin, timeout, None)
        })
        .ok()
        .flatten()?;

        let body: Value = serde_json::from_slice(&stdout).ok()?;
        let parsed = parse_quota_summary(
            &body,
            Some("Antigravity".to_string()),
            "Antigravity CLI".to_string(),
        );

        if parsed.status == ProviderStatus::Available {
            let _ = std::fs::write(live_quota_cache_path(), &stdout);
            Some(parsed)
        } else {
            None
        }
    })
    .await
    .ok()?
}

/// Set for agy so a statusline that falls back to `remaining` does not call it
/// again: remaining -> agy -> statusline -> remaining -> agy ... grows without
/// bound whenever agy cannot log in.
const AGY_NESTED_ENV: &str = "AGY_STATUSLINE_NESTED";

#[cfg(unix)]
type ProbeId = libc::pid_t;
#[cfg(windows)]
type ProbeId = u32;

/// Process groups (Unix) or PIDs (Windows) of the agy probes that are still running.
static RUNNING_PROBES: Mutex<Vec<ProbeId>> = Mutex::new(Vec::new());

/// Kills every agy probe still running. Called before remaining exits on a signal.
pub fn kill_running_probes() {
    let groups = match RUNNING_PROBES.lock() {
        Ok(groups) => groups.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    for id in groups {
        kill_group(id);
    }
    #[cfg(windows)]
    crate::platform::wincred::restore_backup_if_needed();
    #[cfg(target_os = "macos")]
    crate::platform::mackeychain::restore_backup_if_needed();
}

#[cfg(unix)]
fn kill_group(pgid: ProbeId) {
    // SAFETY: kill(2) with a negative pid only signals that process group.
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn kill_group(pid: ProbeId) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// A running probe handle: registered while it lives, killed and unregistered when dropped.
struct ProbeGroup(ProbeId);

impl ProbeGroup {
    fn register(id: ProbeId) -> Self {
        if let Ok(mut groups) = RUNNING_PROBES.lock() {
            groups.push(id);
        }
        ProbeGroup(id)
    }
}

impl Drop for ProbeGroup {
    fn drop(&mut self) {
        kill_group(self.0);
        if let Ok(mut groups) = RUNNING_PROBES.lock() {
            groups.retain(|&id| id != self.0);
        }
    }
}

/// Runs `agy --print /usage` as a background probe and returns its stdout on success.
fn run_agy_usage(
    agy_bin: &Path,
    timeout: Duration,
    account: Option<(&str, &Path)>,
) -> Option<Vec<u8>> {
    let mut command = Command::new(agy_bin);
    #[cfg(windows)]
    command.args(["usage", "--json"]);
    #[cfg(not(windows))]
    command.args(["--output-format", "json", "--print", "/usage"]);
    command
        .env(AGY_NESTED_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    #[cfg(unix)]
    {
        command.process_group(0);
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id() as libc::pid_t;
            // SAFETY: async-signal-safe calls between fork and exec.
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
    }

    if let Some((name, home)) = account {
        super::antigravity_account::apply_env(&mut command, name, home);
        command.current_dir(home);
    }
    if let Some(path) = path_without_browser() {
        command.env("PATH", path);
    }

    let mut child = command.spawn().ok()?;
    let group = ProbeGroup::register(child.id() as ProbeId);
    let Some(mut pipe) = child.stdout.take() else {
        drop(group);
        let _ = child.wait();
        return None;
    };
    let reader = std::thread::spawn(move || {
        let mut stdout = Vec::new();
        let _ = pipe.read_to_end(&mut stdout);
        stdout
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => break None,
        }
    };

    drop(group);
    let _ = child.wait();
    let stdout = reader.join().ok()?;

    status.filter(|status| status.success()).map(|_| stdout)
}

/// PATH with a directory in front whose `xdg-open` exits without opening anything (Unix).
#[cfg(unix)]
fn path_without_browser() -> Option<String> {
    const SCRIPT: &str =
        "#!/bin/sh\n# remaining: a background quota probe must not open a browser.\nexit 1\n";

    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("remaining").join("no-browser");
    let names: &[&str] = if cfg!(target_os = "macos") {
        &["xdg-open", "open"]
    } else {
        &["xdg-open"]
    };
    for name in names {
        let script = dir.join(name);
        if std::fs::read_to_string(&script).ok().as_deref() != Some(SCRIPT) {
            std::fs::create_dir_all(&dir).ok()?;
            let temporary = dir.join(format!(".{}.{}", name, std::process::id()));
            std::fs::write(&temporary, SCRIPT).ok()?;
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755)).ok()?;
            std::fs::rename(&temporary, &script).ok()?;
        }
    }

    let inherited = std::env::var("PATH").unwrap_or_default();
    Some(format!("{}:{}", dir.display(), inherited))
}

#[cfg(not(unix))]
fn path_without_browser() -> Option<String> {
    None
}

/// Statusline cache of a named account: the launcher exports the account
/// name, and the shared statusline script keys its cache by it.
fn account_cache_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("agy_live_quota-{}.json", name))
}

async fn fetch_account_home(
    options: &FetchOptions,
    account: &AccountContext,
    home: PathBuf,
) -> ProviderResult {
    use super::antigravity_account as agy;
    let name = account.name.clone().unwrap_or_default();
    let email = agy::signed_in_email(&home);
    let identity = email.clone().map(|email| AccountIdentity {
        id: format!("google:{}", email),
        email: Some(email),
        organization: None,
    });
    let label = crate::engine::accounts::collapse_home(&home);

    let cache = account_cache_path(&name);
    let mut result = try_fetch_from_cache(&cache, LIVE_CACHE_MAX_AGE);
    let interval = cli_probe_interval(account);
    let stamp = probe_stamp_path(&cache);
    if result.is_none()
        && let Some(interval) = interval
        && !probe_due(&stamp, interval)
    {
        result = try_fetch_from_cache(&cache, interval);
    } else if result.is_none() && interval.is_some() && agy::has_token(&home) {
        mark_probe(&stamp);
        let timeout = *options.timeout;
        let probe_name = name.clone();
        let probe_home = home.clone();
        result = tokio::task::spawn_blocking(move || {
            let stdout = agy::with_account_credential(&probe_home, || {
                run_agy_usage(
                    &agy::agy_program(),
                    timeout,
                    Some((&probe_name, &probe_home)),
                )
            })
            .ok()
            .flatten()?;
            let body: Value = serde_json::from_slice(&stdout).ok()?;
            let parsed = parse_quota_summary(&body, None, String::new());
            (parsed.status == ProviderStatus::Available).then(|| {
                let _ = std::fs::write(account_cache_path(&probe_name), &stdout);
                parsed
            })
        })
        .await
        .ok()
        .flatten();
    }

    let mut result = result.unwrap_or_else(|| {
        let error = if agy::has_token(&home) {
            format!(
                "agy did not answer as '{}'; run agy-{} once to check its login",
                name, name
            )
        } else {
            format!(
                "Not signed in. Run `remaining account login antigravity {}`.",
                name
            )
        };
        ProviderResult {
            provider: ProviderId::Antigravity,
            name: "Antigravity".to_string(),
            status: ProviderStatus::AuthRequired,
            error: Some(error),
            plan: None,
            source: Some(FetchSource::Cli),
            source_label: None,
            windows: vec![],
            credits: vec![],
            metrics: vec![],
            account: None,
            key: None,
            identity: None,
            fetched_at: chrono::Local::now(),
        }
    });
    result.source_label = Some(label);
    result.identity = identity;
    result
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
        if let Some(log_dir) = find_home_file(".gemini/antigravity-cli/log")
            && let Ok(entries) = std::fs::read_dir(log_dir)
        {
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
                        if let Some(port_match) = cap.get(1)
                            && let Ok(port) = port_match.as_str().parse::<u16>()
                            && seen_ports.insert(port)
                        {
                            urls.push(format!("http://127.0.0.1:{}", port));
                        }
                    }
                }
            }
        }

        // Check ~/.config/Antigravity/logs (Linux), %APPDATA%/Antigravity/logs (Windows),
        // or ~/Library/Application Support/Antigravity/logs (macOS)
        if let Some(ide_logs) = crate::platform::paths::app_config_file("Antigravity/logs")
            && let Ok(entries) = std::fs::read_dir(ide_logs)
        {
            let mut session_dirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect();
            session_dirs.sort_by(|a, b| b.cmp(a));

            for dir in session_dirs.into_iter().take(3) {
                let ls_log = dir.join("ls-main.log");
                if ls_log.exists()
                    && let Ok(content) = std::fs::read_to_string(&ls_log)
                {
                    for cap in re.captures_iter(&content) {
                        if let Some(port_match) = cap.get(1)
                            && let Ok(port) = port_match.as_str().parse::<u16>()
                            && seen_ports.insert(port)
                        {
                            urls.push(format!("http://127.0.0.1:{}", port));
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

    // `agy --print /usage` puts a TSV table in `response` and the structured
    // groups in `command.data`, so a string `response` is skipped.
    let root = body
        .get("response")
        .filter(|response| response.is_object())
        .or_else(|| body.get("command").and_then(|c| c.get("data")))
        .unwrap_or(body);

    let plan = plan
        .or_else(|| {
            body.get("plan_tier")
                .or_else(|| body.get("plan"))
                .and_then(Value::as_str)
                .map(|s| s.to_string())
        })
        .or_else(|| Some("Antigravity".to_string()));

    let groups = root.get("groups").and_then(Value::as_array);

    if let Some(groups) = groups {
        for group in groups {
            let group_name = group
                .get("displayName")
                .or_else(|| group.get("display_name"))
                .or_else(|| group.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");

            let pool = classify_group_name(group_name);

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
                        .or_else(|| bucket.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();

                    let (wtype, primary_suffix, scoped_prefix) =
                        if window_str == "5h" || bucket_id.contains("5h") {
                            (WindowType::FiveHours, "5-hour", "5-hour")
                        } else if window_str == "weekly" || bucket_id.contains("weekly") {
                            (WindowType::Weekly, "weekly", "Weekly")
                        } else if window_str == "monthly" || bucket_id.contains("monthly") {
                            (WindowType::Monthly, "monthly", "Monthly")
                        } else {
                            (WindowType::Other, "quota", "Quota")
                        };

                    let bucket_pool = if bucket_id.contains("argon") {
                        AntigravityPool::Scoped("Gemini 4 Argon")
                    } else {
                        pool
                    };
                    let label = format_pool_label(bucket_pool, primary_suffix, scoped_prefix);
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
    } else if let Some(quota_map) = root.get("quota").and_then(Value::as_object) {
        for (bucket_id, bucket_val) in quota_map {
            let bucket_id_lower = bucket_id.to_ascii_lowercase();
            let pool = classify_bucket_id(&bucket_id_lower);

            let (wtype, primary_suffix, scoped_prefix) = if bucket_id_lower.contains("5h") {
                (WindowType::FiveHours, "5-hour", "5-hour")
            } else if bucket_id_lower.contains("weekly") {
                (WindowType::Weekly, "weekly", "Weekly")
            } else if bucket_id_lower.contains("monthly") {
                (WindowType::Monthly, "monthly", "Monthly")
            } else {
                (WindowType::Other, "quota", "Quota")
            };

            let label = format_pool_label(pool, primary_suffix, scoped_prefix);
            if !seen_labels.insert(label.clone()) {
                continue;
            }

            let reset_time_str = bucket_val
                .get("reset_time")
                .or_else(|| bucket_val.get("resetTime"))
                .and_then(Value::as_str);

            let resets_at_epoch = reset_time_str.and_then(parse_reset_epoch);

            let remaining_fraction = bucket_val
                .get("remaining_fraction")
                .or_else(|| bucket_val.get("remainingFraction"))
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

    // Prioritize primary Gemini windows first, then Claude/GPT, then other model
    // groups (e.g., Gemini 4 Argon), sorting 5-hour before weekly within each group.
    windows.sort_by_key(|w| {
        let lower = w.label.to_ascii_lowercase();
        let group_order = if !w.label.ends_with(')') && lower.starts_with("gemini") {
            0
        } else if lower.contains("(claude/gpt)") {
            1
        } else {
            2
        };
        let group_key = w
            .label
            .strip_suffix(')')
            .and_then(|rest| rest.rsplit_once('('))
            .map(|(_, group)| group.to_ascii_lowercase())
            .unwrap_or_default();
        let type_order = match w.wtype {
            WindowType::FiveHours => 0,
            WindowType::Daily => 1,
            WindowType::Weekly => 2,
            WindowType::Monthly => 3,
            _ => 4,
        };
        (group_order, group_key, type_order)
    });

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

#[derive(Clone, Copy)]
enum AntigravityPool<'a> {
    PrimaryGemini,
    Scoped(&'a str),
}

fn classify_group_name(group_name: &str) -> AntigravityPool<'_> {
    let lower = group_name.to_ascii_lowercase();
    if lower.contains("argon") {
        let trimmed = group_name.trim();
        AntigravityPool::Scoped(if trimmed.is_empty() {
            "Gemini 4 Argon"
        } else {
            trimmed
        })
    } else if lower.contains("gemini") {
        AntigravityPool::PrimaryGemini
    } else if lower.contains("claude") || lower.contains("gpt") || lower.contains("3p") {
        AntigravityPool::Scoped("Claude/GPT")
    } else if !group_name.trim().is_empty() {
        AntigravityPool::Scoped(group_name.trim())
    } else {
        AntigravityPool::Scoped("Model")
    }
}

fn classify_bucket_id(bucket_id_lower: &str) -> AntigravityPool<'static> {
    if bucket_id_lower.contains("argon") {
        AntigravityPool::Scoped("Gemini 4 Argon")
    } else if bucket_id_lower.contains("gemini") {
        AntigravityPool::PrimaryGemini
    } else if bucket_id_lower.contains("3p")
        || bucket_id_lower.contains("claude")
        || bucket_id_lower.contains("gpt")
    {
        AntigravityPool::Scoped("Claude/GPT")
    } else {
        AntigravityPool::Scoped("Model")
    }
}

fn format_pool_label(
    pool: AntigravityPool<'_>,
    primary_suffix: &str,
    scoped_prefix: &str,
) -> String {
    match pool {
        AntigravityPool::PrimaryGemini => format!("Gemini {}", primary_suffix),
        AntigravityPool::Scoped(group) => format!("{} ({})", scoped_prefix, group),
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

    fn account_with(settings: Value) -> AccountContext {
        AccountContext {
            name: None,
            settings,
        }
    }

    #[test]
    fn cli_probe_interval_follows_settings() {
        let interval = |settings| cli_probe_interval(&account_with(settings));
        assert_eq!(
            interval(serde_json::json!({"cli_probe_interval_secs": 600})),
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            interval(serde_json::json!({"cli_probe_interval_secs": 0})),
            None
        );
        assert_eq!(interval(serde_json::json!({"cli_probe": false})), None);
        assert_eq!(
            interval(serde_json::json!({"cli_probe": true, "cliProbeIntervalSecs": 60})),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn probe_is_due_until_stamped() {
        let dir = std::env::temp_dir().join(format!("remaining-probe-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stamp = probe_stamp_path(&dir.join("agy_live_quota.json"));
        assert_eq!(stamp.file_name().unwrap(), "agy_live_quota.json.probe");
        let _ = std::fs::remove_file(&stamp);

        assert!(probe_due(&stamp, Duration::from_secs(1800)));
        mark_probe(&stamp);
        assert!(!probe_due(&stamp, Duration::from_secs(1800)));
        assert!(probe_due(&stamp, Duration::ZERO));

        // A stamp that has aged past the interval is renewed by the next probe.
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&stamp)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(probe_due(&stamp, Duration::from_secs(1800)));
        mark_probe(&stamp);
        assert!(!probe_due(&stamp, Duration::from_secs(1800)));
        let _ = std::fs::remove_dir_all(&dir);
    }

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
            .find(|w| w.label == "5-hour (Claude/GPT)")
            .expect("Claude/GPT 5-hour window");
        assert_eq!(claude_5h.wtype, WindowType::FiveHours);
        assert_eq!(claude_5h.remaining, 100);
    }

    #[test]
    fn parses_cli_usage_output_despite_text_response() {
        let fixture = include_str!("../../tests/fixtures/antigravity/cli-usage.json");
        let body: Value = serde_json::from_str(fixture).expect("valid JSON fixture");
        let result = parse_quota_summary(
            &body,
            Some("Antigravity".to_string()),
            "Antigravity CLI".to_string(),
        );

        assert_eq!(result.status, ProviderStatus::Available);
        assert_eq!(result.windows.len(), 4);

        let gemini_weekly = result
            .windows
            .iter()
            .find(|w| w.label == "Gemini weekly")
            .expect("Gemini weekly window");
        assert_eq!(gemini_weekly.wtype, WindowType::Weekly);
        assert_eq!(gemini_weekly.remaining, 36);
        assert_eq!(gemini_weekly.resets_at_epoch, Some(1790840606));

        let claude_weekly = result
            .windows
            .iter()
            .find(|w| w.label == "Weekly (Claude/GPT)")
            .expect("Claude/GPT weekly window");
        assert_eq!(claude_weekly.remaining, 100);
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

    #[test]
    fn parses_antigravity_cli_usage_format() {
        let json_str = r#"{
            "conversation_id": "",
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "id": "gemini-weekly",
                                    "window": "weekly",
                                    "remaining_fraction": 0.44,
                                    "reset_time": "2026-10-01T07:43:26Z"
                                },
                                {
                                    "id": "gemini-5h",
                                    "window": "5h",
                                    "remaining_fraction": 0.87,
                                    "reset_time": "2026-09-28T12:20:53Z"
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {
                                    "id": "3p-weekly",
                                    "window": "weekly",
                                    "remaining_fraction": 1.0,
                                    "reset_time": "2026-10-05T08:11:12Z"
                                }
                            ]
                        }
                    ]
                }
            }
        }"#;
        let body: Value = serde_json::from_str(json_str).unwrap();
        let result = parse_quota_summary(&body, None, "CLI".to_string());
        assert_eq!(result.status, ProviderStatus::Available);
        assert_eq!(result.windows.len(), 3);

        let g_weekly = result
            .windows
            .iter()
            .find(|w| w.label == "Gemini weekly")
            .unwrap();
        assert_eq!(g_weekly.remaining, 44);
        assert_eq!(g_weekly.wtype, WindowType::Weekly);

        let g_5h = result
            .windows
            .iter()
            .find(|w| w.label == "Gemini 5-hour")
            .unwrap();
        assert_eq!(g_5h.remaining, 87);
        assert_eq!(g_5h.wtype, WindowType::FiveHours);

        let c_weekly = result
            .windows
            .iter()
            .find(|w| w.label == "Weekly (Claude/GPT)")
            .unwrap();
        assert_eq!(c_weekly.remaining, 100);
        assert_eq!(c_weekly.wtype, WindowType::Weekly);
    }

    #[test]
    fn separates_argon_from_gemini_weekly_in_cache_and_cli() {
        let cache_json = r#"{
            "product": "antigravity",
            "plan_tier": "Google AI Pro",
            "quota": {
                "3p-5h": {"remaining_fraction": 1.0, "reset_time": "2026-11-21T17:24:47Z"},
                "3p-weekly": {"remaining_fraction": 0.35, "reset_time": "2026-11-26T14:42:28Z"},
                "gemini-5h": {"remaining_fraction": 0.99, "reset_time": "2026-11-21T13:52:27Z"},
                "gemini-argon-wtu-weekly": {"remaining_fraction": 1.0, "reset_time": "2026-11-28T12:24:47Z"},
                "gemini-weekly": {"remaining_fraction": 0.42, "reset_time": "2026-11-28T08:52:27Z"}
            }
        }"#;
        let cache_body: Value = serde_json::from_str(cache_json).unwrap();
        let cache_res = parse_quota_summary(&cache_body, None, "Cache".to_string());
        assert_eq!(cache_res.plan, Some("Google AI Pro".to_string()));
        assert_eq!(cache_res.windows.len(), 5);
        assert_eq!(cache_res.windows[0].label, "Gemini 5-hour");
        assert_eq!(cache_res.windows[1].label, "Gemini weekly");
        assert_eq!(cache_res.windows[1].remaining, 42);
        assert_eq!(cache_res.windows[2].label, "5-hour (Claude/GPT)");
        assert_eq!(cache_res.windows[3].label, "Weekly (Claude/GPT)");
        assert_eq!(cache_res.windows[3].remaining, 35);
        assert_eq!(cache_res.windows[4].label, "Weekly (Gemini 4 Argon)");
        assert_eq!(cache_res.windows[4].remaining, 100);

        let cli_json = r#"{
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.42, "reset_time": "2026-11-28T08:52:27Z"},
                                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.99, "reset_time": "2026-11-21T13:52:27Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.35, "reset_time": "2026-11-26T14:42:28Z"},
                                {"id": "3p-5h", "window": "5h", "remaining_fraction": 1.0, "reset_time": "2026-11-21T17:24:47Z"}
                            ]
                        },
                        {
                            "name": "Gemini 4 Argon",
                            "buckets": [
                                {"id": "gemini-argon-wtu-weekly", "window": "weekly", "remaining_fraction": 1.0, "reset_time": "2026-11-28T12:24:47Z"}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let cli_body: Value = serde_json::from_str(cli_json).unwrap();
        let cli_res = parse_quota_summary(&cli_body, None, "CLI".to_string());
        assert_eq!(cli_res.windows.len(), 5);
        assert_eq!(cli_res.windows[1].label, "Gemini weekly");
        assert_eq!(cli_res.windows[1].remaining, 42);
        assert_eq!(cli_res.windows[4].label, "Weekly (Gemini 4 Argon)");
        assert_eq!(cli_res.windows[4].remaining, 100);
    }

    #[test]
    fn parses_antigravity_statusline_quota_format() {
        let json_str = r#"{
            "product": "antigravity",
            "plan_tier": "Google AI Pro",
            "quota": {
                "gemini-5h": {
                    "remaining_fraction": 0.96,
                    "reset_time": "2026-09-28T12:20:53Z",
                    "reset_in_seconds": 16021
                },
                "gemini-weekly": {
                    "remaining_fraction": 0.46,
                    "reset_time": "2026-10-01T07:43:26Z",
                    "reset_in_seconds": 258574
                },
                "3p-5h": {
                    "remaining_fraction": 1.0,
                    "reset_time": "2026-09-28T12:46:17Z",
                    "reset_in_seconds": 17545
                }
            }
        }"#;
        let body: Value = serde_json::from_str(json_str).unwrap();
        let result = parse_quota_summary(&body, None, "Cache".to_string());
        assert_eq!(result.status, ProviderStatus::Available);
        assert_eq!(result.plan, Some("Google AI Pro".to_string()));
        assert_eq!(result.windows.len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn kill_running_probes_kills_registered_groups() {
        let mut child = Command::new("sh")
            .args(["-c", "sleep 30 & wait"])
            .process_group(0)
            .spawn()
            .expect("spawn sh");
        let group = ProbeGroup::register(child.id() as libc::pid_t);

        kill_running_probes();
        let status = child.wait().expect("wait sh");
        assert!(!status.success());

        drop(group);
        assert!(
            !RUNNING_PROBES
                .lock()
                .unwrap()
                .contains(&(child.id() as libc::pid_t))
        );
    }
}
