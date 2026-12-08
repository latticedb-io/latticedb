//! Where LatticeDB lives on a file system (SPEC-02 §12.49 — DEC-49;
//! `docs/INSTALLATION.md`): the lifecycle install → configure → run, by the
//! FHS. A Host has three roots, never one directory:
//!
//! | root | a system install | a user's install | a portable one |
//! |---|---|---|---|
//! | configuration | `/etc/latticedb/` | `$XDG_CONFIG_HOME/latticedb/` | `<dir>/` |
//! | data | `/var/lib/latticedb/` | `$XDG_DATA_HOME/latticedb/` | `<dir>/` |
//! | runtime | `/run/latticedb/` | `$XDG_RUNTIME_DIR/latticedb/` | the user's runtime directory |
//!
//! Configuration is `config.toml`, `policies.toml`, `identity.toml`; data
//! is the registry, the databases, the secrets file and the TLS files;
//! runtime is the socket and the pid file — never in the data tree, never
//! directly in `/tmp`. The socket of a portable Host is named after its
//! data directory, in the user's runtime directory.

use std::fmt;
use std::path::{Path, PathBuf};

/// The system layout's configuration directory.
pub const SYSTEM_CONFIG_DIR: &str = "/etc/latticedb";
/// The system layout's data directory.
pub const SYSTEM_DATA_DIR: &str = "/var/lib/latticedb";
/// The system layout's runtime directory.
pub const SYSTEM_RUNTIME_DIR: &str = "/run/latticedb";
/// The configuration file's name, in every layout.
pub const CONFIG_FILE: &str = "config.toml";
/// The socket's name, in the system and user layouts.
pub const SOCKET_FILE: &str = "latticedb.sock";
/// The pid file's name, beside the socket.
pub const PID_FILE: &str = "latticedb.pid";
/// The directory a user's socket lives in, under the runtime directory.
pub const USER_RUNTIME_SUBDIR: &str = "latticedb";

/// Why a layout cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    /// No home directory, and no XDG base, to place a user's files in.
    NoHome,
    /// The runtime directory of a user is not this user's own: another
    /// user could put a socket there and be taken for the server.
    RuntimeNotPrivate {
        dir: PathBuf,
        reason: String,
    },
    Io(String),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHome => write!(
                f,
                "no home directory to place a user's files in (HOME is not set): name \
                 the directories — `latticedb init --dir <dir>`"
            ),
            Self::RuntimeNotPrivate { dir, reason } => write!(
                f,
                "{} is not private to this user ({reason}): a socket there could be \
                 taken for the server — set XDG_RUNTIME_DIR to a directory of yours, mode \
                 0700",
                dir.display()
            ),
            Self::Io(reason) => write!(f, "i/o: {reason}"),
        }
    }
}

impl std::error::Error for LayoutError {}

/// The three ways to install (DEC-49 D1, D6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// The system layout: `/etc/latticedb`, `/var/lib/latticedb`, `/run/latticedb`.
    System,
    /// A user's layout, by the XDG base directories.
    User,
    /// A portable one: configuration beside data in one directory.
    Portable(PathBuf),
}

impl Layout {
    pub fn config_dir(&self) -> Result<PathBuf, LayoutError> {
        match self {
            Self::System => Ok(PathBuf::from(SYSTEM_CONFIG_DIR)),
            Self::User => Ok(config_home()?.join("latticedb")),
            Self::Portable(dir) => Ok(dir.clone()),
        }
    }

    pub fn data_dir(&self) -> Result<PathBuf, LayoutError> {
        match self {
            Self::System => Ok(PathBuf::from(SYSTEM_DATA_DIR)),
            Self::User => Ok(data_home()?.join("latticedb")),
            Self::Portable(dir) => Ok(dir.clone()),
        }
    }

    /// The socket, and the pid file beside it.
    pub fn runtime(&self) -> Result<(PathBuf, PathBuf), LayoutError> {
        match self {
            Self::System => {
                let dir = PathBuf::from(SYSTEM_RUNTIME_DIR);
                Ok((dir.join(SOCKET_FILE), dir.join(PID_FILE)))
            }
            Self::User => {
                let (dir, _) = user_runtime_dir()?;
                let dir = dir.join(USER_RUNTIME_SUBDIR);
                Ok((dir.join(SOCKET_FILE), dir.join(PID_FILE)))
            }
            Self::Portable(data) => {
                let (dir, _) = user_runtime_dir()?;
                let name = portable_socket_name(data);
                Ok((dir.join(&name), dir.join(format!("{name}.pid"))))
            }
        }
    }
}

/// Whether a process with this effective user id may run `init` or `serve`
/// (DEC-49 D6): never root — the data belongs to a service user, as
/// PostgreSQL's `initdb` and `postgres` refuse root.
pub fn root_refusal(euid: u32) -> bool {
    euid == 0
}

