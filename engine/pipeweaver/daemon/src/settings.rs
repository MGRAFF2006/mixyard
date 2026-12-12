use crate::{APP_DIRS_ID, APP_NAME_ID};
use anyhow::{Context, Result};
use directories::ProjectDirs;
use log::warn;
use pipeweaver_ipc::commands::GlobalSettings;
use std::fs::{File, create_dir_all};
use std::path::{Path, PathBuf};

pub fn load_settings() -> GlobalSettings {
    match File::open(get_settings_file()) {
        Ok(reader) => {
            let settings = serde_json::from_reader(reader);
            settings.unwrap_or_else(|e| {
                warn!(
                    "[Settings] Found, but unable to Load ({}), sending default",
                    e
                );
                GlobalSettings::default()
            })
        }
        Err(_) => {
            warn!("[Settings] Not Found, sending default");
            GlobalSettings::default()
        }
    }
}

fn get_settings_file() -> PathBuf {
    // We'll never get here if the project dir can't be found, that'll bail in main
    let dirs =
        ProjectDirs::from("io", "mixyard", APP_DIRS_ID).expect("Failed to get project directory");

    let config_dir = dirs.config_dir().to_path_buf();
    config_dir.join(format!("{}-settings.json", APP_NAME_ID))
}

pub fn check_settings_path(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_dir_all(parent).with_context(|| {
            format!(
                "Could not create config directory at {}",
                parent.to_string_lossy()
            )
        })?;
    }

    Ok(())
}
