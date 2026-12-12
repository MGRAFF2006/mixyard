//! Mixyard: reading and writing the profile file without losing it.
//!
//! A profile that exists but cannot be read is moved aside before the daemon starts from the
//! default profile, so a later save cannot overwrite the user's routing. Saves write a synced
//! temporary file and rename it over the old one, so an interrupted save leaves either the old or
//! the new profile on disk. A crash during a save can leave a `<profile>.tmp-<pid>-<n>` file
//! behind; nothing removes it automatically. A profile that is a symlink is replaced by a regular
//! file on the first save; the file it pointed to is left as it was.
//!
//! A profile from before the mix matrix (A/B mixes) that migrates is kept once as
//! `<file>.ab-backup`; the caller saves the result so the old file is only ever read once. The
//! backup is written to a new synced temporary file first and only then given its name, so the
//! name never holds a partial copy and nothing already on disk is removed. If an earlier start
//! left a backup holding other bytes (it stopped before saving, and the file was edited since),
//! the current bytes are kept as well, as `<file>.ab-backup-<unix seconds>[-<n>]`. If a backup
//! cannot be written, or a file already at its name is not a readable A/B profile, reading
//! fails and the old file stays. An A/B profile that does not fit the matrix gets no backup: it
//! stays as it is.

use anyhow::{Context, Result, anyhow, bail};
use log::{info, warn};
use pipeweaver_profile::{
    AB_BACKUP_SUFFIX, MigrateError, PROFILE_VERSION, Profile, migrate_to_current,
};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Reads the profile at `path`, and whether it was migrated from an older version. A missing
/// file gives the default profile. Anything else at `path` that cannot be opened or parsed
/// (including a symlink to a missing target, or a profile from a newer Mixyard) is first
/// preserved as `<stem>.unreadable-<unix seconds>[-<n>].json`; if that fails, this returns an
/// error and the caller must not save over `path`. An A/B profile that cannot be backed up, or
/// does not fit the mix matrix, is also an error, and stays where it is.
pub fn read_profile(path: &Path) -> Result<(Profile, bool)> {
    let error = match fs::read(path) {
        Ok(bytes) => {
            // Parsed first: only an A/B profile that migrates gets the backup name, so a
            // broken file set aside below cannot block a later migration of a good one, and
            // one refused for its size stays untouched until it fits.
            let parsed = parse_profile(&bytes);
            if matches!(parsed, Ok((_, true))) {
                keep_ab_backup(path, &bytes)
                    .context("unable to back up the A/B profile before migrating it")?;
            }
            match parsed {
                Ok(result) => {
                    if result.1 {
                        info!("[Profile] Migrated A/B volumes and routes to the mix matrix");
                    }
                    return Ok(result);
                }
                Err(ParseError::Migration(e)) => {
                    return Err(anyhow!("{e}")).context(
                        "the A/B profile was left as it is, and the daemon did not start",
                    );
                }
                Err(ParseError::Unreadable(e)) => e,
            }
        }
        // Only a missing directory entry means "no profile"; a dangling symlink is kept.
        Err(e) if e.kind() == ErrorKind::NotFound && fs::symlink_metadata(path).is_err() => {
            warn!("[Profile] Not Found, using the default profile");
            return Ok((Profile::base_settings(), false));
        }
        Err(e) => e.to_string(),
    };

    let kept = keep_unreadable(path)
        .with_context(|| format!("unable to load the profile ({error}) or keep a copy of it"))?;
    warn!(
        "[Profile] Unable to load ({}); kept it as {:?} and using the default profile",
        error, kept
    );
    Ok((Profile::base_settings(), false))
}

