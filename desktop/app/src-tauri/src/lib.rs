mod settings;
mod tray_icon;

use remaining::account_cmd::{self, AccountAction};
use remaining::engine::FetchOptions;
use remaining::engine::accounts;
use remaining::engine::registry;
use remaining::engine::snapshot::ProviderId;
use remaining::output::json::results_json;
use serde::Serialize;
use settings::{DesktopSettings, load_settings, save_settings};
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, Position, State, WindowEvent};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_positioner::{Position as TrayPosition, WindowExt as _};
use tokio::sync::{Mutex, RwLock};

const TRAY_ID: &str = "remaining-tray";

#[derive(Debug, Clone, Default, Serialize)]
pub struct SnapshotCache {
    pub providers: Vec<serde_json::Value>,
    pub refreshing: bool,
    pub last_error: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountSummary {
    pub provider: String,
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DesktopStatePayload {
    pub settings: DesktopSettings,
    pub cache: SnapshotCache,
    pub accounts: Vec<AccountSummary>,
    pub platform: &'static str,
}

pub struct AppState {
    pub settings: RwLock<DesktopSettings>,
    pub cache: RwLock<SnapshotCache>,
    pub refresh_lock: Mutex<()>,
    pub auth_code_tx: Mutex<Option<std::sync::mpsc::Sender<String>>>,
}

impl AppState {
    fn new(settings: DesktopSettings) -> Self {
        Self {
            settings: RwLock::new(settings),
            cache: RwLock::new(SnapshotCache::default()),
            refresh_lock: Mutex::new(()),
            auth_code_tx: Mutex::new(None),
        }
    }
}

fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

fn active_provider_json<'a>(
    providers: &'a [serde_json::Value],
    panel_id: &str,
) -> Option<&'a serde_json::Value> {
    providers
        .iter()
        .find(|p| p.get("key").and_then(|v| v.as_str()) == Some(panel_id))
        .or_else(|| {
            providers
                .iter()
                .find(|p| p.get("provider").and_then(|v| v.as_str()) == Some(panel_id))
        })
        .or_else(|| {
            providers
                .iter()
                .find(|p| p.get("provider").and_then(|v| v.as_str()) == Some("codex"))
        })
        .or_else(|| providers.first())
}

fn extract_remaining_percent(window: &serde_json::Value) -> Option<f64> {
    window
        .get("remaining_percent")
        .and_then(|v| v.as_f64())
        .map(|v| v.clamp(0.0, 100.0))
}

fn window_by_type<'a>(provider: &'a serde_json::Value, wtype: &str) -> Option<&'a serde_json::Value> {
    provider
        .get("windows")
        .and_then(|w| w.as_array())?
        .iter()
        .find(|w| w.get("type").and_then(|v| v.as_str()) == Some(wtype))
}

fn clean_provider_name(provider: &serde_json::Value) -> String {
    if provider.get("provider").and_then(|v| v.as_str()) == Some("ollama") {
        return "Ollama Cloud".to_string();
    }
    let raw = provider
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Usage");
    match raw.find(" (") {
        Some(idx) if raw.ends_with(')') => raw[..idx].trim().to_string(),
        _ => raw.to_string(),
    }
}

