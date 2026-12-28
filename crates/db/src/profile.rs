//! Saved connection profiles. Passwords are never written here — when a profile has
//! `save_password` they go to the OS credential store (see `secrets`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use dblazar_core::Dialect;

use crate::DbError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Encrypt {
    /// Encrypt only the login packet (classic default for local servers).
    #[default]
    LoginOnly,
    /// No TLS at all, not even for the login (TDS `ENCRYPT_NOT_SUP`). For old servers
    /// (SQL Server 2008 R2 and earlier speak only TLS 1.0, which current Windows turns off).
    /// The password then crosses the network unencrypted.
    Off,
    /// Encrypt everything if the server supports it.
    On,
    /// Encrypt everything; fail if the server can't.
    Required,
    /// TDS 8.0 strict mode (SQL Server 2022+).
    Strict,
}

impl Encrypt {
    pub const ALL: [Encrypt; 5] = [
        Encrypt::LoginOnly,
        Encrypt::Off,
        Encrypt::On,
        Encrypt::Required,
        Encrypt::Strict,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Encrypt::LoginOnly => "Login only",
            Encrypt::Off => "Off (old servers)",
            Encrypt::On => "If supported",
            Encrypt::Required => "Required",
            Encrypt::Strict => "Strict (TDS 8)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum MsSqlAuth {
    /// SQL Server login (user + password).
    SqlLogin { user: String },
    /// Windows integrated authentication (the current Windows user).
    Windows,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MsSqlSettings {
    /// `host`, `host\INSTANCE`, `host,1433` or `tcp:host` — as pasted from SSMS.
    pub server: String,
    /// Explicit port; wins over an instance name.
    #[serde(default)]
    pub port: Option<u16>,
    pub auth: MsSqlAuth,
    /// Initial database; empty = the login's default. Switchable at runtime.
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub encrypt: Encrypt,
    /// Accept the server's certificate without validation (typical for dev servers).
    #[serde(default = "yes")]
    pub trust_cert: bool,
}

fn yes() -> bool {
    true
}

/// How to use TLS with PostgreSQL (libpq's `sslmode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PgSsl {
    /// Encrypt when the server offers it, otherwise connect without.
    #[default]
    Prefer,
    Disable,
    /// Encrypt or fail; the certificate is not checked.
    Require,
    /// Encrypt or fail, and check the certificate and host name.
    VerifyFull,
}

impl PgSsl {
    pub const ALL: [PgSsl; 4] = [PgSsl::Prefer, PgSsl::Disable, PgSsl::Require, PgSsl::VerifyFull];
    pub fn label(self) -> &'static str {
        match self {
            PgSsl::Prefer => "If supported",
            PgSsl::Disable => "Off",
            PgSsl::Require => "Required",
            PgSsl::VerifyFull => "Required, verify certificate",
        }
    }
}

pub const PG_DEFAULT_PORT: u16 = 5432;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgSettings {
    pub host: String,
    /// None = 5432.
    #[serde(default)]
    pub port: Option<u16>,
    pub user: String,
    /// Initial database; empty = the one named like the user, else `postgres`.
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub ssl: PgSsl,
}

