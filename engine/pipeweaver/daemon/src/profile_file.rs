//! Mixyard: reading and writing the profile file without losing it.
//!
//! A profile that exists but cannot be read is moved aside before the daemon starts from the
//! default profile, so a later save cannot overwrite the user's routing. Saves write a synced
//! temporary file and rename it over the old one, so an interrupted save leaves either the old or
//! the new profile on disk.

use anyhow::{Context, Result};
use log::{error, info, warn};
use pipeweaver_profile::Profile;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Reads the profile at `path`. A missing file gives the default profile. A file that cannot be
/// opened or parsed is renamed to `<stem>.unreadable-<unix seconds>.json` first.
pub fn read_profile(path: &Path) -> Profile {
    let error = match File::open(path) {
        Ok(reader) => match serde_json::from_reader(reader) {
            Ok(profile) => return profile,
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => {
            warn!("[Profile] Not Found, using the default profile");
            return Profile::base_settings();
        }
        Err(e) => e.to_string(),
    };

    match keep_unreadable(path) {
        Ok(kept) => warn!(
            "[Profile] Unable to load ({}); kept it as {:?} and using the default profile",
            error, kept
        ),
        Err(e) => error!(
            "[Profile] Unable to load ({}) or move it aside ({}); using the default profile",
            error, e
        ),
    }
    Profile::base_settings()
}

fn keep_unreadable(path: &Path) -> Result<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("profile");
    let kept = path.with_file_name(format!("{stem}.unreadable-{seconds}.json"));
    if kept.exists() {
        anyhow::bail!("{:?} already exists", kept);
    }
    fs::rename(path, &kept).with_context(|| format!("renaming to {:?}", kept))?;
    Ok(kept)
}

/// Writes `profile` to `path` through a synced temporary file renamed over the old one.
pub fn write_profile(path: &Path, profile: &Profile) -> Result<()> {
    let mut tmp = path.to_path_buf();
    tmp.set_extension("tmp");

    let file = File::create(&tmp).with_context(|| format!("creating {:?}", tmp))?;
    serde_json::to_writer_pretty(&file, profile)?;
    file.sync_all()?;
    drop(file);

    // rename() replaces the old file in one step; never remove it first.
    fs::rename(&tmp, path).with_context(|| format!("renaming {:?} to {:?}", tmp, path))?;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(Err(e)) = dir.map(|d| File::open(d).and_then(|d| d.sync_all())) {
        warn!("[Profile] Unable to sync the profile directory: {}", e);
    }

    info!("[Profile] Saved");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mixyard-profile-test-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_unreadable_profile_is_kept_not_overwritten() {
        let dir = scratch_dir("unreadable");
        let path = dir.join("mixyard-profile.json");
        fs::write(&path, b"{ not json").unwrap();

        let profile = read_profile(&path);
        assert!(!path.exists(), "the unreadable profile was not moved aside");
        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(".unreadable-"))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0]).unwrap(), b"{ not json");

        // Saving the default profile now leaves the kept copy alone.
        write_profile(&path, &profile).unwrap();
        assert_eq!(fs::read(&kept[0]).unwrap(), b"{ not json");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_profile_gives_the_default_and_creates_nothing() {
        let dir = scratch_dir("missing");
        let path = dir.join("mixyard-profile.json");
        let _ = read_profile(&path);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_saved_profile_reads_back_and_leaves_no_temporary_file() {
        let dir = scratch_dir("roundtrip");
        let path = dir.join("mixyard-profile.json");
        let profile = Profile::base_settings();
        write_profile(&path, &profile).unwrap();
        write_profile(&path, &profile).unwrap();

        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, serde_json::to_value(&profile).unwrap());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
