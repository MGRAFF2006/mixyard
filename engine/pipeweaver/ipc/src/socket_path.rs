//! Mixyard: where the daemon's local control socket lives.
//!
//! The socket accepts every control command without authentication, so only the user who runs
//! the daemon may reach it. It lives in a `mixyard-daemon/` directory inside `$XDG_RUNTIME_DIR`
//! (per user, mode 0700 by the XDG spec); the daemon also keeps that directory at 0700 and the
//! socket at 0600. There is deliberately no fallback to a shared directory such as /tmp.
//!
//! The runtime directory itself is checked before use, by the daemon and the client alike: it
//! must be a real directory (not a symlink), owned by the current user, with no group or other
//! permissions, and its path must contain no symlinks and no directory that another user could
//! rename entries in (owned by someone other than root or the user, or writable by others
//! without the sticky bit). Otherwise another user could replace path components between the
//! daemon's checks and its bind, or plant a socket for the client to talk to.

use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Directory, below the runtime directory, that holds the socket.
pub const SOCKET_DIR_NAME: &str = "mixyard-daemon";
/// Socket file name inside [`SOCKET_DIR_NAME`].
pub const SOCKET_FILE_NAME: &str = "daemon.socket";

/// Next to the socket, made anew by every daemon before it binds the socket. The daemon holds an
/// exclusive lock on it until its process has ended, and writes why into it if it cannot stop
/// cleanly. Whoever has the file open keeps the one of that daemon.
pub const DAEMON_LOCK: &str = "daemon.lock";

/// What a daemon that stopped cleanly writes into its [`DAEMON_LOCK`] at the end. One that could
/// not writes the reason, and one that was killed or crashed leaves the file empty.
pub const DAEMON_STOPPED: &str = "stopped";

/// The socket path for this user, from `$XDG_RUNTIME_DIR`, after checking that the runtime
/// directory is private to this user.
pub fn socket_path() -> Result<PathBuf> {
    let path = socket_path_in(std::env::var_os("XDG_RUNTIME_DIR"))?;
    if let Some(runtime_dir) = path.parent().and_then(Path::parent) {
        check_private_dir(runtime_dir, current_euid())?;
    }
    Ok(path)
}

fn current_euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Fail unless `dir` is a real directory owned by `uid` with no group or other permissions,
/// reached through a path that no other user can change.
pub fn check_private_dir(dir: &Path, uid: u32) -> Result<()> {
    let meta = std::fs::symlink_metadata(dir)
        .with_context(|| format!("Cannot inspect runtime directory {}", dir.display()))?;
    if meta.file_type().is_symlink() {
        bail!("Runtime directory {} is a symlink", dir.display());
    }
    if !meta.is_dir() {
        bail!("Runtime directory {} is not a directory", dir.display());
    }
    if meta.uid() != uid {
        bail!(
            "Runtime directory {} is owned by uid {}, not by this user ({uid})",
            dir.display(),
            meta.uid()
        );
    }
    if meta.mode() & 0o077 != 0 {
        bail!(
            "Runtime directory {} has mode {:o}; it must not be accessible to other users (0700)",
            dir.display(),
            meta.mode() & 0o777
        );
    }

    let canonical = std::fs::canonicalize(dir)
        .with_context(|| format!("Cannot resolve runtime directory {}", dir.display()))?;
    if canonical != dir {
        bail!(
            "Runtime directory {} is reached through a symlink or relative path ({})",
            dir.display(),
            canonical.display()
        );
    }
    for ancestor in canonical.ancestors().skip(1) {
        let meta = std::fs::symlink_metadata(ancestor)
            .with_context(|| format!("Cannot inspect {}", ancestor.display()))?;
        if meta.uid() != 0 && meta.uid() != uid {
            bail!(
                "Runtime directory {} lies below {}, which belongs to another user",
                dir.display(),
                ancestor.display()
            );
        }
        let writable_by_others = meta.mode() & 0o022 != 0;
        let sticky = meta.mode() & 0o1000 != 0;
        if writable_by_others && !sticky {
            bail!(
                "Runtime directory {} lies below {}, which other users can change",
                dir.display(),
                ancestor.display()
            );
        }
    }
    Ok(())
}

fn socket_path_in(runtime_dir: Option<OsString>) -> Result<PathBuf> {
    let runtime_dir = runtime_dir.filter(|dir| !dir.is_empty()).map(PathBuf::from);
    match runtime_dir {
        Some(dir) if dir.is_absolute() => Ok(dir.join(SOCKET_DIR_NAME).join(SOCKET_FILE_NAME)),
        Some(dir) => bail!(
            "XDG_RUNTIME_DIR ({}) is not an absolute path; Mixyard needs a private per-user runtime directory",
            dir.display()
        ),
        None => bail!(
            "XDG_RUNTIME_DIR is not set; Mixyard needs a private per-user runtime directory (normally /run/user/<uid>)"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_lives_in_a_private_subdirectory_of_the_runtime_dir() {
        let path = socket_path_in(Some("/run/user/1000".into())).unwrap();
        assert_eq!(
            path,
            PathBuf::from("/run/user/1000/mixyard-daemon/daemon.socket")
        );
    }

    #[test]
    fn refuses_to_guess_a_shared_location() {
        // Upstream fell back to a directory under /tmp; a missing or relative runtime dir must
        // be an error instead.
        assert!(socket_path_in(None).is_err());
        assert!(socket_path_in(Some("".into())).is_err());
        assert!(socket_path_in(Some("run/user/1000".into())).is_err());
    }

    #[test]
    fn runtime_dir_must_be_private_to_this_user() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let base = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("mixyard-ipc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir(&base).unwrap();
        let uid = current_euid();
        let dir = base.join("run");
        std::fs::create_dir(&dir).unwrap();

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(check_private_dir(&dir, uid).is_ok());
        // Somebody else's directory.
        assert!(check_private_dir(&dir, uid.wrapping_add(1)).is_err());

        for mode in [0o750, 0o705, 0o777, 0o1777] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(check_private_dir(&dir, uid).is_err(), "{mode:o}");
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        // A symlink to a private directory is still refused: the link can be swapped.
        let link = base.join("link");
        symlink(&dir, &link).unwrap();
        assert!(check_private_dir(&link, uid).is_err());

        // A private directory below one that others can write (without the sticky bit) can be
        // swapped out; below a sticky directory such as /tmp it cannot.
        let open_parent = base.join("open");
        std::fs::create_dir(&open_parent).unwrap();
        let leaf = open_parent.join("run");
        std::fs::create_dir(&leaf).unwrap();
        std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&open_parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(check_private_dir(&leaf, uid).is_err());
        std::fs::set_permissions(&open_parent, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(check_private_dir(&leaf, uid).is_ok());
        // A symlink further up the path is refused too.
        let link_parent = base.join("link-parent");
        symlink(&open_parent, &link_parent).unwrap();
        assert!(check_private_dir(&link_parent.join("run"), uid).is_err());

        // A file or a missing path is not a runtime directory.
        let file = base.join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(check_private_dir(&file, uid).is_err());
        assert!(check_private_dir(&base.join("missing"), uid).is_err());

        std::fs::remove_dir_all(&base).unwrap();
    }
}
