//! Predefined profiles (SPEC-02 §10): `dev`, `laptop`, `server`, `analytics`.
//! Shipped as versioned TOML sets embedded at build time; defaults never live
//! in code literals.

use super::{ConfigError, HostConfig, parse_config};

/// Profile-set version; bump on any semantic change to the shipped sets.
pub const PROFILE_VERSION: u32 = 1;

pub const DEV_TOML: &str = include_str!("../../profiles/dev.toml");
pub const LAPTOP_TOML: &str = include_str!("../../profiles/laptop.toml");
pub const SERVER_TOML: &str = include_str!("../../profiles/server.toml");
pub const ANALYTICS_TOML: &str = include_str!("../../profiles/analytics.toml");

/// Load and validate a profile by name (`dev` | `laptop` | `server` | `analytics`).
pub fn load_profile(name: &str) -> Result<HostConfig, ConfigError> {
    parse_config(profile_toml(name)?)
}

fn profile_toml(name: &str) -> Result<&'static str, ConfigError> {
    match name {
        "dev" => Ok(DEV_TOML),
        "laptop" => Ok(LAPTOP_TOML),
        "server" => Ok(SERVER_TOML),
        "analytics" => Ok(ANALYTICS_TOML),
        other => Err(ConfigError {
            message: format!(
                "unknown profile `{other}`; available: dev, laptop, server, analytics"
            ),
        }),
    }
}

/// A profile as the file of a `--config` flag: every key, no comments, the
/// key order of the type — the starting point of a file of one's own
/// (BACKLOG ED-74). The text is checked to read back as the same
/// configuration before it is given out.
pub fn show_profile(name: &str) -> Result<String, ConfigError> {
    let config = load_profile(name)?;
    let body = toml::to_string(&config).map_err(|e| ConfigError {
        message: format!("profile `{name}` does not serialize: {e}"),
    })?;
    if parse_config(&body)? != config {
        return Err(ConfigError {
            message: format!("profile `{name}` does not read back as itself once serialized"),
        });
    }
    Ok(format!(
        "# latticedb config show {name} — the `{name}` profile as a file (profile set \
         v{PROFILE_VERSION}).\n\
         # Every key is required: a file has no defaults. Save this, change what you \
         need, check it\n\
         # with `latticedb config validate <file>`, then name it with `--config <file>`.\n\n{body}"
    ))
}