impl PgSettings {
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(PG_DEFAULT_PORT)
    }

    /// Reads `postgres://user:password@host:port/database?sslmode=require` (what hosting
    /// panels and `.env` files give you). Returns the settings and the password, if any.
    pub fn from_url(url: &str) -> Option<(PgSettings, Option<String>)> {
        let url = url.trim();
        let rest = url
            .strip_prefix("postgres://")
            .or_else(|| url.strip_prefix("postgresql://"))?;
        let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (authority, database) = rest.split_once('/').unwrap_or((rest, ""));
        let (login, host_port) = authority.rsplit_once('@').unwrap_or(("", authority));
        let (user, password) = match login.split_once(':') {
            Some((u, p)) => (u, Some(percent_decode(p))),
            None => (login, None),
        };
        // `[::1]:5432` or `host:5432`
        let (host, port) = match host_port.strip_prefix('[').and_then(|h| h.split_once(']')) {
            Some((h, p)) => (h, p.strip_prefix(':')),
            None => match host_port.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (host_port, None),
            },
        };
        let port = match port {
            Some(p) if !p.is_empty() => Some(p.parse().ok()?),
            _ => None,
        };
        let sslmode = query.split('&').find_map(|kv| kv.strip_prefix("sslmode="));
        Some((
            PgSettings {
                host: percent_decode(host),
                port,
                user: percent_decode(user),
                database: percent_decode(database),
                ssl: match sslmode {
                    Some("disable") => PgSsl::Disable,
                    Some("require") => PgSsl::Require,
                    Some("verify-ca" | "verify-full") => PgSsl::VerifyFull,
                    _ => PgSsl::Prefer,
                },
            },
            password,
        ))
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let hex = (b == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .filter(|h| h.iter().all(u8::is_ascii_hexdigit))
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ProfileKind {
    Sqlite {
        path: String,
        /// Create the file if it does not exist.
        #[serde(default)]
        create: bool,
    },
    MsSql(MsSqlSettings),
    Postgres(PgSettings),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: Uuid,
    pub name: String,
    pub kind: ProfileKind,
    /// Remember the password in the OS credential store.
    #[serde(default)]
    pub save_password: bool,
    /// Accent colour tag shown on tabs using this connection (RGB).
    #[serde(default)]
    pub color: Option<[u8; 3]>,
}

impl ConnectionProfile {
    pub fn new_sqlite(name: &str, path: &str) -> Self {
        ConnectionProfile {
            id: Uuid::new_v4(),
            name: name.into(),
            kind: ProfileKind::Sqlite {
                path: path.into(),
                create: false,
            },
            save_password: false,
            color: None,
        }
    }

    pub fn new_mssql(name: &str, server: &str, user: &str) -> Self {
        ConnectionProfile {
            id: Uuid::new_v4(),
            name: name.into(),
            kind: ProfileKind::MsSql(MsSqlSettings {
                server: server.into(),
                port: None,
                auth: MsSqlAuth::SqlLogin { user: user.into() },
                database: String::new(),
                encrypt: Encrypt::LoginOnly,
                trust_cert: true,
            }),
            save_password: false,
            color: None,
        }
    }

    pub fn new_postgres(name: &str, host: &str, user: &str) -> Self {
        ConnectionProfile {
            id: Uuid::new_v4(),
            name: name.into(),
            kind: ProfileKind::Postgres(PgSettings {
                host: host.into(),
                port: None,
                user: user.into(),
                database: String::new(),
                ssl: PgSsl::Prefer,
            }),
            save_password: false,
            color: None,
        }
    }

    pub fn dialect(&self) -> Dialect {
        match self.kind {
            ProfileKind::Sqlite { .. } => Dialect::Sqlite,
            ProfileKind::MsSql(_) => Dialect::MsSql,
            ProfileKind::Postgres(_) => Dialect::Postgres,
        }
    }

    /// Does connecting need a password (SQL login)?
    pub fn needs_password(&self) -> bool {
        self.login_user().is_some()
    }

    /// The user a password belongs to; None when connecting takes no password.
    pub fn login_user(&self) -> Option<&str> {
        match &self.kind {
            ProfileKind::Sqlite { .. } => None,
            ProfileKind::MsSql(s) => match &s.auth {
                MsSqlAuth::SqlLogin { user } => Some(user),
                MsSqlAuth::Windows => None,
            },
            ProfileKind::Postgres(s) => Some(&s.user),
        }
    }

    /// Short "where" text for lists: `localhost\SQLDEV`, `C:\data\x.db`.
    pub fn target_label(&self) -> String {
        match &self.kind {
            ProfileKind::Sqlite { path, .. } => path.clone(),
            ProfileKind::MsSql(s) => match s.port {
                Some(p) => format!("{},{p}", s.server),
                None => s.server.clone(),
            },
            ProfileKind::Postgres(s) => format!("{}:{}", s.host, s.port()),
        }
    }

    /// Problems that would make connecting pointless, for the editor form.
    pub fn validate(&self) -> Vec<String> {
        let mut errs = Vec::new();
        if self.name.trim().is_empty() {
            errs.push("Give the connection a name".into());
        }
        match &self.kind {
            ProfileKind::Sqlite { path, .. } => {
                if path.trim().is_empty() {
                    errs.push("Choose a database file (or :memory:)".into());
                }
            }
            ProfileKind::MsSql(s) => {
                if s.server.trim().is_empty() {
                    errs.push("Server is required".into());
                }
                if let MsSqlAuth::SqlLogin { user } = &s.auth
                    && user.trim().is_empty()
                {
                    errs.push("User is required for SQL Server authentication".into());
                }
            }
            ProfileKind::Postgres(s) => {
                if s.host.trim().is_empty() {
                    errs.push("Host is required".into());
                }
                if s.user.trim().is_empty() {
                    errs.push("User is required".into());
                }
            }
        }
        errs
    }
}

/// Server string parsed the way SSMS accepts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerAddr {
    pub host: String,
    pub port: Option<u16>,
    pub instance: Option<String>,
}