/// This process runs as root: `init` and `serve` refuse.
pub fn running_as_root() -> bool {
    // SAFETY: `geteuid` has no preconditions.
    root_refusal(unsafe { libc::geteuid() })
}

/// `$XDG_CONFIG_HOME`, or `$HOME/.config` (XDG Base Directory §3). A
/// relative value is invalid and ignored, as the specification says.
pub fn config_home() -> Result<PathBuf, LayoutError> {
    xdg(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
        ".config",
    )
}

/// `$XDG_DATA_HOME`, or `$HOME/.local/share`.
pub fn data_home() -> Result<PathBuf, LayoutError> {
    xdg(
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
        ".local/share",
    )
}

/// An XDG base: the variable's value when it is absolute, else `HOME` and
/// the default; no home, no base.
fn xdg(
    value: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    default: &str,
) -> Result<PathBuf, LayoutError> {
    let absolute = |value: &std::ffi::OsString| {
        value
            .to_str()
            .filter(|text| Path::new(text).is_absolute())
            .map(PathBuf::from)
    };
    if let Some(found) = value.as_ref().and_then(absolute) {
        return Ok(found);
    }
    match home {
        Some(home) if !home.is_empty() && absolute(&home).is_some() => {
            Ok(PathBuf::from(home).join(default))
        }
        _ => Err(LayoutError::NoHome),
    }
}

/// The user's runtime directory: `$XDG_RUNTIME_DIR` when it is set and
/// absolute; else a replacement private to this user, with the warning the
/// XDG specification asks for. Created at mode 0700 when missing, and
/// refused when it exists and is not this user's alone.
pub fn user_runtime_dir() -> Result<(PathBuf, Option<String>), LayoutError> {
    let set = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| {
            value
                .to_str()
                .is_some_and(|text| Path::new(text).is_absolute())
        })
        .map(PathBuf::from);
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    runtime_dir(set, uid)
}

/// [`user_runtime_dir`] over given inputs: the directory the variable named,
/// or the replacement under the system temp directory, named after the uid.
fn runtime_dir(set: Option<PathBuf>, uid: u32) -> Result<(PathBuf, Option<String>), LayoutError> {
    let (dir, warning) = match set {
        Some(dir) => (dir, None),
        None => {
            let dir = std::env::temp_dir().join(format!("latticedb-{uid}"));
            let warning = format!(
                "XDG_RUNTIME_DIR is not set: the socket goes to {}, private to this user",
                dir.display()
            );
            (dir, Some(warning))
        }
    };
    match std::fs::metadata(&dir) {
        Ok(meta) => {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mine = meta.uid() == uid;
            let mode = meta.permissions().mode() & 0o777;
            if !mine || mode & 0o077 != 0 || !meta.is_dir() {
                return Err(LayoutError::RuntimeNotPrivate {
                    dir,
                    reason: format!(
                        "owned by uid {}, mode {:04o}, {}",
                        meta.uid(),
                        mode,
                        if meta.is_dir() {
                            "a directory"
                        } else {
                            "not a directory"
                        }
                    ),
                });
            }
            Ok((dir, warning))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder.create(&dir).map_err(|e| {
                LayoutError::Io(format!(
                    "{}: {e} — set XDG_RUNTIME_DIR to a directory of yours",
                    dir.display()
                ))
            })?;
            Ok((dir, warning))
        }
        Err(e) => Err(LayoutError::Io(format!("{}: {e}", dir.display()))),
    }
}

