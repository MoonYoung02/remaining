use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

pub struct TemporaryFile(pub PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path)
}

#[allow(unused_variables)]
pub fn set_file_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
}

pub fn symlink_any(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if target.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

pub fn open_private_new_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

pub fn write_private_json_atomic(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Target file has no parent directory".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create parent directory: {}", error))?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("data.json");
    let temporary = parent.join(format!(
        ".{}.remaining-{}-{}",
        file_name,
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));

    let result = (|| {
        let mut file = open_private_new_file(&temporary)
            .map_err(|error| format!("Could not stage file: {}", error))?;
        let bytes = serde_json::to_vec_pretty(value)
            .map_err(|error| format!("Could not encode JSON: {}", error))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| format!("Could not write staged file: {}", error))?;
        drop(file);
        std::fs::rename(&temporary, path)
            .map_err(|error| format!("Could not replace target file: {}", error))
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

pub fn copy_to_temp_file(source: &Path, prefix: &str) -> Result<TemporaryFile, std::io::Error> {
    let mut input = File::open(source)?;
    for attempt in 0..16u32 {
        let filename = format!(
            "{}-{}-{}-{}",
            prefix,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            attempt
        );
        let path = std::env::temp_dir().join(filename);
        match open_private_new_file(&path) {
            Ok(mut output) => {
                if let Err(error) = std::io::copy(&mut input, &mut output) {
                    drop(output);
                    let _ = std::fs::remove_file(&path);
                    return Err(error);
                }
                drop(output);
                return Ok(TemporaryFile(path));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "Could not allocate unique temporary file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_private_json_atomic_creates_and_overwrites_file() {
        let dir = std::env::temp_dir().join(format!(
            "remaining-fs-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let target = dir.join("auth.json");

        let first = serde_json::json!({ "token": "first" });
        write_private_json_atomic(&target, &first).unwrap();
        let read_first: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(read_first, first);

        let second = serde_json::json!({ "token": "second" });
        write_private_json_atomic(&target, &second).unwrap();
        let read_second: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(read_second, second);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_to_temp_file_cleans_up_on_drop() {
        let dir = std::env::temp_dir().join(format!(
            "remaining-copy-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.db");
        std::fs::write(&source, b"sqlite-dummy").unwrap();

        let copied_path = {
            let temp = copy_to_temp_file(&source, "remaining-test-copy").unwrap();
            assert_eq!(std::fs::read(&temp.0).unwrap(), b"sqlite-dummy");
            temp.0.clone()
        };

        assert!(!copied_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
