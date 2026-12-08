//! Finding the configuration, and through it the data (SPEC-02 §12.49 —
//! DEC-49 D3, D5; `docs/INSTALLATION.md` §5.3). One function for `serve`
//! and for the tool.
//!
//! *The search order* — the first found is taken, and nothing is merged
//! (SPEC-02 §10: one host config file, strict):
//!
//! 1. `--config <file>`;
//! 2. `LATTICEDB_CONFIG=<file>`;
//! 3. `/etc/latticedb/config.toml` — the system layout;
//! 4. `$XDG_CONFIG_HOME/latticedb/config.toml` — the user's layout.
//!
//! `--profile <name>` is an alternative to all of them. *The data*: the
//! configuration names its data directory (`host.data_dir`, relative to the
//! directory of the configuration file); `--dir <dir>` overrides it,
//! explicitly — and every command says which it took.

use crate::config::{ConfigError, ConfigFile, ConfigSource, HostConfig, parse_config_file};
use crate::layout;
use std::fmt;
use std::path::{Path, PathBuf};

/// The environment variable that names the configuration file.
pub const CONFIG_ENV: &str = "LATTICEDB_CONFIG";

/// What the command line asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub config: Option<PathBuf>,
    pub profile: Option<String>,
    /// `--dir <dir>` (its older name: `--host`): the data directory.
    pub dir: Option<PathBuf>,
}

/// Why no configuration could be taken.
#[derive(Debug)]
pub enum LocateError {
    /// `--profile` and `--config` were both given.
    BothGiven,
    /// Nothing was found in the search order: every place tried is named.
    NoConfig {
        tried: Vec<String>,
    },
    Config(ConfigError),
}

impl fmt::Display for LocateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BothGiven => write!(f, "--profile and --config are alternatives, not a pair"),
            Self::NoConfig { tried } => write!(
                f,
                "no configuration found — tried {} — `latticedb init` writes one (system: \
                 /etc/latticedb/config.toml; --user: under $XDG_CONFIG_HOME/latticedb; --dir \
                 <dir>: beside the data)",
                tried.join("; ")
            ),
            Self::Config(e) => write!(f, "config: {e}"),
        }
    }
}

impl std::error::Error for LocateError {}

impl From<ConfigError> for LocateError {
    fn from(e: ConfigError) -> Self {
        Self::Config(e)
    }
}

/// Where the data directory came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSource {
    /// The configuration names it (`host.data_dir`).
    Config,
    /// `--dir <dir>` overrode it.
    Flag,
}

/// A configuration taken, and the Host's data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    pub config_file: ConfigFile,
    pub data_dir: PathBuf,
    pub data_source: DataSource,
}

/// The places the search order looks in when no flag and no variable names
/// a file: the system layout, then the user's.
pub fn candidates() -> Vec<(ConfigSource, PathBuf)> {
    let mut out = vec![(
        ConfigSource::System(PathBuf::from(layout::SYSTEM_CONFIG_DIR).join(layout::CONFIG_FILE)),
        PathBuf::from(layout::SYSTEM_CONFIG_DIR).join(layout::CONFIG_FILE),
    )];
    if let Ok(home) = layout::config_home() {
        let path = home.join("latticedb").join(layout::CONFIG_FILE);
        out.push((ConfigSource::User(path.clone()), path));
    }
    out
}

/// Take a configuration by the search order, and find the data through it.
pub fn locate(request: &Request) -> Result<Located, LocateError> {
    if request.config.is_some() && request.profile.is_some() {
        return Err(LocateError::BothGiven);
    }
    let config_file = match (&request.config, &request.profile) {
        (Some(path), _) => parse_config_file(path, ConfigSource::Flag(path.clone()))?,
        (None, Some(name)) => {
            ConfigFile::profile(crate::config::profiles::load_profile(name)?, name)
        }
        (None, None) if request.dir.is_some() => {
            // The portable layout (DEC-49 D6): `--dir` names the data, and
            // the configuration beside it is taken when it is there.
            let beside = request
                .dir
                .clone()
                .unwrap_or_default()
                .join(layout::CONFIG_FILE);
            if beside.is_file() {
                parse_config_file(&beside, ConfigSource::Beside(beside.clone()))?
            } else {
                // Nothing beside the data: the search order, and `--dir`
                // still names the data.
                let search = Request {
                    dir: None,
                    ..request.clone()
                };
                let mut found = locate(&search)?;
                found.data_dir = request.dir.clone().unwrap_or_default();
                found.data_source = DataSource::Flag;
                return Ok(found);
            }
        }
        (None, None) => {
            let mut tried = Vec::new();
            if let Some(value) = std::env::var_os(CONFIG_ENV) {
                let path = PathBuf::from(value);
                tried.push(format!("{}={}", CONFIG_ENV, path.display()));
                parse_config_file(&path, ConfigSource::Environment(path.clone()))?
            } else {
                tried.push(format!("{} (not set)", CONFIG_ENV));
                let mut taken = None;
                for (source, path) in candidates() {
                    if path.is_file() {
                        taken = Some(parse_config_file(&path, source)?);
                        break;
                    }
                    tried.push(path.display().to_string());
                }
                taken.ok_or(LocateError::NoConfig { tried })?
            }
        }
    };
    Ok(Located::with_config(config_file, request.dir.clone()))
}

