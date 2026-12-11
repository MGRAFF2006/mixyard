//! Mixyard: reading and writing the profile file without losing it.
//!
//! A profile that exists but cannot be read is moved aside before the daemon starts from the
//! default profile, so a later save cannot overwrite the user's routing. Saves write a synced
//! temporary file and rename it over the old one, so an interrupted save leaves either the old or
//! the new profile on disk. A crash during a save can leave a `<profile>.tmp-<pid>-<n>` file
//! behind; nothing removes it automatically. A profile that is a symlink is replaced by a regular
//! file on the first save; the file it pointed to is left as it was.

use anyhow::{Context, Result, bail};
use log::{info, warn};
use pipeweaver_profile::Profile;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Reads the profile at `path`. A missing file gives the default profile. Anything else at `path`
/// that cannot be opened or parsed (including a symlink to a missing target) is first preserved as `<stem>.unreadable-<unix seconds>[-<n>].json`; if that
/// fails, this returns an error and the caller must not save over `path`.
pub fn read_profile(path: &Path) -> Result<Profile> {
    let error = match File::open(path) {
        Ok(reader) => match serde_json::from_reader(reader) {
            Ok(profile) => return Ok(profile),
            Err(e) => e.to_string(),
        },
        // Only a missing directory entry means "no profile"; a dangling symlink is kept.
        Err(e) if e.kind() == ErrorKind::NotFound && fs::symlink_metadata(path).is_err() => {
            warn!("[Profile] Not Found, using the default profile");
            return Ok(Profile::base_settings());
        }
        Err(e) => e.to_string(),
    };

    let kept = keep_unreadable(path)
        .with_context(|| format!("unable to load the profile ({error}) or keep a copy of it"))?;
    warn!(
        "[Profile] Unable to load ({}); kept it as {:?} and using the default profile",
        error, kept
    );
    Ok(Profile::base_settings())
}

/// Moves `path` to a new, unused name next to it. hard_link() never replaces an existing file,
/// so an earlier copy cannot be overwritten.
fn keep_unreadable(path: &Path) -> Result<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("profile");
    for n in 0..100 {
        let suffix = if n == 0 {
            format!("{seconds}")
        } else {
            format!("{seconds}-{n}")
        };
        let kept = path.with_file_name(format!("{stem}.unreadable-{suffix}.json"));
        match fs::hard_link(path, &kept) {
            Ok(()) => {
                fs::remove_file(path).with_context(|| format!("removing {:?}", path))?;
                return Ok(kept);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("linking {:?}", kept)),
        }
    }
    bail!("no free name for a copy of {:?}", path)
}

