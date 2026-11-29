//! HTTP server (Axum): environment-based configuration, routing, health
//! check and static frontend serving (PRD sections 4, 5, 11, 14).

use std::collections::HashMap;
use std::path::PathBuf;

/// Server configuration, read from `XBA_*` environment variables (PRD
/// section 14). No config files; missing optional variables take defaults,
/// `XBA_SECRET_KEY` is required and must be non-empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `XBA_HOST`, default `"127.0.0.1"`.
    pub host: String,
    /// `XBA_PORT`, default `8080`.
    pub port: u16,
    /// `XBA_DB_PATH`, default `"./data/xba.db"`; stored for the SQLite milestone.
    pub db_path: PathBuf,
    /// `XBA_SECRET_KEY`, required; never logged.
    pub secret_key: String,
    /// `XBA_STATIC_DIR`, default `"./frontend/dist"`; root for serving the built UI.
    pub static_dir: PathBuf,
    /// `XBA_MAX_BODY_BYTES`, default `1_048_576`; applied via `DefaultBodyLimit`.
    pub max_body_bytes: usize,
    /// `XBA_MAX_BROWSER_SESSIONS`, default `4`; stored for the session milestone.
    pub max_browser_sessions: u32,
}

/// The environment variable names `Config` reads, in field order.
const CONFIG_VARS: [&str; 7] = [
    "XBA_HOST",
    "XBA_PORT",
    "XBA_DB_PATH",
    "XBA_SECRET_KEY",
    "XBA_STATIC_DIR",
    "XBA_MAX_BODY_BYTES",
    "XBA_MAX_BROWSER_SESSIONS",
];

/// Parse configuration from name/value pairs; missing optional variables
/// take defaults, `XBA_SECRET_KEY` is required. Errors name the variable;
/// error messages never echo the secret value.
pub fn config_from_pairs<'a>(
    vars: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> Result<Config, String> {
    let lookup: HashMap<&str, Option<&str>> = vars.into_iter().collect();
    let get = |name: &str| lookup.get(name).copied().flatten();

    let host = get("XBA_HOST")
        .map(str::to_owned)
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let port = optional_parse("XBA_PORT", get("XBA_PORT"), 8080)?;
    let db_path = get("XBA_DB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./data/xba.db"));
    let secret_key = match get("XBA_SECRET_KEY") {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => return Err("XBA_SECRET_KEY must be set to a non-empty value".to_owned()),
    };
    let static_dir = get("XBA_STATIC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./frontend/dist"));
    let max_body_bytes =
        optional_parse("XBA_MAX_BODY_BYTES", get("XBA_MAX_BODY_BYTES"), 1_048_576)?;
    let max_browser_sessions = optional_parse(
        "XBA_MAX_BROWSER_SESSIONS",
        get("XBA_MAX_BROWSER_SESSIONS"),
        4,
    )?;

    Ok(Config {
        host,
        port,
        db_path,
        secret_key,
        static_dir,
        max_body_bytes,
        max_browser_sessions,
    })
}

/// Read the process environment for the `XBA_*` variables and parse them.
pub fn config_from_env() -> Result<Config, String> {
    let values: Vec<Option<String>> = CONFIG_VARS
        .iter()
        .map(|name| std::env::var(name).ok())
        .collect();
    let pairs: Vec<(&str, Option<&str>)> = CONFIG_VARS
        .iter()
        .copied()
        .zip(values.iter())
        .map(|(name, value)| (name, value.as_deref()))
        .collect();
    config_from_pairs(pairs)
}

fn optional_parse<T: std::str::FromStr>(
    name: &str,
    value: Option<&str>,
    default: T,
) -> Result<T, String> {
    match value {
        None => Ok(default),
        Some(raw) => raw
            .parse::<T>()
            .map_err(|_| format!("{name}: invalid value {raw:?}")),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    fn config(vars: &[(&str, Option<&str>)]) -> Result<super::Config, String> {
        super::config_from_pairs(vars.iter().copied())
    }

    #[test]
    fn defaults_for_optional_vars() {
        let cfg = config(&[("XBA_SECRET_KEY", Some("test-secret"))]).unwrap();
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 8080);
        assert_eq!(cfg.db_path, PathBuf::from("./data/xba.db"));
        assert_eq!(cfg.static_dir, PathBuf::from("./frontend/dist"));
        assert_eq!(cfg.max_body_bytes, 1_048_576);
        assert_eq!(cfg.max_browser_sessions, 4);
        assert_eq!(cfg.secret_key, "test-secret");
    }

    #[test]
    fn parses_all_vars() {
        let cfg = config(&[
            ("XBA_HOST", Some("0.0.0.0")),
            ("XBA_PORT", Some("9000")),
            ("XBA_DB_PATH", Some("/tmp/xba.db")),
            ("XBA_SECRET_KEY", Some("s3cret")),
            ("XBA_STATIC_DIR", Some("/srv/xba/ui")),
            ("XBA_MAX_BODY_BYTES", Some("2048")),
            ("XBA_MAX_BROWSER_SESSIONS", Some("8")),
        ])
        .unwrap();
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 9000);
        assert_eq!(cfg.db_path, PathBuf::from("/tmp/xba.db"));
        assert_eq!(cfg.static_dir, PathBuf::from("/srv/xba/ui"));
        assert_eq!(cfg.max_body_bytes, 2048);
        assert_eq!(cfg.max_browser_sessions, 8);
        assert_eq!(cfg.secret_key, "s3cret");
    }

    #[test]
    fn missing_secret_key_fails() {
        let err = config(&[]).unwrap_err();
        assert!(err.contains("XBA_SECRET_KEY"), "error: {err}");
    }

    #[test]
    fn empty_secret_key_fails() {
        let err = config(&[("XBA_SECRET_KEY", Some(""))]).unwrap_err();
        assert!(err.contains("XBA_SECRET_KEY"), "error: {err}");
    }

    #[test]
    fn invalid_port_fails() {
        let err = config(&[("XBA_SECRET_KEY", Some("s")), ("XBA_PORT", Some("abc"))]).unwrap_err();
        assert!(err.contains("XBA_PORT"), "error: {err}");
    }

    #[test]
    fn invalid_limit_fails() {
        let err = config(&[
            ("XBA_SECRET_KEY", Some("s")),
            ("XBA_MAX_BODY_BYTES", Some("abc")),
        ])
        .unwrap_err();
        assert!(err.contains("XBA_MAX_BODY_BYTES"), "error: {err}");
    }

    #[test]
    fn empty_port_fails() {
        let err = config(&[("XBA_SECRET_KEY", Some("s")), ("XBA_PORT", Some(""))]).unwrap_err();
        assert!(err.contains("XBA_PORT"), "error: {err}");
    }
}