/// The socket of a portable Host: its data directory's name, hashed — two
/// scratch databases never share a socket, and the name says whose it is.
pub fn portable_socket_name(data_dir: &Path) -> String {
    use lattice_wire::crypto::sha256;
    let text = data_dir.to_string_lossy();
    let digest = sha256(text.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("latticedb-{hex}.sock")
}

/// The socket's directory is one no server should listen in: `/tmp` or
/// `/var/tmp` themselves (anyone can create a socket there and be taken
/// for the server), or the data directory (runtime is not data).
pub fn unsafe_socket_dir(socket: &Path, data_dir: &Path) -> Option<String> {
    let dir = socket.parent().unwrap_or(Path::new("/"));
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    for tmp in ["/tmp", "/var/tmp"] {
        if canonical == Path::new(tmp) {
            return Some(format!(
                "{}: anyone can create a socket there and be taken for the server",
                dir.display()
            ));
        }
    }
    let data = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    if canonical.starts_with(&data) {
        return Some(format!(
            "the socket is runtime, not data, and {} is inside the data directory {}",
            dir.display(),
            data.display()
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("latticedb-layout-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// The three layouts, by their roots (DEC-49 D1, D6): the system one is
    /// the FHS's places; a user's follow the XDG variables; a portable one
    /// is one directory, with its socket in the user's runtime directory,
    /// named after that directory.
    #[test]
    fn the_three_layouts_and_their_roots() {
        assert_eq!(
            Layout::System.config_dir(),
            Ok(PathBuf::from("/etc/latticedb"))
        );
        assert_eq!(
            Layout::System.data_dir(),
            Ok(PathBuf::from("/var/lib/latticedb"))
        );
        assert_eq!(
            Layout::System.runtime(),
            Ok((
                PathBuf::from("/run/latticedb/latticedb.sock"),
                PathBuf::from("/run/latticedb/latticedb.pid")
            ))
        );

        let home = scratch("home");
        let absolute = |name: &str| std::ffi::OsString::from(home.join(name).display().to_string());
        let home = Some(std::ffi::OsString::from(home.display().to_string()));
        assert_eq!(
            xdg(None, home.clone(), ".config"),
            Ok(home_dir(&home, ".config"))
        );
        assert_eq!(
            xdg(Some(absolute("cfg")), home.clone(), ".config"),
            Ok(home_dir(&home, "cfg"))
        );
        assert_eq!(
            xdg(Some("relative/path".into()), home.clone(), ".config"),
            Ok(home_dir(&home, ".config")),
            "a relative value is invalid and ignored"
        );
        assert_eq!(
            xdg(None, Some("relative".into()), ".config"),
            Err(LayoutError::NoHome),
            "a relative HOME is no home"
        );
        assert_eq!(xdg(None, None, ".config"), Err(LayoutError::NoHome));

        let portable = PathBuf::from("/tmp/opencode/scratch-db");
        let name = portable_socket_name(&portable);
        assert!(
            name.starts_with("latticedb-") && name.ends_with(".sock"),
            "{name}"
        );
        assert_eq!(name, portable_socket_name(&portable), "the same name again");
        assert_ne!(
            name,
            portable_socket_name(Path::new("/tmp/opencode/other")),
            "another database, another name"
        );
        let _ = std::fs::remove_dir_all(
            scratch("home")
                .parent()
                .map(|_| scratch("home"))
                .unwrap_or_default(),
        );
    }

    fn home_dir(home: &Option<std::ffi::OsString>, default: &str) -> PathBuf {
        PathBuf::from(home.clone().unwrap()).join(default)
    }

    /// A socket directly in `/tmp` or in the data tree is refused, by name;
    /// a private subdirectory, or `/run`, is not.
    #[test]
    fn a_socket_in_tmp_or_in_the_data_tree_is_unsafe() {
        let data = scratch("unsafe");
        std::fs::create_dir_all(&data).expect("the data dir");
        let why = unsafe_socket_dir(&data.join("latticedb.sock"), &data).expect("in the data tree");
        assert!(why.contains("runtime, not data"), "{why}");
        let why = unsafe_socket_dir(Path::new("/tmp/latticedb.sock"), &data).expect("/tmp");
        assert!(why.contains("anyone can create a socket there"), "{why}");
        let private = scratch("uid");
        std::fs::create_dir_all(&private).expect("a private dir");
        assert_eq!(
            unsafe_socket_dir(&private.join("latticedb.sock"), &data),
            None,
            "a subdirectory of /tmp, private to one user, is a runtime directory"
        );
        assert_eq!(
            unsafe_socket_dir(Path::new("/run/latticedb/latticedb.sock"), &data),
            None
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&private);
    }

    /// The user's runtime directory is private or refused: a directory of
    /// another mode, which another user could plant a socket in, is not
    /// taken for the server's; without the variable a replacement private
    /// to the uid is made, and the warning says so.
    #[test]
    fn a_runtime_directory_that_is_not_private_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `getuid` has no preconditions.
        let uid = unsafe { libc::getuid() };
        let dir = scratch("runtime");
        std::fs::create_dir_all(&dir).expect("the directory");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).expect("open");
        match runtime_dir(Some(dir.clone()), uid) {
            Err(LayoutError::RuntimeNotPrivate { dir: found, reason }) => {
                assert_eq!(found, dir);
                assert!(reason.contains("0777"), "{reason}");
            }
            other => panic!("refused, got {other:?}"),
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("private");
        assert_eq!(runtime_dir(Some(dir.clone()), uid), Ok((dir.clone(), None)));
        match runtime_dir(Some(dir.clone()), uid + 1) {
            Err(LayoutError::RuntimeNotPrivate { reason, .. }) => {
                assert!(reason.contains("owned by uid"), "{reason}")
            }
            other => panic!("another user's, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);

        let (made, warning) = runtime_dir(None, u32::MAX).expect("a replacement");
        assert_eq!(made, std::env::temp_dir().join("latticedb-4294967295"));
        assert!(warning.is_some(), "the warning says where the socket goes");
        assert_eq!(
            std::fs::metadata(&made).expect("made").permissions().mode() & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&made);
    }
}
