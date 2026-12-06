use std::path::{Path, PathBuf};

pub fn firefox_profile_roots() -> Vec<PathBuf> {
    firefox_profile_roots_for(dirs::home_dir().as_deref(), dirs::config_dir().as_deref())
}

#[allow(unused_variables)]
fn firefox_profile_roots_for(home: Option<&Path>, config_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();

    #[cfg(target_os = "linux")]
    if let Some(home) = home {
        roots.push(home.join(".mozilla/firefox"));
        roots.push(home.join("snap/firefox/common/.mozilla/firefox"));
        roots.push(home.join(".var/app/org.mozilla.firefox/.mozilla/firefox"));
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = home {
        roots.push(home.join("Library/Application Support/Firefox/Profiles"));
    }

    #[cfg(target_os = "windows")]
    if let Some(config) = config_dir {
        roots.push(config.join("Mozilla/Firefox/Profiles"));
    }

    roots
}

pub fn chrome_cookie_paths() -> Vec<(PathBuf, Option<PathBuf>)> {
    chrome_cookie_paths_for(
        dirs::home_dir().as_deref(),
        dirs::data_local_dir().as_deref(),
    )
}

#[allow(unused_variables)]
fn chrome_cookie_paths_for(
    home: Option<&Path>,
    local_data_dir: Option<&Path>,
) -> Vec<(PathBuf, Option<PathBuf>)> {
    let mut paths = Vec::new();

    #[cfg(target_os = "linux")]
    if let Some(home) = home {
        let profile = home.join(".config/google-chrome/Default");
        paths.push((profile.join("Network/Cookies"), None));
        paths.push((profile.join("Cookies"), None));
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = home {
        let profile = home.join("Library/Application Support/Google/Chrome/Default");
        paths.push((profile.join("Network/Cookies"), None));
        paths.push((profile.join("Cookies"), None));
    }

    #[cfg(target_os = "windows")]
    if let Some(local_data) = local_data_dir {
        let user_data = local_data.join("Google/Chrome/User Data");
        let local_state = Some(user_data.join("Local State"));
        paths.push((
            user_data.join("Default/Network/Cookies"),
            local_state.clone(),
        ));
        paths.push((user_data.join("Default/Cookies"), local_state));
    }

    paths
}

pub fn opencode_data_file(filename: &str) -> Option<PathBuf> {
    opencode_data_candidates(
        filename,
        dirs::home_dir().as_deref(),
        dirs::data_local_dir().as_deref(),
        dirs::data_dir().as_deref(),
    )
    .into_iter()
    .find(|path| path.exists())
}

fn opencode_data_candidates(
    filename: &str,
    home: Option<&Path>,
    data_local_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".local/share/opencode").join(filename));
    }
    if let Some(local) = data_local_dir {
        candidates.push(local.join("opencode").join(filename));
    }
    if let Some(data) = data_dir {
        candidates.push(data.join("opencode").join(filename));
    }
    candidates
}

pub fn app_config_file(rel_path: &str) -> Option<PathBuf> {
    app_config_candidates(
        rel_path,
        dirs::home_dir().as_deref(),
        dirs::config_dir().as_deref(),
    )
    .into_iter()
    .find(|path| path.exists())
}

fn app_config_candidates(
    rel_path: &str,
    home: Option<&Path>,
    config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".config").join(rel_path));
    }
    if let Some(config) = config_dir {
        candidates.push(config.join(rel_path));
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_data_candidates_include_home_local_and_roaming() {
        let home = Path::new("/tmp/home");
        let local = Path::new("/tmp/local");
        let roaming = Path::new("/tmp/roaming");

        let candidates =
            opencode_data_candidates("opencode.db", Some(home), Some(local), Some(roaming));
        assert_eq!(candidates.len(), 3);
        assert_eq!(
            candidates[0],
            home.join(".local/share/opencode/opencode.db")
        );
        assert_eq!(candidates[1], local.join("opencode/opencode.db"));
        assert_eq!(candidates[2], roaming.join("opencode/opencode.db"));
    }

    #[test]
    fn app_config_candidates_include_dot_config_and_os_config_dir() {
        let home = Path::new("/tmp/home");
        let config = Path::new("/tmp/config");

        let candidates = app_config_candidates("ollama-usage/session", Some(home), Some(config));
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0], home.join(".config/ollama-usage/session"));
        assert_eq!(candidates[1], config.join("ollama-usage/session"));
    }

    #[test]
    fn firefox_and_chrome_roots_are_resolved_for_current_os() {
        let home = Path::new("/tmp/home");
        let config = Path::new("/tmp/config");
        let local = Path::new("/tmp/local");

        let ff = firefox_profile_roots_for(Some(home), Some(config));
        let chrome = chrome_cookie_paths_for(Some(home), Some(local));
        assert!(!ff.is_empty());
        assert!(!chrome.is_empty());
    }
}
