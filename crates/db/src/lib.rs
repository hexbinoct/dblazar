//! Database access for DBlazar: connection profiles (+ OS-stored passwords) and session
//! workers for SQLite, SQL Server and PostgreSQL. No UI code lives here.

pub mod backup;
mod format;
pub mod legacy;
mod mssql;
mod postgres;
pub mod profile;
pub mod secrets;
pub mod session;
mod sqlite;

pub use profile::{ConnectionProfile, Encrypt, MsSqlAuth, MsSqlSettings, PgSettings, PgSsl, ProfileKind, ProfileStore};
pub use secrets::{MemorySecrets, OsKeyring, SecretStore};
pub use session::{CancelToken, ConnectTarget, Event, Message, MessageKind, Notify, QueryOutcome, Request, Session};

/// Errors outside of query execution (query errors travel inside [`QueryOutcome`]).
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("configuration: {0}")]
    Config(String),
}

/// `%APPDATA%\dblazar` (Windows), `~/.config/dblazar` (Linux); falls back to `./dblazar-data`.
pub fn data_dir() -> std::path::PathBuf {
    directories::ProjectDirs::from("", "", "dblazar")
        .map(|d| d.config_dir().to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("dblazar-data"))
}

/// A connection saved in the DBlazar app (by name), with its password from the OS keyring, or
/// `DBLAZAR_LIVE_PASSWORD` if the profile doesn't save one. For the live checks against a real
/// server (`examples/mssql_live.rs`, the `screenshots_mssql_live` test), so no server names
/// or credentials live in this repository.
pub fn saved_target(name: &str) -> Result<ConnectTarget, String> {
    // The live checks may run before the app itself has imported dbide's files.
    let dir = Some(data_dir())
        .filter(|d| d.exists())
        .or_else(legacy::data_dir)
        .unwrap_or_default();
    let store = ProfileStore::new(dir.join("connections.json"));
    let profile = store
        .load()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("no saved connection named {name:?} in {}", store.path().display()))?;
    let password = if profile.needs_password() {
        let saved = if profile.save_password {
            OsKeyring.get(&profile.id)?
        } else {
            None
        };
        let pw = saved
            .or_else(|| std::env::var("DBLAZAR_LIVE_PASSWORD").ok())
            .ok_or_else(|| {
                format!(
                    "{name:?} has no saved password: tick \"Save password\" in DBlazar or set DBLAZAR_LIVE_PASSWORD"
                )
            })?;
        Some(pw)
    } else {
        None
    };
    Ok(ConnectTarget {
        profile,
        password,
        database: None,
    })
}
