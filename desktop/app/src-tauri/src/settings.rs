use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

const VALID_PROVIDERS: &[&str] = &[
    "codex",
    "claude",
    "antigravity",
    "devin",
    "zai",
    "ollama",
    "opencode-go",
    "minimax",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopSettings {
    pub panel_provider: String,
    pub enabled_providers: Vec<String>,
    pub show_tray_gauge: bool,
    pub show_menubar_text: bool,
    pub show_tray_tooltip: bool,
    pub show_floating_widget: bool,
    pub widget_position: Option<(i32, i32)>,
    pub allow_browser_cookies: bool,
    pub allow_custom_endpoints: bool,
    pub auto_refresh_claude: bool,
    pub launch_at_login: bool,
    pub refresh_interval_secs: u64,
    pub custom_labels: BTreeMap<String, String>,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            panel_provider: "codex".to_string(),
            enabled_providers: vec![
                "codex".to_string(),
                "zai".to_string(),
                "ollama".to_string(),
            ],
            show_tray_gauge: true,
            show_menubar_text: true,
            show_tray_tooltip: true,
            show_floating_widget: false,
            widget_position: None,
            allow_browser_cookies: true,
            allow_custom_endpoints: false,
            auto_refresh_claude: true,
            launch_at_login: false,
            refresh_interval_secs: 300,
            custom_labels: BTreeMap::new(),
        }
    }
}

impl DesktopSettings {
    pub fn normalize(&mut self) {
        let mut deduped = Vec::new();
        for id in &self.enabled_providers {
            if VALID_PROVIDERS.contains(&id.as_str()) && !deduped.contains(id) {
                deduped.push(id.clone());
            }
        }
        if deduped.is_empty() {
            deduped = Self::default().enabled_providers;
        }
        self.enabled_providers = deduped;

        let panel_base = self
            .panel_provider
            .split(':')
            .next()
            .unwrap_or(&self.panel_provider);
        if !self.enabled_providers.iter().any(|p| p == panel_base) {
            self.panel_provider = self.enabled_providers[0].clone();
        }

        self.refresh_interval_secs = self.refresh_interval_secs.clamp(30, 3600);
        self.custom_labels.retain(|k, v| {
            let trimmed = v.trim();
            !k.trim().is_empty() && !trimmed.is_empty()
        });
        for v in self.custom_labels.values_mut() {
            *v = v.trim().chars().take(32).collect();
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    let base = dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))?;
    Some(base.join("remaining").join("desktop.json"))
}

pub fn load_settings() -> DesktopSettings {
    let Some(path) = settings_path() else {
        return DesktopSettings::default();
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return DesktopSettings::default();
    };
    let mut settings: DesktopSettings = serde_json::from_str(&content).unwrap_or_default();
    settings.normalize();
    settings
}

pub fn save_settings(settings: &DesktopSettings) -> Result<(), String> {
    let path = settings_path()
        .ok_or_else(|| "Could not resolve desktop settings directory".to_string())?;
    let value = serde_json::to_value(settings)
        .map_err(|error| format!("Could not serialize desktop settings: {}", error))?;
    remaining::platform::fs::write_private_json_atomic(&path, &value)
}
