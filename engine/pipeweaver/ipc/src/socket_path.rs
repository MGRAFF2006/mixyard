//! Mixyard: where the daemon's local control socket lives.
//!
//! The socket accepts every control command without authentication, so only the user who runs
//! the daemon may reach it. It lives in a `mixyard-daemon/` directory inside `$XDG_RUNTIME_DIR`
//! (per user, mode 0700 by the XDG spec); the daemon also keeps that directory at 0700 and the
//! socket at 0600. There is deliberately no fallback to a shared directory such as /tmp.

use anyhow::{Result, bail};
use std::ffi::OsString;
use std::path::PathBuf;

/// Directory, below the runtime directory, that holds the socket.
pub const SOCKET_DIR_NAME: &str = "mixyard-daemon";
/// Socket file name inside [`SOCKET_DIR_NAME`].
pub const SOCKET_FILE_NAME: &str = "daemon.socket";

/// The socket path for this user, from `$XDG_RUNTIME_DIR`.
pub fn socket_path() -> Result<PathBuf> {
    socket_path_in(std::env::var_os("XDG_RUNTIME_DIR"))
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
}
