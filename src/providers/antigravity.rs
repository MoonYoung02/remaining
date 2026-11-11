use crate::engine::FetchOptions;
use crate::engine::accounts::AccountContext;
use crate::engine::snapshot::{
    FetchSource, ProviderId, ProviderResult, ProviderStatus, QuotaWindow, WindowType,
};
use crate::utils::{find_home_file, read_home_file};
use regex_lite::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ANTIGRAVITY_RPC_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const CLOUDCODE_QUOTA_URL: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary";

const LIVE_QUOTA_CACHE_PATH: &str = "/tmp/agy_live_quota.json";

pub async fn fetch(options: &FetchOptions, account: &AccountContext) -> ProviderResult {
    let id = ProviderId::Antigravity;

    // 1. Try local cache (from active session statusline or recent CLI execution)
    if let Some(cached) = try_fetch_from_cache() {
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

    // 3. Try Antigravity CLI print mode (`agy --output-format json --print "/usage"`)
    if let Some(cli_res) = try_fetch_via_cli(*options.timeout).await {
        return cli_res;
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

fn try_fetch_from_cache() -> Option<ProviderResult> {
    let path = std::path::Path::new(LIVE_QUOTA_CACHE_PATH);
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let elapsed = modified.elapsed().ok()?;
    if elapsed > Duration::from_secs(120) {
        return None;
    }

    let content = std::fs::read_to_string(path).ok()?;
    let body: Value = serde_json::from_str(&content).ok()?;
    let parsed = parse_quota_summary(
        &body,
        Some("Antigravity".to_string()),
        "Antigravity Cache".to_string(),
    );

    if parsed.status == ProviderStatus::Available {
        Some(parsed)
    } else {
        None
    }
}

fn find_agy_binary() -> Option<PathBuf> {
    if let Some(p) = find_home_file(".local/bin/agy") {
        return Some(p);
    }
    if let Some(p) = find_home_file(".gemini/antigravity-cli/bin/agy") {
        return Some(p);
    }
    for dir in ["/usr/local/bin/agy", "/usr/bin/agy"] {
        let p = PathBuf::from(dir);
        if p.exists() {
            return Some(p);
        }
    }
    Some(PathBuf::from("agy"))
}

async fn try_fetch_via_cli(timeout: Duration) -> Option<ProviderResult> {
    let agy_bin = find_agy_binary()?;

    tokio::task::spawn_blocking(move || {
        let stdout = run_agy_usage(&agy_bin, timeout)?;

        let body: Value = serde_json::from_slice(&stdout).ok()?;
        let parsed = parse_quota_summary(
            &body,
            Some("Antigravity".to_string()),
            "Antigravity CLI".to_string(),
        );

        if parsed.status == ProviderStatus::Available {
            let _ = std::fs::write(LIVE_QUOTA_CACHE_PATH, &stdout);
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

/// Process groups of the agy probes that are still running. A probe kills its
/// group when it ends, but remaining itself can be stopped first (the GNOME
/// extension cancels a refresh, Ctrl+C); `kill_running_probes` covers that.
static RUNNING_PROBES: Mutex<Vec<libc::pid_t>> = Mutex::new(Vec::new());

/// Kills the process group of every agy probe still running. Called before
/// remaining exits on a signal, which skips the probes' own cleanup.
pub fn kill_running_probes() {
    let groups = match RUNNING_PROBES.lock() {
        Ok(groups) => groups.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    for pgid in groups {
        kill_group(pgid);
    }
}

fn kill_group(pgid: libc::pid_t) {
    // SAFETY: kill(2) with a negative pid only signals that process group.
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
    }
}

/// A running probe's process group: registered while it lives, killed and
/// unregistered when dropped, also on early returns and panics.
struct ProbeGroup(libc::pid_t);

impl ProbeGroup {
    fn register(pgid: libc::pid_t) -> Self {
        if let Ok(mut groups) = RUNNING_PROBES.lock() {
            groups.push(pgid);
        }
        ProbeGroup(pgid)
    }
}

impl Drop for ProbeGroup {
    fn drop(&mut self) {
        // agy leaves helpers in its group that would otherwise keep running
        // (and keep the stdout pipe open).
        kill_group(self.0);
        if let Ok(mut groups) = RUNNING_PROBES.lock() {
            groups.retain(|&pgid| pgid != self.0);
        }
    }
}

/// Runs `agy --print /usage` as a background probe and returns its stdout on
/// success. A logged-out agy opens a login page and waits for it, so the probe
/// gets a PATH whose `xdg-open` does nothing, and its whole process group is
/// killed once the probe is done or `timeout` passes. agy also gets SIGKILL if
/// remaining dies without cleaning up (SIGKILL from a watchdog): offline it
/// would otherwise wait for its login page forever.
fn run_agy_usage(agy_bin: &Path, timeout: Duration) -> Option<Vec<u8>> {
    let parent = std::process::id() as libc::pid_t;
    let mut command = Command::new(agy_bin);
    command
        .args(["--output-format", "json", "--print", "/usage"])
        .env(AGY_NESTED_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    // SAFETY: the closure runs between fork and exec and only makes
    // async-signal-safe calls. The death signal follows the spawning thread,
    // which stays in this function until agy is reaped.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // remaining died before prctl took effect.
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            Ok(())
        });
    }
    if let Some(path) = path_without_browser() {
        command.env("PATH", path);
    }

    let mut child = command.spawn().ok()?;
    let group = ProbeGroup::register(child.id() as libc::pid_t);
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

/// PATH with a directory in front whose `xdg-open` exits without opening
/// anything.
fn path_without_browser() -> Option<String> {
    const SCRIPT: &str =
        "#!/bin/sh\n# remaining: a background quota probe must not open a browser.\nexit 1\n";

    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("remaining").join("no-browser");
    let script = dir.join("xdg-open");

    if std::fs::read_to_string(&script).ok().as_deref() != Some(SCRIPT) {
        std::fs::create_dir_all(&dir).ok()?;
        let temporary = dir.join(format!(".xdg-open.{}", std::process::id()));
        std::fs::write(&temporary, SCRIPT).ok()?;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755)).ok()?;
        std::fs::rename(&temporary, &script).ok()?;
    }

    let inherited = std::env::var("PATH").unwrap_or_default();
    Some(format!("{}:{}", dir.display(), inherited))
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

    // `agy --print /usage` puts a TSV table in `response` and the structured
    // groups in `command.data`, so a string `response` is skipped.
    let root = body
        .get("response")
        .filter(|response| response.is_object())
        .or_else(|| body.get("command").and_then(|c| c.get("data")))
        .unwrap_or(body);

    let plan = plan.or_else(|| {
        body.get("plan_tier")
            .or_else(|| body.get("plan"))
            .and_then(Value::as_str)
            .map(|s| s.to_string())
    });

    let groups = root.get("groups").and_then(Value::as_array);

    if let Some(groups) = groups {
        for group in groups {
            let group_name = group
                .get("displayName")
                .or_else(|| group.get("display_name"))
                .or_else(|| group.get("name"))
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
                        .or_else(|| bucket.get("id"))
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
    } else if let Some(quota_map) = root.get("quota").and_then(Value::as_object) {
        for (bucket_id, bucket_val) in quota_map {
            let bucket_id_lower = bucket_id.to_ascii_lowercase();
            let group_prefix = if bucket_id_lower.contains("gemini") {
                "Gemini"
            } else if bucket_id_lower.contains("3p")
                || bucket_id_lower.contains("claude")
                || bucket_id_lower.contains("gpt")
            {
                "Claude/GPT"
            } else {
                "Model"
            };

            let (wtype, window_suffix) = if bucket_id_lower.contains("5h") {
                (WindowType::FiveHours, "5-hour")
            } else if bucket_id_lower.contains("weekly") {
                (WindowType::Weekly, "weekly")
            } else if bucket_id_lower.contains("monthly") {
                (WindowType::Monthly, "monthly")
            } else {
                (WindowType::Other, "quota")
            };

            let label = format!("{} {}", group_prefix, window_suffix);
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

    // Prioritize Gemini models first (so GNOME panel indicator displays Gemini by default)
    // and sort 5-hour limit before weekly limit.
    windows.sort_by_key(|w| {
        let is_gemini = w.label.to_ascii_lowercase().contains("gemini");
        let type_order = match w.wtype {
            WindowType::FiveHours => 0,
            WindowType::Daily => 1,
            WindowType::Weekly => 2,
            WindowType::Monthly => 3,
            _ => 4,
        };
        (!is_gemini, type_order)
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
            .find(|w| w.label == "Claude/GPT weekly")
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
            .find(|w| w.label == "Claude/GPT weekly")
            .unwrap();
        assert_eq!(c_weekly.remaining, 100);
        assert_eq!(c_weekly.wtype, WindowType::Weekly);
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