/// `tcp:host`, `host,1433`, `host\INSTANCE`, `(local)`, `.`; an explicit port wins over an
/// instance name (the SQL Browser is then not needed).
pub fn parse_server(server: &str, port: Option<u16>) -> ServerAddr {
    let mut s = server.trim();
    if s.len() >= 4 && s[..4].eq_ignore_ascii_case("tcp:") {
        s = &s[4..];
    }
    let mut port = port;
    if let Some((h, p)) = s.split_once(',') {
        if port.is_none() {
            port = p.trim().parse().ok();
        }
        s = h.trim();
    }
    let (host, instance) = match s.split_once(['\\', '/']) {
        Some((h, i)) if !i.trim().is_empty() => (h.trim(), Some(i.trim().to_string())),
        Some((h, _)) => (h.trim(), None),
        None => (s, None),
    };
    let host = match host {
        "." | "(local)" | "(localdb)" | "" => "localhost",
        h => h,
    };
    ServerAddr {
        host: host.to_string(),
        port,
        instance: if port.is_some() { None } else { instance },
    }
}

/// Loads/saves `connections.json`.
#[derive(Clone, Debug)]
pub struct ProfileStore {
    path: PathBuf,
}

impl ProfileStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        ProfileStore { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Vec<ConnectionProfile>, DbError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|e| DbError::Config(format!("{}: {e}", self.path.display())))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(DbError::Config(format!("{}: {e}", self.path.display()))),
        }
    }

    pub fn save(&self, profiles: &[ConnectionProfile]) -> Result<(), DbError> {
        let text = serde_json::to_string_pretty(profiles).map_err(|e| DbError::Config(e.to_string()))?;
        write_atomic(&self.path, text.as_bytes())
    }
}