/// Writes `profile` to `path` through a synced temporary file renamed over the old one.
pub fn write_profile(path: &Path, profile: &Profile) -> Result<()> {
    let (file, tmp) = create_temporary(path)?;
    if let Err(e) = write_and_rename(file, &tmp, path, profile) {
        // The temporary file was created by this call (create_new), so removing it is safe.
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(Err(e)) = dir.map(|d| File::open(d).and_then(|d| d.sync_all())) {
        warn!("[Profile] Unable to sync the profile directory: {}", e);
    }

    info!("[Profile] Saved");
    Ok(())
}

fn write_and_rename(file: File, tmp: &Path, path: &Path, profile: &Profile) -> Result<()> {
    serde_json::to_writer_pretty(&file, profile)?;
    file.sync_all()?;
    drop(file);
    // rename() replaces the old file in one step; never remove it first.
    fs::rename(tmp, path).with_context(|| format!("renaming {:?} to {:?}", tmp, path))
}

/// Creates a new temporary file next to `path`. create_new (O_EXCL) never follows a symlink and
/// never reuses an existing name, and nothing that already exists is removed: whatever is at a
/// name this would like to use (a leftover file, or something a symlinked profile points to)
/// stays as it is.
fn create_temporary(path: &Path) -> Result<(File, PathBuf)> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("profile");
    for n in 0..100 {
        let tmp = path.with_file_name(format!("{name}.tmp-{}-{n}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(file) => return Ok((file, tmp)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {:?}", tmp)),
        }
    }
    bail!("no free temporary name next to {:?}", path)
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

        let profile = read_profile(&path).unwrap();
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
    fn an_earlier_copy_is_never_overwritten() {
        let dir = scratch_dir("collision");
        let path = dir.join("mixyard-profile.json");
        fs::write(&path, b"second").unwrap();
        // Occupy every name this second (and the next) could use first.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        for s in [now, now + 1] {
            fs::write(
                dir.join(format!("mixyard-profile.unreadable-{s}.json")),
                b"first",
            )
            .unwrap();
        }

        read_profile(&path).unwrap();
        let mut contents: Vec<Vec<u8>> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| fs::read(e.unwrap().path()).unwrap())
            .collect();
        contents.sort();
        assert_eq!(
            contents,
            vec![b"first".to_vec(), b"first".to_vec(), b"second".to_vec()]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_profile_that_cannot_be_kept_is_an_error() {
        // Permissions do not stop root, so this case needs an ordinary user.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = scratch_dir("readonly");
        let path = dir.join("mixyard-profile.json");
        fs::write(&path, b"{ not json").unwrap();
        let mut perms = fs::metadata(&dir).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o500);
        fs::set_permissions(&dir, perms).unwrap();

        let result = read_profile(&path);

        let mut perms = fs::metadata(&dir).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o700);
        fs::set_permissions(&dir, perms).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{ not json");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dangling_symlink_is_kept_not_replaced() {
        let dir = scratch_dir("dangling");
        let path = dir.join("mixyard-profile.json");
        std::os::unix::fs::symlink(dir.join("unmounted/profile.json"), &path).unwrap();

        read_profile(&path).unwrap();
        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].to_string_lossy().contains(".unreadable-"));
        assert_eq!(
            fs::read_link(&kept[0]).unwrap(),
            dir.join("unmounted/profile.json")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saving_neither_follows_nor_removes_what_is_at_a_temporary_name() {
        let dir = scratch_dir("tmplink");
        let path = dir.join("mixyard-profile.json");
        let tmp = |n: u32| {
            dir.join(format!(
                "mixyard-profile.json.tmp-{}-{n}",
                std::process::id()
            ))
        };
        let other = dir.join("other.json");
        fs::write(&other, b"keep me").unwrap();
        fs::write(tmp(0), b"leftover").unwrap();
        std::os::unix::fs::symlink(&other, tmp(1)).unwrap();

        write_profile(&path, &Profile::base_settings()).unwrap();
        assert_eq!(fs::read(tmp(0)).unwrap(), b"leftover");
        assert_eq!(fs::read_link(tmp(1)).unwrap(), other);
        assert_eq!(fs::read(&other).unwrap(), b"keep me");
        assert!(read_profile(&path).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_symlinked_unreadable_profile_survives_the_next_save() {
        // The profile is a symlink to a file next to it that cannot be parsed. Keeping the
        // profile keeps the symlink; the save afterwards must leave the file it points to alone.
        let dir = scratch_dir("symlinked");
        let path = dir.join("mixyard-profile.json");
        let target = dir.join("mixyard-profile.tmp");
        fs::write(&target, b"{ not json").unwrap();
        std::os::unix::fs::symlink("mixyard-profile.tmp", &path).unwrap();

        let profile = read_profile(&path).unwrap();
        write_profile(&path, &profile).unwrap();

        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(".unreadable-"))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0]).unwrap(), b"{ not json");
        assert_eq!(fs::read(&target).unwrap(), b"{ not json");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_save_leaves_the_profile_and_no_temporary_file() {
        let dir = scratch_dir("failed");
        let path = dir.join("mixyard-profile.json");
        // rename() cannot replace a directory with a file, even for root.
        fs::create_dir(&path).unwrap();

        assert!(write_profile(&path, &Profile::base_settings()).is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_profile_gives_the_default_and_creates_nothing() {
        let dir = scratch_dir("missing");
        let path = dir.join("mixyard-profile.json");
        read_profile(&path).unwrap();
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