fn format_summary_line(
    provider: Option<&serde_json::Value>,
    settings: &DesktopSettings,
) -> String {
    let Some(provider) = provider else {
        return "Remaining".to_string();
    };
    let key = provider
        .get("key")
        .and_then(|v| v.as_str())
        .or_else(|| provider.get("provider").and_then(|v| v.as_str()))
        .unwrap_or("");
    let base_name = clean_provider_name(provider);
    let custom = settings
        .custom_labels
        .get(key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let name = if let Some(label) = custom {
        label.to_string()
    } else if let Some(acct) = provider
        .get("account")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        let short = acct.split('@').next().unwrap_or(acct);
        format!("{} ({})", base_name, short)
    } else {
        base_name
    };
    if provider.get("error").is_some_and(|e| !e.is_null()) {
        return format!("{} ?", name);
    }

    let five = window_by_type(provider, "5h").and_then(extract_remaining_percent);
    let weekly = window_by_type(provider, "weekly").and_then(extract_remaining_percent);

    let mut parts = Vec::new();
    if let Some(p) = five {
        parts.push(format!("5h {}%", p.round() as i64));
    }
    if let Some(p) = weekly {
        parts.push(format!("W {}%", p.round() as i64));
    }
    if !parts.is_empty() {
        return format!("{} {}", name, parts.join(" | "));
    }
    if let Some(first) = provider
        .get("windows")
        .and_then(|w| w.as_array())
        .and_then(|arr| arr.first())
        .and_then(extract_remaining_percent)
    {
        return format!("{} {}%", name, first.round() as i64);
    }
    format!("{} N/A", name)
}

fn sync_tray_visuals(app: &AppHandle, settings: &DesktopSettings, cache: &SnapshotCache) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let active = active_provider_json(&cache.providers, &settings.panel_provider);
    let first_window = active
        .and_then(|p| p.get("windows"))
        .and_then(|w| w.as_array())
        .and_then(|arr| arr.first());
    let primary = active
        .and_then(|p| window_by_type(p, "5h"))
        .or(first_window)
        .and_then(extract_remaining_percent);
    let secondary = active
        .and_then(|p| window_by_type(p, "weekly"))
        .and_then(extract_remaining_percent);

    let icon = tray_icon::render_tray_icon(primary, secondary, settings.show_tray_gauge);
    let _ = tray.set_icon(Some(icon));

    let summary = format_summary_line(active, settings);
    if settings.show_tray_tooltip {
        let tooltip = if let Some(updated) = cache.updated_at.as_deref() {
            format!("{} · Updated {}", summary, updated)
        } else {
            summary.clone()
        };
        let _ = tray.set_tooltip(Some(tooltip));
    } else {
        let _ = tray.set_tooltip(Some("Remaining"));
    }

    #[cfg(target_os = "macos")]
    {
        if settings.show_menubar_text {
            let _ = tray.set_title(Some(&summary));
        } else {
            let _ = tray.set_title(Some(""));
        }
    }
}

fn sync_widget_window(app: &AppHandle, settings: &DesktopSettings) {
    let Some(widget) = app.get_webview_window("widget") else {
        return;
    };
    if settings.show_floating_widget {
        if let Some((x, y)) = settings.widget_position {
            let _ = widget.set_position(Position::Physical(PhysicalPosition { x, y }));
        }
        let _ = widget.show();
    } else {
        let _ = widget.hide();
    }
}

fn sync_autostart(app: &AppHandle, enabled: bool) {
    let manager = app.autolaunch();
    if enabled {
        let _ = manager.enable();
    } else {
        let _ = manager.disable();
    }
}

fn list_configured_accounts() -> Vec<AccountSummary> {
    let Ok((_, config)) = accounts::read_config_for_edit() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for id in [ProviderId::Claude, ProviderId::Antigravity] {
        for acct in accounts::configured_accounts(&config, id) {
            let Some(name) = acct.name.clone() else {
                continue;
            };
            let detail = match id {
                ProviderId::Antigravity => acct
                    .setting_path(&["home"])
                    .and_then(|home| remaining::providers::antigravity_account::signed_in_email(&home))
                    .unwrap_or_else(|| "managed account".to_string()),
                ProviderId::Claude => acct
                    .setting_path(&["config_dir", "configDir", "home"])
                    .map(|p| accounts::collapse_home(&p))
                    .unwrap_or_else(|| "managed account".to_string()),
                _ => "configured".to_string(),
            };
            out.push(AccountSummary {
                provider: id.as_str().to_string(),
                name,
                detail,
            });
        }
    }
    out
}