/// Write via a temp file + rename so a crash never leaves a half-written file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), DbError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| DbError::Config(format!("{}: {e}", dir.display())))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| DbError::Config(format!("{}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, path).map_err(|e| DbError::Config(format!("{}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssms_server_strings() {
        let p = |s: &str| parse_server(s, None);
        assert_eq!(
            p("localhost"),
            ServerAddr {
                host: "localhost".into(),
                port: None,
                instance: None
            }
        );
        assert_eq!(
            p("tcp:db1,1433"),
            ServerAddr {
                host: "db1".into(),
                port: Some(1433),
                instance: None
            }
        );
        assert_eq!(
            p("localhost\\SQLDEV"),
            ServerAddr {
                host: "localhost".into(),
                port: None,
                instance: Some("SQLDEV".into())
            }
        );
        assert_eq!(p(".\\SQLEXPRESS").host, "localhost");
        // explicit port drops the instance (no SQL Browser lookup)
        assert_eq!(
            parse_server("host\\inst", Some(51000)),
            ServerAddr {
                host: "host".into(),
                port: Some(51000),
                instance: None
            }
        );
        assert_eq!(
            p("host\\inst,1500"),
            ServerAddr {
                host: "host".into(),
                port: Some(1500),
                instance: None
            }
        );
    }

    #[test]
    fn store_round_trips_and_never_contains_passwords() {
        let dir = std::env::temp_dir().join(format!("dblazar-test-{}", Uuid::new_v4()));
        let store = ProfileStore::new(dir.join("connections.json"));
        assert_eq!(store.load().ok(), Some(vec![]), "missing file = no profiles");
        let mut ms = ConnectionProfile::new_mssql("dev", "localhost\\SQLDEV", "sa");
        ms.save_password = true;
        let lite = ConnectionProfile::new_sqlite("sample", "C:\\data\\sample.sqlite");
        store.save(&[ms.clone(), lite.clone()]).ok();
        assert_eq!(store.load().ok(), Some(vec![ms, lite]));
        let text = std::fs::read_to_string(store.path()).unwrap_or_default();
        assert!(!text.contains("\"password\""), "no password field is ever written");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn encrypt_off_is_offered_and_round_trips() {
        assert!(Encrypt::ALL.contains(&Encrypt::Off));
        let json = serde_json::to_string(&Encrypt::Off).unwrap_or_default();
        assert_eq!(json, "\"Off\"");
        assert_eq!(serde_json::from_str::<Encrypt>(&json).ok(), Some(Encrypt::Off));
        // Profiles saved before the variant existed still load.
        assert_eq!(
            serde_json::from_str::<Encrypt>("\"LoginOnly\"").ok(),
            Some(Encrypt::LoginOnly)
        );
    }

    #[test]
    fn validation_messages() {
        let mut p = ConnectionProfile::new_mssql("", "", "");
        assert_eq!(p.validate().len(), 3);
        p.kind = ProfileKind::MsSql(MsSqlSettings {
            server: "x".into(),
            port: None,
            auth: MsSqlAuth::Windows,
            database: String::new(),
            encrypt: Encrypt::On,
            trust_cert: true,
        });
        p.name = "n".into();
        assert!(p.validate().is_empty());
        assert!(!p.needs_password());
    }

    #[test]
    fn postgres_profiles_round_trip_and_validate() {
        let p = ConnectionProfile::new_postgres("pg", "localhost", "app");
        assert!(p.validate().is_empty() && p.needs_password());
        assert_eq!(p.target_label(), "localhost:5432");
        let json = serde_json::to_string(&p).unwrap_or_default();
        assert_eq!(serde_json::from_str::<ConnectionProfile>(&json).ok(), Some(p));
        assert_eq!(ConnectionProfile::new_postgres("pg", "", "").validate().len(), 2);
    }

    #[test]
    fn postgres_urls() {
        let (s, pw) =
            PgSettings::from_url("postgres://app:p%40ss%2Fw@db.example.com:6543/shop?sslmode=require").unwrap();
        assert_eq!((s.host.as_str(), s.port()), ("db.example.com", 6543));
        assert_eq!((s.user.as_str(), s.database.as_str()), ("app", "shop"));
        assert_eq!((s.ssl, pw.as_deref()), (PgSsl::Require, Some("p@ss/w")));

        let (s, pw) = PgSettings::from_url("postgresql://me@[::1]").unwrap();
        assert_eq!((s.host.as_str(), s.port(), pw), ("::1", 5432, None));
        assert!(PgSettings::from_url("localhost").is_none());
        assert!(PgSettings::from_url("postgres://h:notaport/x").is_none());
        assert_eq!(percent_decode("100%é%4"), "100%é%4");
    }
}