impl Located {
    /// The data directory: `--dir <dir>` when it was given, else the one
    /// the configuration names.
    pub fn with_config(config_file: ConfigFile, dir: Option<PathBuf>) -> Self {
        match dir {
            Some(dir) => Self {
                config_file,
                data_dir: dir,
                data_source: DataSource::Flag,
            },
            None => Self {
                data_dir: config_file.data_dir(),
                data_source: DataSource::Config,
                config_file,
            },
        }
    }

    /// For the embedder and the tests: a configuration built in code, its
    /// base directory, and its data directory.
    pub fn from_parts(config: HostConfig, base: &Path, data_dir: &Path) -> Self {
        Self {
            config_file: ConfigFile {
                config,
                path: base.join("config.toml"),
                source: ConfigSource::Flag(base.join("config.toml")),
            },
            data_dir: data_dir.to_path_buf(),
            data_source: DataSource::Config,
        }
    }

    pub fn config(&self) -> &HostConfig {
        &self.config_file.config
    }

    /// The one rule for relative paths (DEC-49 D4).
    pub fn resolve(&self, path: &str) -> PathBuf {
        self.config_file.resolve(path)
    }

    pub fn source(&self) -> &ConfigSource {
        &self.config_file.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The search order's places, in order: the system layout's file, then
    /// the user's — and the variable's name.
    #[test]
    fn the_search_order_names_its_places() {
        assert_eq!(CONFIG_ENV, "LATTICEDB_CONFIG");
        let places = candidates();
        assert_eq!(
            places[0].1,
            PathBuf::from("/etc/latticedb/config.toml"),
            "the system layout first"
        );
        assert!(matches!(places[0].0, ConfigSource::System(_)));
        if let Ok(home) = layout::config_home() {
            assert_eq!(places.len(), 2);
            assert_eq!(
                places[1].1,
                home.join("latticedb").join("config.toml"),
                "then the user's"
            );
            assert!(matches!(places[1].0, ConfigSource::User(_)));
        }
        for (source, path) in &places {
            assert!(source.to_string().contains(&path.display().to_string()));
        }
    }

    /// `--profile` and `--config` are alternatives; with neither, nothing
    /// found names every place tried and the way out.
    #[test]
    fn nothing_found_names_every_place_and_the_way_out() {
        // SAFETY: this test is the only one in its binary touching the variable.
        unsafe { std::env::remove_var(CONFIG_ENV) };
        let both = locate(&Request {
            config: Some(PathBuf::from("/nowhere/a.toml")),
            profile: Some("dev".into()),
            dir: None,
        })
        .expect_err("not a pair");
        assert_eq!(
            both.to_string(),
            "--profile and --config are alternatives, not a pair"
        );
        let found = std::env::var("HOME").is_ok();
        if Path::new("/etc/latticedb/config.toml").exists() || !found {
            return;
        }
        let none = locate(&Request::default()).expect_err("nothing to take");
        let shown = none.to_string();
        assert!(shown.contains("LATTICEDB_CONFIG (not set)"), "{shown}");
        assert!(shown.contains("/etc/latticedb/config.toml"), "{shown}");
        assert!(shown.contains(".config/latticedb/config.toml"), "{shown}");
        assert!(shown.contains("latticedb init"), "{shown}");
    }

    /// A file names its data directory by the one rule: a relative
    /// `host.data_dir` is relative to the file's directory; `--dir`
    /// overrides it, and is said to.
    #[test]
    fn the_configuration_names_its_data_and_the_flag_overrides_it() {
        let scratch = std::env::temp_dir().join(format!("latticedb-locate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let base = scratch.join("etc/latticedb");
        std::fs::create_dir_all(&base).expect("the base");
        let text = crate::config::profiles::DEV_TOML.replace(
            "data_dir = \"/var/lib/latticedb\"",
            "data_dir = \"../var/lib/latticedb\"",
        );
        std::fs::write(base.join("config.toml"), text).expect("the file");
        let file = base.join("config.toml");
        let taken = locate(&Request {
            config: Some(file.clone()),
            ..Request::default()
        })
        .expect("taken");
        assert_eq!(
            taken.data_dir,
            base.join("../var/lib/latticedb"),
            "relative to the file's directory, as written"
        );
        assert_eq!(taken.data_source, DataSource::Config);
        assert_eq!(
            taken.source().to_string(),
            format!("--config {}", file.display())
        );
        assert_eq!(
            taken.resolve("policies.toml"),
            base.join("policies.toml"),
            "the one rule for every relative path"
        );
        // A profile is no file: the system configuration directory is its
        // base, and an absolute path is taken as it is.
        let dev = locate(&Request {
            profile: Some("dev".into()),
            ..Request::default()
        })
        .expect("the profile");
        assert_eq!(dev.data_dir, PathBuf::from("/var/lib/latticedb"));
        assert_eq!(dev.data_source, DataSource::Config);
        assert_eq!(
            dev.resolve("policies.toml"),
            PathBuf::from("/etc/latticedb/policies.toml")
        );
        assert_eq!(
            dev.resolve("/run/latticedb/latticedb.sock"),
            PathBuf::from("/run/latticedb/latticedb.sock")
        );
        assert_eq!(dev.resolve(""), PathBuf::new());
        let overridden = locate(&Request {
            config: Some(file),
            dir: Some(PathBuf::from("/srv/elsewhere")),
            ..Request::default()
        })
        .expect("taken");
        assert_eq!(overridden.data_dir, PathBuf::from("/srv/elsewhere"));
        assert_eq!(overridden.data_source, DataSource::Flag);
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