#[cfg(windows)]
fn find_remaining_cli() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "remaining.exe"
    } else {
        "remaining"
    };
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
        // Development layout: desktop/app/src-tauri/target/debug/remaining-desktop.exe -> ../../../../target/debug/remaining.exe
        for ancestor in current.ancestors().skip(1).take(6) {
            for profile in ["debug", "release"] {
                let candidate = ancestor.join("target").join(profile).join(exe_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        for rel in [".cargo/bin", ".local/bin"] {
            let candidate = home.join(rel).join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

async fn build_payload(state: &AppState) -> DesktopStatePayload {
    DesktopStatePayload {
        settings: state.settings.read().await.clone(),
        cache: state.cache.read().await.clone(),
        accounts: list_configured_accounts(),
        platform: current_platform(),
    }
}

async fn emit_state(app: &AppHandle, state: &AppState) {
    let payload = build_payload(state).await;
    sync_tray_visuals(app, &payload.settings, &payload.cache);
    let _ = app.emit("remaining:state", &payload);
}

async fn refresh_snapshots(app: &AppHandle, state: &AppState) -> DesktopStatePayload {
    let _guard = state.refresh_lock.lock().await;
    let settings = state.settings.read().await.clone();

    {
        let mut cache = state.cache.write().await;
        cache.refreshing = true;
        cache.last_error = None;
    }
    emit_state(app, state).await;

    let specs = settings.enabled_providers.clone();
    let provider_ids = registry::provider_ids_from_specs(&specs);
    let options = FetchOptions::new(
        15,
        settings.allow_browser_cookies,
        settings.allow_custom_endpoints,
    )
    .with_refresh_ambient_tokens(settings.auto_refresh_claude);
    let results = remaining::engine::fetch_all(&provider_ids, &options).await;
    let json_val = results_json(&results);
    let providers = json_val.as_array().cloned().unwrap_or_default();
    let now_str = chrono::Local::now().format("%H:%M:%S").to_string();

    {
        let mut cache = state.cache.write().await;
        cache.providers = providers;
        cache.refreshing = false;
        cache.last_error = None;
        cache.updated_at = Some(now_str);
    }

    let payload = build_payload(state).await;
    sync_tray_visuals(app, &payload.settings, &payload.cache);
    let _ = app.emit("remaining:state", &payload);
    payload
}

fn toggle_main_flyout(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }

    #[cfg(target_os = "macos")]
    let _ = window.move_window(TrayPosition::TrayBottomCenter);
    #[cfg(not(target_os = "macos"))]
    let _ = window.move_window(TrayPosition::TrayCenter);

    let _ = window.show();
    let _ = window.set_focus();
}

#[tauri::command]
async fn get_state(state: State<'_, Arc<AppState>>) -> Result<DesktopStatePayload, String> {
    Ok(build_payload(&state).await)
}

#[tauri::command]
async fn refresh_now(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<DesktopStatePayload, String> {
    Ok(refresh_snapshots(&app, &state).await)
}

#[tauri::command]
async fn update_settings(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mut new_settings: DesktopSettings,
) -> Result<DesktopStatePayload, String> {
    new_settings.normalize();
    let prev = state.settings.read().await.clone();
    save_settings(&new_settings)?;

    {
        let mut guard = state.settings.write().await;
        *guard = new_settings.clone();
    }

    if prev.launch_at_login != new_settings.launch_at_login {
        sync_autostart(&app, new_settings.launch_at_login);
    }
    sync_widget_window(&app, &new_settings);

    let needs_refetch = prev.enabled_providers != new_settings.enabled_providers
        || prev.allow_browser_cookies != new_settings.allow_browser_cookies
        || prev.allow_custom_endpoints != new_settings.allow_custom_endpoints
        || prev.auto_refresh_claude != new_settings.auto_refresh_claude;

    if needs_refetch {
        Ok(refresh_snapshots(&app, &state).await)
    } else {
        let payload = build_payload(&state).await;
        sync_tray_visuals(&app, &payload.settings, &payload.cache);
        let _ = app.emit("remaining:state", &payload);
        Ok(payload)
    }
}

#[tauri::command]
async fn save_widget_position(
    state: State<'_, Arc<AppState>>,
    x: i32,
    y: i32,
) -> Result<(), String> {
    let mut guard = state.settings.write().await;
    guard.widget_position = Some((x, y));
    save_settings(&guard)
}

#[tauri::command]
async fn open_main_flyout(app: AppHandle) -> Result<(), String> {
    toggle_main_flyout(&app);
    Ok(())
}

#[tauri::command]
async fn hide_main_flyout(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountLabelPlan {
    account_name: Option<String>,
    custom_label: Option<String>,
}

fn is_valid_account_slug(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn slugify_account_name(text: &str) -> Option<String> {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if c == '_' {
            slug.push('_');
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let trimmed: String = slug
        .trim_end_matches('-')
        .chars()
        .take(32)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string();
    if is_valid_account_slug(&trimmed) {
        Some(trimmed)
    } else {
        None
    }
}

fn unique_account_slug(base: &str, existing: &[String]) -> String {
    if !existing.iter().any(|name| name == base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{}-{}", base, n))
        .find(|candidate| !existing.iter().any(|name| name == candidate))
        .unwrap()
}

fn plan_account_label(raw: Option<&str>, existing_names: &[String]) -> AccountLabelPlan {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return AccountLabelPlan {
            account_name: None,
            custom_label: None,
        };
    };

    let lowered = trimmed.to_ascii_lowercase();
    if is_valid_account_slug(&lowered) {
        return AccountLabelPlan {
            account_name: Some(lowered),
            custom_label: None,
        };
    }

    let display_label: String = trimmed.chars().take(32).collect();
    let account_name =
        slugify_account_name(trimmed).map(|base| unique_account_slug(&base, existing_names));
    AccountLabelPlan {
        account_name,
        custom_label: Some(display_label),
    }
}

fn configured_account_names(id: ProviderId) -> Vec<String> {
    let Ok((_, config)) = accounts::read_config_for_edit() else {
        return Vec::new();
    };
    accounts::configured_accounts(&config, id)
        .into_iter()
        .filter_map(|account| account.name)
        .collect()
}

#[tauri::command]
async fn add_account(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    provider: String,
    name: Option<String>,
) -> Result<DesktopStatePayload, String> {
    let provider_norm = provider.trim().to_ascii_lowercase();
    let provider_id = match provider_norm.as_str() {
        "claude" => ProviderId::Claude,
        "antigravity" => ProviderId::Antigravity,
        _ => {
            return Err(
                "Only 'claude' and 'antigravity' support multi-account login".to_string(),
            );
        }
    };

    let before_names = configured_account_names(provider_id);
    let label_plan = plan_account_label(name.as_deref(), &before_names);

    let (auth_tx, auth_rx) = std::sync::mpsc::channel::<String>();
    {
        *state.auth_code_tx.lock().await = Some(auth_tx);
    }

    let provider_for_task = provider_norm.clone();
    let name_for_task = label_plan.account_name.clone();
    let task_result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        #[cfg(windows)]
        if let Some(cli_bin) = find_remaining_cli() {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            let mut cmd = std::process::Command::new(&cli_bin);
            cmd.args(["account", "add", &provider_for_task]);
            if let Some(ref n) = name_for_task {
                cmd.args(["--name", n]);
            }
            cmd.creation_flags(CREATE_NEW_CONSOLE);
            let status = cmd
                .status()
                .map_err(|error| format!("Could not launch login window: {}", error))?;
            if status.success() {
                return Ok(());
            }
            return Err(format!(
                "Account login did not complete (exit code {}). Make sure the {} CLI is installed.",
                status.code().unwrap_or(1),
                if provider_for_task == "antigravity" {
                    "agy"
                } else {
                    "claude"
                }
            ));
        }

        account_cmd::run_result_with_auth_code(
            AccountAction::Add {
                provider: provider_for_task,
                name: name_for_task,
                login_args: Vec::new(),
            },
            Some(auth_rx),
        )
    })
    .await;

    {
        *state.auth_code_tx.lock().await = None;
    }

    task_result.map_err(|error| format!("Account login task failed: {}", error))??;

    let added_name = configured_account_names(provider_id)
        .into_iter()
        .find(|n| !before_names.contains(n));

    {
        let mut settings = state.settings.write().await;
        let mut changed = false;
        if !settings.enabled_providers.contains(&provider_norm) {
            settings.enabled_providers.push(provider_norm.clone());
            changed = true;
        }
        if let (Some(added), Some(label)) = (added_name, label_plan.custom_label) {
            settings
                .custom_labels
                .insert(format!("{}:{}", provider_norm, added), label);
            changed = true;
        }
        if changed {
            settings.normalize();
            let _ = save_settings(&settings);
        }
    }

    Ok(refresh_snapshots(&app, &state).await)
}

#[tauri::command]
async fn submit_auth_code(state: State<'_, Arc<AppState>>, code: String) -> Result<(), String> {
    let trimmed = code.trim().to_string();
    if trimmed.is_empty() {
        return Err("Please paste the authorization code from your browser.".to_string());
    }
    let guard = state.auth_code_tx.lock().await;
    let Some(tx) = guard.as_ref() else {
        return Err("No active login is waiting for a code. Try clicking + Add again.".to_string());
    };
    tx.send(trimmed)
        .map_err(|_| "Login already ended. Please click + Add Antigravity again.".to_string())
}

#[tauri::command]
async fn remove_account(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    provider: String,
    name: String,
) -> Result<DesktopStatePayload, String> {
    let provider_norm = provider.trim().to_ascii_lowercase();
    let name_clean = name.trim().to_string();
    let provider_for_task = provider_norm.clone();
    let name_for_task = name_clean.clone();
    tokio::task::spawn_blocking(move || {
        account_cmd::run_result(AccountAction::Remove {
            provider: provider_for_task,
            name: name_for_task,
            keep_files: false,
        })
    })
    .await
    .map_err(|error| format!("Remove account task failed: {}", error))??;

    {
        let mut settings = state.settings.write().await;
        let key = format!("{}:{}", provider_norm, name_clean);
        if settings.custom_labels.remove(&key).is_some() {
            let _ = save_settings(&settings);
        }
    }

    Ok(refresh_snapshots(&app, &state).await)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let initial_settings = load_settings();
    let state = Arc::new(AppState::new(initial_settings.clone()));

    tauri::Builder::default()
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            get_state,
            refresh_now,
            update_settings,
            save_widget_position,
            open_main_flyout,
            hide_main_flyout,
            add_account,
            submit_auth_code,
            remove_account,
        ])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let open_item = MenuItem::with_id(app, "open", "Open Remaining", true, None::<&str>)?;
            let refresh_item =
                MenuItem::with_id(app, "refresh", "Refresh Now", true, None::<&str>)?;
            let widget_item = MenuItem::with_id(
                app,
                "toggle_widget",
                "Toggle Floating Widget",
                true,
                None::<&str>,
            )?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &refresh_item, &widget_item, &quit_item])?;

            let initial_icon = tray_icon::render_tray_icon(
                None,
                None,
                initial_settings.show_tray_gauge,
            );

            let _tray = TrayIconBuilder::with_id(TRAY_ID)
                .icon(initial_icon)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("Remaining")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => toggle_main_flyout(app),
                    "refresh" => {
                        let app_handle = app.clone();
                        let state = app.state::<Arc<AppState>>().inner().clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = refresh_snapshots(&app_handle, &state).await;
                        });
                    }
                    "toggle_widget" => {
                        let app_handle = app.clone();
                        let state = app.state::<Arc<AppState>>().inner().clone();
                        tauri::async_runtime::spawn(async move {
                            let mut next = state.settings.read().await.clone();
                            next.show_floating_widget = !next.show_floating_widget;
                            if save_settings(&next).is_ok() {
                                *state.settings.write().await = next.clone();
                                sync_widget_window(&app_handle, &next);
                                emit_state(&app_handle, &state).await;
                            }
                        });
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    tauri_plugin_positioner::on_tray_event(tray.app_handle(), &event);
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_main_flyout(tray.app_handle());
                    }
                })
                .build(app)?;

            if let Some(main_window) = app.get_webview_window("main") {
                let win_clone = main_window.clone();
                main_window.on_window_event(move |event| {
                    if let WindowEvent::Focused(false) = event {
                        let _ = win_clone.hide();
                    }
                });
            }

            sync_widget_window(app.handle(), &initial_settings);
            sync_autostart(app.handle(), initial_settings.launch_at_login);

            let app_handle = app.handle().clone();
            let state_clone = state.clone();
            tauri::async_runtime::spawn(async move {
                let _ = refresh_snapshots(&app_handle, &state_clone).await;
                loop {
                    let secs = state_clone.settings.read().await.refresh_interval_secs;
                    tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
                    let _ = refresh_snapshots(&app_handle, &state_clone).await;
                }
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running remaining desktop application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_blank_label_leaves_name_and_label_empty() {
        assert_eq!(
            plan_account_label(None, &[]),
            AccountLabelPlan {
                account_name: None,
                custom_label: None,
            }
        );
        assert_eq!(
            plan_account_label(Some("   "), &[]),
            AccountLabelPlan {
                account_name: None,
                custom_label: None,
            }
        );
    }

    #[test]
    fn ascii_slug_and_uppercase_normalize_without_custom_label() {
        assert_eq!(
            plan_account_label(Some("work"), &[]),
            AccountLabelPlan {
                account_name: Some("work".to_string()),
                custom_label: None,
            }
        );
        assert_eq!(
            plan_account_label(Some("Work_2"), &[]),
            AccountLabelPlan {
                account_name: Some("work_2".to_string()),
                custom_label: None,
            }
        );
    }

    #[test]
    fn freeform_and_non_ascii_labels_are_accepted() {
        assert_eq!(
            plan_account_label(Some("My Work"), &[]),
            AccountLabelPlan {
                account_name: Some("my-work".to_string()),
                custom_label: Some("My Work".to_string()),
            }
        );
        assert_eq!(
            plan_account_label(Some("회사"), &[]),
            AccountLabelPlan {
                account_name: None,
                custom_label: Some("회사".to_string()),
            }
        );
        assert_eq!(
            plan_account_label(Some("회사-2"), &[]),
            AccountLabelPlan {
                account_name: Some("2".to_string()),
                custom_label: Some("회사-2".to_string()),
            }
        );
        assert_eq!(
            plan_account_label(Some("user@gmail.com"), &[]),
            AccountLabelPlan {
                account_name: Some("user-gmail-com".to_string()),
                custom_label: Some("user@gmail.com".to_string()),
            }
        );
    }

    #[test]
    fn derived_slugs_avoid_collisions_and_path_traversal() {
        let existing = vec!["work".to_string()];
        assert_eq!(
            plan_account_label(Some("회사 (work)"), &existing),
            AccountLabelPlan {
                account_name: Some("work-2".to_string()),
                custom_label: Some("회사 (work)".to_string()),
            }
        );

        let traversal = plan_account_label(Some("../etc/passwd"), &[]);
        assert_eq!(traversal.account_name.as_deref(), Some("etc-passwd"));
        assert!(is_valid_account_slug(
            traversal.account_name.as_deref().unwrap()
        ));

        let long = "a ".repeat(40);
        let long_plan = plan_account_label(Some(&long), &[]);
        assert!(is_valid_account_slug(
            long_plan.account_name.as_deref().unwrap()
        ));
        assert!(long_plan.custom_label.unwrap().chars().count() <= 32);
    }
}