/// Keeps the original bytes of a profile older than the mix matrix as `<path>.ab-backup`. If
/// that file already holds a readable A/B profile (an earlier start's backup) with other bytes,
/// these bytes are kept next to it too. Returns whether a backup was written. Bytes that are not
/// JSON are left to the parser, which reports them.
fn keep_ab_backup(path: &Path, bytes: &[u8]) -> Result<bool> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Ok(false);
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(1);
    if version >= u64::from(PROFILE_VERSION) {
        return Ok(false);
    }
    let mut backup = path.as_os_str().to_owned();
    backup.push(AB_BACKUP_SUFFIX);
    let backup = PathBuf::from(backup);
    // An earlier start wrote it, completely (see below). Anything but a readable A/B profile
    // there is not a backup, and migrating without one would lose the A/B profile.
    let exists = match fs::symlink_metadata(&backup) {
        Ok(_) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("checking {:?}", backup)),
    };
    let written = if exists {
        false
    } else {
        write_new(&backup, bytes)?
    };
    if !written {
        // An earlier start wrote it, completely (see write_new), or one appeared meanwhile.
        // Anything but a readable A/B profile there is not a backup, and migrating without one
        // would lose the A/B profile.
        check_ab_backup(&backup)?;
        // The start that wrote it may have stopped before its data reached the disk (a copy
        // read from the page cache validates either way): sync it before the original goes.
        File::open(&backup)
            .and_then(|f| f.sync_all())
            .with_context(|| format!("syncing {:?}", backup))?;
        if fs::read(&backup).with_context(|| format!("reading {:?}", backup))? != bytes
            && !already_kept(&backup, bytes)?
        {
            // That start stopped before saving, and the file changed since: keep this too.
            let kept = keep_also(&backup, bytes)?;
            info!("[Profile] Saved the changed A/B profile to {:?}", kept);
        }
    }
    // The backup must be durable before the migrated profile replaces the A/B file (and the
    // earlier start may have stopped before it synced the directory).
    sync_parent(path)?;
    if written {
        info!("[Profile] Saved the A/B profile to {:?}", backup);
    }
    Ok(written)
}

/// Gives `bytes` the name `target` unless something is there: written to a new synced
/// temporary file (create_temporary never removes or follows anything), then hard-linked,
/// which never replaces a file. Only the temporary file this call created is removed.
fn write_new(target: &Path, bytes: &[u8]) -> Result<bool> {
    let (mut file, tmp) = create_temporary(target)?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {:?}", tmp))
        .and_then(|()| match fs::hard_link(&tmp, target) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e).with_context(|| format!("linking {:?}", target)),
        });
    drop(file);
    let removed = fs::remove_file(&tmp).with_context(|| format!("removing {:?}", tmp));
    let written = written?;
    removed?;
    Ok(written)
}

/// Whether a copy [`keep_also`] completed (a regular file named `<backup>-<digits>[-<digits>]`;
/// never one of its temporary files) already holds `bytes`. The copy found is synced, as the
/// start that wrote it may have stopped before the directory was.
fn already_kept(backup: &Path, bytes: &[u8]) -> Result<bool> {
    let (Some(dir), Some(name)) = (backup.parent(), backup.file_name()) else {
        return Ok(false);
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let prefix = format!("{}-", name.to_string_lossy());
    for entry in fs::read_dir(dir).with_context(|| format!("listing {:?}", dir))? {
        let entry = entry.with_context(|| format!("listing {:?}", dir))?;
        let file_name = entry.file_name();
        let completed = file_name
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .is_some_and(is_kept_suffix);
        if completed
            && entry.file_type().is_ok_and(|t| t.is_file())
            && fs::read(entry.path()).is_ok_and(|kept| kept == bytes)
        {
            File::open(entry.path())
                .and_then(|f| f.sync_all())
                .with_context(|| format!("syncing {:?}", entry.path()))?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// `<digits>` or `<digits>-<digits>`: the part [`keep_also`] adds after `<backup>-`.
fn is_kept_suffix(suffix: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match suffix.split_once('-') {
        Some((seconds, n)) => digits(seconds) && digits(n),
        None => digits(suffix),
    }
}

/// Keeps `bytes` next to `backup` as `<backup>-<unix seconds>[-<n>]`.
fn keep_also(backup: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for n in 0..100 {
        let mut name = backup.as_os_str().to_owned();
        if n == 0 {
            name.push(format!("-{seconds}"));
        } else {
            name.push(format!("-{seconds}-{n}"));
        }
        let kept = PathBuf::from(name);
        if write_new(&kept, bytes)? {
            return Ok(kept);
        }
    }
    bail!("no free name next to {:?}", backup)
}

/// Fails unless `backup` is a regular file holding a readable A/B profile.
fn check_ab_backup(backup: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(backup).with_context(|| format!("checking {:?}", backup))?;
    if !meta.is_file() {
        bail!("{:?} exists but is not a file", backup);
    }
    let bytes = fs::read(backup).with_context(|| format!("reading {:?}", backup))?;
    let older = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|value| value.get("version").map_or(Some(1), |v| v.as_u64()))
        .is_some_and(|version| version < u64::from(PROFILE_VERSION));
    let readable = older && matches!(parse_profile(&bytes), Ok(_) | Err(ParseError::Migration(_)));
    if !readable {
        bail!(
            "{:?} exists but does not hold a readable A/B profile; move it away to migrate",
            backup
        );
    }
    Ok(())
}

/// Syncs the directory holding `path`, so a name given in it is durable.
fn sync_parent(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        File::open(dir)
            .and_then(|d| d.sync_all())
            .with_context(|| format!("syncing {:?}", dir))?;
    }
    Ok(())
}

enum ParseError {
    /// Not a profile this build can read: set it aside.
    Unreadable(String),
    /// A valid A/B profile that does not fit the matrix, or whose meaning the migration would
    /// have to guess: leave it in place, so a build with more room (or a hand edit) can still
    /// migrate it.
    Migration(MigrateError),
}

/// Parses a profile file, migrating an older version to the current one.
fn parse_profile(bytes: &[u8]) -> Result<(Profile, bool), ParseError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| ParseError::Unreadable(e.to_string()))?;
    let (value, migrated) = match migrate_to_current(value, &mut ulid::Ulid::generate) {
        Ok(result) => result,
        Err(e @ (MigrateError::TooLarge(_) | MigrateError::Ambiguous(_))) => {
            return Err(ParseError::Migration(e));
        }
        Err(e) => return Err(ParseError::Unreadable(e.to_string())),
    };
    let profile =
        serde_json::from_value(value).map_err(|e| ParseError::Unreadable(e.to_string()))?;
    Ok((profile, migrated))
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

        let (profile, _) = read_profile(&path).unwrap();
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

        let (profile, _) = read_profile(&path).unwrap();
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

    const V1: &str = include_str!("../../profile/tests/fixtures/v1-four-banks.json");

    #[test]
    fn an_ab_profile_is_backed_up_once_then_migrated() {
        let dir = scratch_dir("ab-backup");
        let path = dir.join("mixyard-profile.json");
        let backup = dir.join("mixyard-profile.json.ab-backup");
        fs::write(&path, V1).unwrap();

        let (profile, migrated) = read_profile(&path).unwrap();
        assert!(migrated);
        assert_eq!(profile.version, PROFILE_VERSION);
        assert!(!profile.mixes.is_empty());
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            V1,
            "backup holds the original bytes"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            V1,
            "reading never writes the profile"
        );

        // A later A/B file (say, edited after a start that stopped before saving, or restored
        // by hand) is migrated; the first backup stays, and the new bytes are kept too.
        let changed = V1.replace("Headphones", "Phones");
        fs::write(&path, &changed).unwrap();
        let (_, migrated) = read_profile(&path).unwrap();
        assert!(migrated);
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            V1,
            "an existing backup is kept"
        );
        let also: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(".ab-backup-"))
            .collect();
        assert_eq!(also.len(), 1, "the changed A/B profile is kept as well");
        assert_eq!(fs::read_to_string(&also[0]).unwrap(), changed);

        // The same bytes again need nothing new.
        read_profile(&path).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_staging_file_is_not_a_kept_copy() {
        let dir = scratch_dir("ab-staging");
        let path = dir.join("mixyard-profile.json");
        let backup = dir.join("mixyard-profile.json.ab-backup");
        fs::write(&path, V1).unwrap();
        read_profile(&path).unwrap();

        // A start that stopped while keeping the changed A/B profile left only its
        // temporary copy, with all the bytes but never given its name.
        let changed = V1.replace("Headphones", "Phones");
        let staging = dir.join("mixyard-profile.json.ab-backup-1700000000.tmp-1-0");
        fs::write(&staging, &changed).unwrap();
        fs::write(&path, &changed).unwrap();
        read_profile(&path).unwrap();

        assert_eq!(fs::read_to_string(&backup).unwrap(), V1);
        assert_eq!(fs::read_to_string(&staging).unwrap(), changed, "left alone");
        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| {
                n.strip_prefix("mixyard-profile.json.ab-backup-")
                    .is_some_and(super::is_kept_suffix)
            })
            .collect();
        assert_eq!(
            kept.len(),
            1,
            "the changed profile is kept under a completed name"
        );
        assert_eq!(fs::read_to_string(dir.join(&kept[0])).unwrap(), changed);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn kept_names_are_digits_only() {
        assert!(super::is_kept_suffix("1700000000"));
        assert!(super::is_kept_suffix("1700000000-3"));
        assert!(!super::is_kept_suffix("1700000000.tmp-1-0"));
        assert!(!super::is_kept_suffix("1700000000-"));
        assert!(!super::is_kept_suffix(""));
        assert!(!super::is_kept_suffix("x"));
    }

    #[test]
    fn the_backup_neither_removes_nor_follows_what_is_at_a_temporary_name() {
        let dir = scratch_dir("ab-interrupted");
        let path = dir.join("mixyard-profile.json");
        let backup = dir.join("mixyard-profile.json.ab-backup");
        // Part of a copy an interrupted start left, or a file that is not ours at all.
        let old_tmp = dir.join("mixyard-profile.json.ab-backup.tmp");
        let ours = dir.join(format!(
            "mixyard-profile.json.ab-backup.tmp-{}-0",
            std::process::id()
        ));
        fs::write(&path, V1).unwrap();
        fs::write(&old_tmp, &V1[..V1.len() / 2]).unwrap();
        fs::write(&ours, "not ours").unwrap();

        let (_, migrated) = read_profile(&path).unwrap();
        assert!(migrated);
        assert_eq!(fs::read_to_string(&backup).unwrap(), V1);
        assert_eq!(fs::read_to_string(&old_tmp).unwrap(), &V1[..V1.len() / 2]);
        assert_eq!(fs::read_to_string(&ours).unwrap(), "not ours");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            4,
            "only the temporary copy it made is gone"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_ab_profile_beyond_the_matrix_stays_in_place() {
        let dir = scratch_dir("ab-too-large");
        let path = dir.join("mixyard-profile.json");
        let device = |_| serde_json::json!({ "description": { "id": ulid::Ulid::generate().to_string(), "name": "D" } });
        let v1 = serde_json::json!({
            "devices": {
                "sources": { "virtual_devices": (0..65).map(device).collect::<Vec<_>>() },
                "targets": { "virtual_devices": [device(0)] },
            },
        })
        .to_string();
        fs::write(&path, &v1).unwrap();

        assert!(read_profile(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), v1, "not set aside");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "no backup until it fits"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Two spellings of one source with different routes: version 1 kept the last in file
    /// order, which a migration cannot see. The file stays as it is, not set aside.
    #[test]
    fn an_ab_profile_with_conflicting_route_keys_stays_in_place() {
        let dir = scratch_dir("ab-ambiguous");
        let path = dir.join("mixyard-profile.json");
        let source = "01H00000000000000000000AAA";
        let v1 = format!(
            r#"{{"routes": {{"{source}": ["01H00000000000000000000BBB"], "{}": []}}}}"#,
            source.to_lowercase()
        );
        fs::write(&path, &v1).unwrap();

        let error = read_profile(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("cannot be migrated"),
            "{error:#}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), v1, "not set aside");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "nothing else written"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_backup_that_is_not_a_readable_ab_profile_stops_the_migration() {
        let dir = scratch_dir("ab-backup-bad");
        let path = dir.join("mixyard-profile.json");
        let backup = dir.join("mixyard-profile.json.ab-backup");
        fs::write(&path, V1).unwrap();
        // Truncated, empty, or already a matrix profile: none of them keeps the A/B profile.
        let v2 = serde_json::to_string(&Profile::base_settings()).unwrap();
        for bad in [&V1[..V1.len() / 2], "", v2.as_str()] {
            fs::write(&backup, bad).unwrap();
            assert!(
                read_profile(&path).is_err(),
                "backup {:?}",
                &bad[..bad.len().min(20)]
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), V1, "the A/B file stays");
            assert_eq!(
                fs::read_to_string(&backup).unwrap(),
                bad,
                "the file is left alone"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_broken_ab_profile_gets_no_backup_and_a_good_one_migrates_later() {
        let dir = scratch_dir("ab-broken-then-good");
        let path = dir.join("mixyard-profile.json");
        let backup = dir.join("mixyard-profile.json.ab-backup");
        // A/B-shaped JSON that does not migrate: set aside, no backup.
        fs::write(&path, r#"{"version": 1, "devices": 7}"#).unwrap();
        let (profile, migrated) = read_profile(&path).unwrap();
        assert!(!migrated);
        assert_eq!(profile.version, PROFILE_VERSION);
        assert!(
            !backup.exists(),
            "no backup of a profile that cannot be read"
        );
        // The user puts a good A/B profile back: it is backed up and migrated.
        fs::write(&path, V1).unwrap();
        let (_, migrated) = read_profile(&path).unwrap();
        assert!(migrated);
        assert_eq!(fs::read_to_string(&backup).unwrap(), V1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn something_else_at_the_backup_path_is_an_error() {
        let dir = scratch_dir("ab-backup-dir");
        let path = dir.join("mixyard-profile.json");
        fs::write(&path, V1).unwrap();
        fs::create_dir(dir.join("mixyard-profile.json.ab-backup")).unwrap();

        assert!(read_profile(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), V1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_backup_keeps_the_ab_profile_in_place() {
        let dir = scratch_dir("ab-backup-fails");
        let path = dir.join("mixyard-profile.json");
        fs::write(&path, V1).unwrap();
        // Every name the temporary copy could take is in use, so the backup fails.
        for n in 0..100 {
            fs::create_dir(dir.join(format!(
                "mixyard-profile.json.ab-backup.tmp-{}-{n}",
                std::process::id()
            )))
            .unwrap();
        }

        assert!(read_profile(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), V1);
        assert!(!dir.join("mixyard-profile.json.ab-backup").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_current_profile_needs_no_backup() {
        let dir = scratch_dir("current");
        let path = dir.join("mixyard-profile.json");
        write_profile(&path, &Profile::base_settings()).unwrap();

        let (_, migrated) = read_profile(&path).unwrap();
        assert!(!migrated);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_profile_from_a_newer_mixyard_is_kept_aside() {
        let dir = scratch_dir("newer");
        let path = dir.join("mixyard-profile.json");
        let mut newer = serde_json::to_value(Profile::base_settings()).unwrap();
        newer["version"] = serde_json::json!(PROFILE_VERSION + 1);
        fs::write(&path, newer.to_string()).unwrap();

        let (profile, migrated) = read_profile(&path).unwrap();
        assert!(!migrated);
        assert_eq!(profile.version, PROFILE_VERSION, "the defaults");
        assert!(!path.exists(), "the newer profile was not moved aside");
        fs::remove_dir_all(&dir).unwrap();
    }
}
