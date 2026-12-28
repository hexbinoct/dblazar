//! PostgreSQL backup and restore with `pg_dump` and `pg_restore` (custom format). Nothing in the
//! server does this job, so the tools must be installed on this machine, and `pg_dump` refuses
//! servers newer than itself.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use dblazar_core::Dialect;

use super::conn::{Conn, PgError, connect};
use crate::backup::{JobCx, JobError, JobOutput, JobResult, JobSpec, NewFile, size_text, temp_name};
use crate::profile::{PgSettings, PgSsl};

/// PostgreSQL silently cuts names at 63 bytes.
const MAX_NAME: usize = 63;
const SYSTEM_DATABASES: [&str; 3] = ["postgres", "template0", "template1"];
/// How long to go on disconnecting people. The server itself waits 5 s in each attempt.
const IN_USE_TIMEOUT: Duration = Duration::from_secs(12);
/// A newer `pg_restore` sets options an older server does not know. Harmless.
const HARMLESS: &str = "unrecognized configuration parameter";

pub(crate) async fn run(s: &PgSettings, password: Option<&str>, spec: &JobSpec, cx: &JobCx) -> JobResult {
    let job = PgJob { s, password, cx };
    match spec {
        JobSpec::ServerFiles => Ok(JobOutput::ServerFiles {
            folder: None,
            backups: Vec::new(),
        }),
        JobSpec::Inspect { file } => {
            let list = read_archive(&tools("pg_restore"), file.trim(), 0)?.1;
            Ok(contents(&list))
        }
        JobSpec::Backup {
            database,
            file,
            overwrite,
        } => job.backup(database, file, *overwrite).await,
        JobSpec::Restore {
            file,
            database,
            replace,
            owners,
        } => job.restore(file.trim(), database.trim(), *replace, *owners).await,
    }
}

// ------------------------------------------------------------------ the tools

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tool {
    path: PathBuf,
    major: u32,
}

/// Where installers put PostgreSQL's programs, besides the PATH.
fn tool_dirs() -> Vec<PathBuf> {
    let var = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty());
    let mut dirs: Vec<PathBuf> = var("DBLAZAR_PG_BIN").map(PathBuf::from).into_iter().collect();
    if let Some(p) = var("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    // (folder with one entry per version, path from there to the programs)
    let mut versioned: Vec<(PathBuf, &str)> = Vec::new();
    if cfg!(windows) {
        for base in ["ProgramFiles", "ProgramW6432"].into_iter().filter_map(var) {
            versioned.push((Path::new(&base).join("PostgreSQL"), "bin"));
            versioned.push((Path::new(&base).join("PostgreSQL"), "pgAdmin 4/runtime"));
            dirs.push(Path::new(&base).join("pgAdmin 4/runtime"));
        }
        if let Some(base) = var("LOCALAPPDATA") {
            dirs.push(Path::new(&base).join("Programs/pgAdmin 4/runtime"));
        }
    } else {
        versioned.push(("/usr/lib/postgresql".into(), "bin")); // Debian, Ubuntu
        versioned.push(("/usr".into(), "bin")); // /usr/pgsql-17 (PostgreSQL's own RPMs)
        versioned.push(("/opt/homebrew/opt".into(), "bin"));
        dirs.extend(["/usr/local/bin", "/usr/local/pgsql/bin"].map(PathBuf::from));
    }
    for (parent, rest) in versioned {
        let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
        dirs.extend(entries.map(|e| e.path().join(rest)));
    }
    dirs
}

/// Every installed version of a tool, oldest first.
fn tools(name: &str) -> Vec<Tool> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut seen = Vec::new();
    let mut found = Vec::new();
    for path in tool_dirs().into_iter().map(|d| d.join(&file)) {
        if seen.contains(&path) || !path.is_file() {
            continue;
        }
        seen.push(path.clone());
        let version = command(&path).arg("--version").output();
        if let Some(major) = version
            .ok()
            .and_then(|o| major_version(&String::from_utf8_lossy(&o.stdout)))
        {
            found.push(Tool { path, major });
        }
    }
    found.sort_by_key(|t| t.major);
    found
}

/// `pg_dump (PostgreSQL) 16.16 (Ubuntu …)` → 16
fn major_version(s: &str) -> Option<u32> {
    let v = s.split(") ").nth(1)?;
    v.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// The oldest that knows the server: the nearer their versions, the fewer surprises.
fn pick(tools: &[Tool], name: &str, server: u32) -> JobResult<Tool> {
    if let Some(t) = tools.iter().find(|t| t.major >= server) {
        return Ok(t.clone());
    }
    let have = match tools.last() {
        Some(t) => format!("only version {} is installed here", t.major),
        None => "it is not installed here, or not where DBlazar looks".into(),
    };
    let how = if cfg!(windows) {
        "Install the \"Command Line Tools\" of the PostgreSQL installer from postgresql.org."
    } else {
        "Install your distribution's PostgreSQL client package (Debian and Ubuntu: postgresql-client-<version>)."
    };
    let version = if server > 0 {
        format!(", version {server} or newer")
    } else {
        String::new()
    };
    Err(format!(
        "This needs PostgreSQL's {name}{version}, and {have}.\n{how} \
         If it is in an unusual folder, set DBLAZAR_PG_BIN to that folder."
    )
    .into())
}

fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null())
        // English messages: errors are recognised by their text
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Read a tool's messages line by line, each deciding whether to go on. Returns whether it
/// succeeded; it is killed when told to stop.
fn follow(mut c: Command, cx: &JobCx, mut on_line: impl FnMut(&str) -> bool) -> JobResult<bool> {
    let program = c.get_program().to_string_lossy().into_owned();
    let failed = |e: std::io::Error| JobError::Failed(format!("{program}: {e}"));
    let mut child = c.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(failed)?;
    let (tx, rx) = channel::<String>();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            use std::io::BufRead;
            let mut lines = std::io::BufReader::new(err);
            let mut buf = Vec::new();
            // Bytes: names in the messages may be in any encoding.
            while lines.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
                if tx.send(String::from_utf8_lossy(&buf).trim_end().to_string()).is_err() {
                    break;
                }
                buf.clear();
            }
        });
    }
    loop {
        let go_on = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => on_line(&line),
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if !go_on || cx.is_canceled() {
            let _ = child.kill();
            let _ = child.wait();
            cx.check()?;
            return Ok(false);
        }
    }
    Ok(child.wait().map_err(failed)?.success())
}

/// The table of contents of a backup, read by the first tool (at least `min_major`, if there is
/// one) that understands the file.
fn read_archive(tools: &[Tool], file: &str, min_major: u32) -> JobResult<(Tool, String)> {
    if !Path::new(file).is_file() {
        return Err(format!("File not found: {file}").into());
    }
    pick(tools, "pg_restore", min_major)?;
    let mut last = String::new();
    for t in tools.iter().filter(|t| t.major >= min_major) {
        let out = command(&t.path)
            .arg("--list")
            .arg(file)
            .output()
            .map_err(|e| JobError::Failed(format!("{}: {e}", t.path.display())))?;
        if out.status.success() {
            return Ok((t.clone(), String::from_utf8_lossy(&out.stdout).into_owned()));
        }
        last = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }
    if last.contains("text format dump") {
        return Err(
            "This is an SQL script, not a pg_dump archive. Run it with psql: psql -d <new database> -f <file>".into(),
        );
    }
    Err(last.trim_start_matches("pg_restore: error: ").into())
}

/// Reads the header of `pg_restore --list`.
fn contents(list: &str) -> JobOutput {
    let header = |key: &str| {
        list.lines()
            .take_while(|l| l.starts_with(';'))
            .find_map(|l| l.trim_start_matches([';', ' ']).strip_prefix(key))
            .map(|v| v.trim().to_string())
    };
    let database = header("dbname:");
    let tables = entries(list)
        .filter(|l| l.contains(" TABLE ") && !l.contains(" TABLE DATA "))
        .count();
    let mut text = format!(
        "Backup of {}, {tables} table{}",
        database.as_deref().unwrap_or("a database"),
        if tables == 1 { "" } else { "s" }
    );
    if let Some(at) = header("Archive created at") {
        text.push_str(&format!(", made {at}"));
    }
    if let Some(v) = header("Dumped from database version:") {
        text.push_str(&format!(", PostgreSQL {v}"));
    }
    text.push('.');
    JobOutput::Contents { database, text }
}

fn entries(list: &str) -> impl Iterator<Item = &str> {
    list.lines().filter(|l| !l.starts_with(';') && !l.trim().is_empty())
}

// ------------------------------------------------------------------ SQL

fn literal(s: &str) -> String {
    // E'' reads the same whatever standard_conforming_strings says.
    format!("E'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

fn ident(s: &str) -> String {
    Dialect::Postgres.quote_ident(s)
}

fn failed(e: PgError) -> JobError {
    JobError::Failed(e.to_string())
}

/// `ALTER … SET` for one stored `name=value`, as pg_dump writes it.
fn set_clause(config: &str) -> Option<String> {
    /// Stored as a list whose items are already quoted.
    const QUOTED_LISTS: [&str; 5] = [
        "local_preload_libraries",
        "search_path",
        "session_preload_libraries",
        "temp_tablespaces",
        "unix_socket_directories",
    ];
    let (name, value) = config.split_once('=')?;
    let quoted_name: Vec<String> = name.split('.').map(ident).collect();
    let value = if QUOTED_LISTS.contains(&name.to_lowercase().as_str()) && !value.is_empty() {
        value.to_string()
    } else {
        literal(value)
    };
    Some(format!("SET {} TO {value}", quoted_name.join(".")))
}

/// What a database has that is not in its backup, so replacing it must carry it over.
#[derive(Default)]
struct Traits {
    /// Options of `CREATE DATABASE`.
    create: String,
    connection_limit: String,
    /// (grantee or PUBLIC, privilege, with grant option); None = the default privileges.
    grants: Option<Vec<(String, String, bool)>>,
    /// (role, `name=value`)
    settings: Vec<(Option<String>, String)>,
}

struct PgJob<'a> {
    s: &'a PgSettings,
    password: Option<&'a str>,
    cx: &'a JobCx,
}

impl PgJob<'_> {
    async fn connect(&self, database: &str) -> JobResult<Conn> {
        Ok(connect(self.s, self.password, Some(database)).await?)
    }

    /// A connection to do the housekeeping from.
    async fn admin(&self) -> JobResult<Conn> {
        match self.connect("postgres").await {
            Ok(c) => Ok(c),
            Err(e) => self.connect("template1").await.map_err(|_| e),
        }
    }

    /// A tool set up to reach `database`. The password goes through the environment, which
    /// other users cannot read, unlike the command line.
    fn tool(&self, t: &Tool, database: &str) -> Command {
        let mut c = command(&t.path);
        let ssl = match self.s.ssl {
            PgSsl::Prefer => "prefer",
            PgSsl::Disable => "disable",
            PgSsl::Require => "require",
            PgSsl::VerifyFull => "verify-full",
        };
        c.env("PGHOST", self.s.host.trim())
            .env("PGPORT", self.s.port().to_string())
            .env("PGUSER", self.s.user.trim())
            .env("PGPASSWORD", self.password.unwrap_or_default())
            .env("PGSSLMODE", ssl)
            .env("PGCONNECT_TIMEOUT", "15")
            .env("PGAPPNAME", "dblazar");
        for v in ["PGSERVICE", "PGOPTIONS", "PGHOSTADDR"] {
            c.env_remove(v);
        }
        if self.s.ssl == PgSsl::VerifyFull && t.major >= 16 && std::env::var_os("PGSSLROOTCERT").is_none() {
            // As DBlazar's own connection does: trust what the system trusts.
            c.env("PGSSLROOTCERT", "system");
        }
        // A connection string, because a plain name holding `=` would be read as one.
        let name = database.replace('\\', "\\\\").replace('\'', "\\'");
        c.args(["--verbose", "--no-password", "--dbname"])
            .arg(format!("dbname='{name}'"));
        c
    }

    async fn backup(&self, database: &str, file: &str, overwrite: bool) -> JobResult {
        let new = NewFile::create(file, overwrite)?;
        let mut conn = self.connect(database).await?;
        let server = server_major(&mut conn).await?;
        let tables = conn
            .rows(
                "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind = 'r' AND c.relpersistence <> 't' \
                 AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'",
            )
            .await
            .map_err(failed)?;
        let tables: usize = first(&tables).and_then(|n| n.parse().ok()).unwrap_or(0);
        conn.close().await;
        self.cx.check()?;

        let tool = pick(&tools("pg_dump"), "pg_dump", server)?;
        self.cx.progress(None, "Reading the schema…");
        let mut c = self.tool(&tool, database);
        c.args(["--format=custom", "--file"]).arg(&new.partial);
        let mut n = 0;
        let mut errors = Errors::new("pg_dump");
        let ok = follow(c, self.cx, |line| {
            errors.read(line);
            if let Some(t) = line.strip_prefix("pg_dump: dumping contents of table ") {
                let fraction = (tables > 0).then(|| (n as f32 / tables as f32).min(0.99));
                n += 1;
                self.cx
                    .progress(fraction, format!("Table {n} of {}: {t}", tables.max(n)));
            }
            true
        })?;
        if !ok {
            return Err(errors.text().into());
        }
        let size = new.place()?;
        Ok(JobOutput::Finished(format!(
            "Backed up {database}: {} ({})",
            file.trim(),
            size_text(size)
        )))
    }

    async fn restore(&self, file: &str, database: &str, replace: bool, owners: bool) -> JobResult {
        if database.is_empty() {
            return Err("Give the restored database a name.".into());
        }
        if database.len() > MAX_NAME {
            return Err(format!("PostgreSQL allows names of up to {MAX_NAME} bytes.").into());
        }
        if SYSTEM_DATABASES.contains(&database) {
            return Err(format!("{database} belongs to the server itself; restore under another name.").into());
        }
        let mut admin = self.admin().await?;
        let server = server_major(&mut admin).await?;
        let exists = exists(&mut admin, database).await?;
        if exists && !replace {
            return Err(format!("The database {database} already exists.").into());
        }
        let (tool, list) = read_archive(&tools("pg_restore"), file, server)?;
        let total = entries(&list).count();
        let traits = if exists {
            traits_of(&mut admin, database, server).await?
        } else {
            Traits::default()
        };
        self.cx.check()?;

        self.cx.progress(None, "Creating the database…");
        let temp = temp_name(database, "restoring", MAX_NAME);
        exec(
            &mut admin,
            &format!("CREATE DATABASE {} TEMPLATE template0{}", ident(&temp), traits.create),
        )
        .await?;
        // Before any data arrives: it must never be open to more people than the old database.
        let result = match protect(&mut admin, &temp, &traits).await {
            Ok(()) => self.fill(&tool, file, &temp, total, owners),
            Err(e) => Err(e),
        };
        // It sat idle for the whole restore.
        admin = match self.admin().await {
            Ok(c) => c,
            Err(e) => {
                let why = result.err().unwrap_or(e);
                return Err(format!("{why}\nThe unfinished database {temp} is still there; drop it by hand.").into());
            }
        };
        let result = result.and_then(|()| self.cx.check());
        if let Err(e) = result {
            return Err(self.discard(&mut admin, &temp, e).await);
        }
        self.cx.progress(None, "Finishing…");
        let missing = apply_settings(&mut admin, &temp, &traits).await;
        let mut done = match self.swap(&mut admin, &temp, database, exists).await {
            Ok(d) => d,
            Err(e) => return Err(self.discard(&mut admin, &temp, e).await),
        };
        if !missing.is_empty() {
            done.push_str(&format!(
                ". These settings of the old database could not be carried over: {}",
                missing.join("; ")
            ));
        }
        admin.close().await;
        Ok(JobOutput::Finished(done))
    }

    /// Run `pg_restore` into the new, empty database.
    fn fill(&self, tool: &Tool, file: &str, temp: &str, total: usize, owners: bool) -> JobResult<()> {
        let mut c = self.tool(tool, temp);
        if !owners {
            c.args(["--no-owner", "--no-privileges"]);
        }
        c.arg(file);
        let mut n = 0;
        let mut errors = Errors::new("pg_restore");
        let ok = follow(c, self.cx, |line| {
            // The first real error decides; no point in restoring the rest.
            if errors.read(line) {
                return false;
            }
            let step = line.strip_prefix("pg_restore: ").unwrap_or("");
            if step.starts_with("creating ") || step.starts_with("processing data for table ") {
                n += 1;
                let fraction = (total > 0).then(|| (n as f32 / total as f32).min(0.99));
                self.cx.progress(fraction, format!("Restoring: {step}"));
            }
            true
        })?;
        if ok || errors.only_harmless() {
            return Ok(());
        }
        let mut text = errors.text();
        if text.contains("role \"") && text.contains("does not exist") {
            text.push_str("\nTo restore without the original owners, untick \"Owners and permissions\".");
        }
        Err(text.into())
    }

    async fn discard(&self, admin: &mut Conn, temp: &str, why: JobError) -> JobError {
        self.cx.progress(None, "Cleaning up…");
        match drop_database(admin, temp).await {
            Ok(()) => why,
            Err(e) => JobError::Failed(format!(
                "{why}\nThe unfinished database {temp} could not be removed ({e}); drop it by hand."
            )),
        }
    }

    /// Give the restored database its name, taking it from the old one if there is one.
    async fn swap(&self, admin: &mut Conn, temp: &str, database: &str, exists: bool) -> JobResult<String> {
        let (new, name) = (ident(temp), ident(database));
        let rename = format!("ALTER DATABASE {new} RENAME TO {name}");
        if !exists {
            // Something may still be looking at the new database (autovacuum).
            retry_in_use(admin, temp, &rename).await?;
            return Ok(format!("Restored {database}"));
        }
        self.cx.progress(None, "Replacing the old database…");
        let old_name = temp_name(database, "replaced", MAX_NAME);
        let old = ident(&old_name);
        exec(admin, &format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await?;
        let mut renamed = false;
        let mut result = retry_in_use(admin, database, &format!("ALTER DATABASE {name} RENAME TO {old}")).await;
        if result.is_ok() {
            renamed = true;
            result = retry_in_use(admin, temp, &rename).await;
        }
        if let Err(e) = result {
            let mut undo = Vec::new();
            if renamed {
                undo.push(format!("ALTER DATABASE {old} RENAME TO {name}"));
            }
            undo.push(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true"));
            for sql in undo {
                if let Err(u) = exec(admin, &sql).await {
                    return Err(format!(
                        "{e}\nPutting the old database back failed too: {u}\nIt is complete. Run this to use it again: {sql}"
                    )
                    .into());
                }
            }
            return Err(e);
        }
        Ok(match drop_database(admin, &old_name).await {
            Ok(()) => format!("Restored {database}, replacing the old one"),
            Err(e) => {
                format!("Restored {database}. The old one could not be removed and is still there as {old_name}: {e}")
            }
        })
    }
}

/// Collects the errors among a tool's messages.
struct Errors {
    prefix: String,
    lines: Vec<String>,
    harmless: usize,
    /// The last error, whose DETAIL lines may follow, was a real one.
    open: bool,
    last: String,
}

impl Errors {
    fn new(tool: &str) -> Errors {
        Errors {
            prefix: format!("{tool}: "),
            lines: Vec::new(),
            harmless: 0,
            open: false,
            last: String::new(),
        }
    }

    /// Returns true once a real error is complete.
    fn read(&mut self, line: &str) -> bool {
        let Some(rest) = line.strip_prefix(&self.prefix) else {
            if self.open {
                self.lines.push(line.to_string());
            }
            // "Command was: …" ends the report of an SQL error.
            return self.open && line.starts_with("Command was:");
        };
        self.last = rest.to_string();
        let had_error = self.open;
        self.open = false;
        if let Some(e) = rest.strip_prefix("error: ") {
            if e.contains(HARMLESS) {
                self.harmless += 1;
            } else {
                self.lines
                    .push(e.trim_start_matches("could not execute query: ").to_string());
                self.open = true;
            }
        }
        had_error
    }

    fn only_harmless(&self) -> bool {
        self.lines.is_empty() && self.harmless > 0
    }

    fn text(&self) -> String {
        if self.lines.is_empty() {
            // Before version 12 errors were not marked; the last message says what happened.
            return format!("{}{}", self.prefix, self.last);
        }
        let mut s = self.lines.join("\n");
        if s.chars().count() > 1500 {
            s = s.chars().take(1500).chain("…".chars()).collect();
        }
        s
    }
}

fn first(rows: &[Vec<Option<String>>]) -> Option<&str> {
    rows.first()?.first()?.as_deref()
}

async fn exec(conn: &mut Conn, sql: &str) -> JobResult<()> {
    conn.rows(sql).await.map(|_| ()).map_err(failed)
}

async fn server_major(conn: &mut Conn) -> JobResult<u32> {
    let rows = conn.rows("SHOW server_version_num").await.map_err(failed)?;
    Ok(first(&rows).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0) / 10_000)
}

async fn exists(conn: &mut Conn, database: &str) -> JobResult<bool> {
    let sql = format!("SELECT 1 FROM pg_database WHERE datname = {}", literal(database));
    Ok(!conn.rows(&sql).await.map_err(failed)?.is_empty())
}

/// Run something that needs `database` to be unused, disconnecting whoever uses it.
async fn retry_in_use(conn: &mut Conn, database: &str, sql: &str) -> JobResult<()> {
    let kick = format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = {} AND pid <> pg_backend_pid()",
        literal(database)
    );
    let started = Instant::now();
    loop {
        // Refused for the connections of roles above ours; then there is no point in waiting.
        let kicked = conn.rows(&kick).await;
        match conn.rows(sql).await {
            Ok(_) => return Ok(()),
            // object_in_use
            Err(PgError::Server(m)) if m.code == "55006" && kicked.is_ok() && started.elapsed() < IN_USE_TIMEOUT => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => {
                let why = kicked.err().map(|k| format!("\n{k}")).unwrap_or_default();
                return Err(format!("{e}{why}").into());
            }
        }
    }
}

async fn drop_database(conn: &mut Conn, database: &str) -> JobResult<()> {
    let sql = format!("DROP DATABASE IF EXISTS {}", ident(database));
    retry_in_use(conn, database, &sql).await
}

async fn traits_of(conn: &mut Conn, database: &str, server: u32) -> JobResult<Traits> {
    let (provider, locale) = match server {
        17.. => ("datlocprovider", "datlocale"),
        15..=16 => ("datlocprovider", "daticulocale"),
        _ => ("'c'", "NULL"),
    };
    let which = format!("WHERE d.datname = {}", literal(database));
    let rows = conn
        .rows(&format!(
            "SELECT pg_get_userbyid(d.datdba), pg_encoding_to_char(d.encoding), d.datcollate, d.datctype, \
             {provider}, {locale}, d.datconnlimit, t.spcname, d.datacl IS NOT NULL \
             FROM pg_database d JOIN pg_tablespace t ON t.oid = d.dattablespace {which}"
        ))
        .await
        .map_err(failed)?;
    let row = rows.first().ok_or("The database disappeared.")?;
    let col = |i: usize| row.get(i).and_then(|v| v.as_deref()).unwrap_or_default();
    let mut create = format!(
        " OWNER {} ENCODING {} LC_COLLATE {} LC_CTYPE {}",
        ident(col(0)),
        literal(col(1)),
        literal(col(2)),
        literal(col(3))
    );
    // Naming the default takes a privilege ordinary roles don't have.
    if col(7) != "pg_default" {
        create.push_str(&format!(" TABLESPACE {}", ident(col(7))));
    }
    match col(4) {
        "i" => create.push_str(&format!(" LOCALE_PROVIDER icu ICU_LOCALE {}", literal(col(5)))),
        "b" => create.push_str(&format!(" LOCALE_PROVIDER builtin BUILTIN_LOCALE {}", literal(col(5)))),
        _ => {}
    }
    let mut traits = Traits {
        create,
        connection_limit: col(6).to_string(),
        ..Default::default()
    };
    if col(8) == "t" {
        let rows = conn
            .rows(&format!(
                "SELECT CASE a.grantee WHEN 0 THEN NULL ELSE pg_get_userbyid(a.grantee) END, a.privilege_type, \
                 a.is_grantable FROM pg_database d, aclexplode(d.datacl) a {which}"
            ))
            .await
            .map_err(failed)?;
        let grants = rows.into_iter().filter_map(|r| {
            let mut r = r.into_iter();
            let grantee = r.next()?.map_or_else(|| "PUBLIC".to_string(), |g| ident(&g));
            Some((grantee, r.next()??, r.next()?.as_deref() == Some("t")))
        });
        traits.grants = Some(grants.collect());
    }
    let rows = conn
        .rows(&format!(
            "SELECT r.rolname, unnest(s.setconfig) FROM pg_db_role_setting s \
             JOIN pg_database d ON d.oid = s.setdatabase LEFT JOIN pg_roles r ON r.oid = s.setrole {which}"
        ))
        .await
        .map_err(failed)?;
    traits.settings = rows
        .into_iter()
        .filter_map(|r| {
            let mut r = r.into_iter();
            Some((r.next()?, r.next()??))
        })
        .collect();
    Ok(traits)
}

/// Give the new database the privileges of the old one.
async fn protect(conn: &mut Conn, database: &str, traits: &Traits) -> JobResult<()> {
    let Some(grants) = &traits.grants else { return Ok(()) };
    let db = ident(database);
    exec(conn, &format!("REVOKE ALL ON DATABASE {db} FROM PUBLIC")).await?;
    for (to, privilege, grantable) in grants {
        let option = if *grantable { " WITH GRANT OPTION" } else { "" };
        exec(conn, &format!("GRANT {privilege} ON DATABASE {db} TO {to}{option}")).await?;
    }
    Ok(())
}

/// `ALTER DATABASE … SET` and the connection limit. After the data, because something like
/// `default_transaction_read_only` would block it. Returns what did not work.
async fn apply_settings(conn: &mut Conn, database: &str, traits: &Traits) -> Vec<String> {
    let db = ident(database);
    let mut all = Vec::new();
    if !matches!(traits.connection_limit.as_str(), "" | "-1") {
        all.push(format!(
            "ALTER DATABASE {db} CONNECTION LIMIT {}",
            traits.connection_limit
        ));
    }
    for (role, config) in &traits.settings {
        let Some(set) = set_clause(config) else { continue };
        all.push(match role {
            Some(r) => format!("ALTER ROLE {} IN DATABASE {db} {set}", ident(r)),
            None => format!("ALTER DATABASE {db} {set}"),
        });
    }
    let mut missing = Vec::new();
    for sql in all {
        if let Err(e) = exec(conn, &sql).await {
            missing.push(format!("{sql} ({e})"));
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(major: u32) -> Tool {
        Tool {
            path: format!("/pg{major}").into(),
            major,
        }
    }

    #[test]
    fn versions() {
        assert_eq!(
            major_version("pg_dump (PostgreSQL) 16.16 (Ubuntu 16.16-0ubuntu0.24.04.1)"),
            Some(16)
        );
        assert_eq!(major_version("pg_restore (PostgreSQL) 18beta1"), Some(18));
        assert_eq!(major_version("something else"), None);
        let have = [tool(14), tool(16), tool(17)];
        assert_eq!(pick(&have, "pg_dump", 15).map(|t| t.major), Ok(16));
        let e = pick(&have, "pg_dump", 18).unwrap_err().to_string();
        assert!(
            e.contains("version 18 or newer") && e.contains("only version 17"),
            "{e}"
        );
        assert!(
            pick(&[], "pg_dump", 16)
                .unwrap_err()
                .to_string()
                .contains("not installed")
        );
    }

    #[test]
    fn archive_header() {
        let list = ";\n; Archive created at 2026-12-28 17:45:00 UTC\n;     dbname: sales\n;     TOC Entries: 9\n\
                    ;     Dumped from database version: 16.16\n;\n;\n; Selected TOC Entries:\n;\n\
                    215; 1259 16385 TABLE public t postgres\n3345; 0 16385 TABLE DATA public t postgres\n";
        assert_eq!(
            contents(list),
            JobOutput::Contents {
                database: Some("sales".into()),
                text: "Backup of sales, 1 table, made 2026-12-28 17:45:00 UTC, PostgreSQL 16.16.".into()
            }
        );
    }

    #[test]
    fn real_errors_end_a_restore_and_harmless_ones_do_not() {
        let mut e = Errors::new("pg_restore");
        assert!(!e.read(
            "pg_restore: error: could not execute query: ERROR:  unrecognized configuration parameter \"transaction_timeout\""
        ));
        assert!(!e.read("Command was: SET transaction_timeout = 0;"));
        assert!(e.only_harmless());
        assert!(!e.read("pg_restore: creating TABLE \"public.error: x\""));
        assert!(e.only_harmless());
        assert!(!e.read("pg_restore: error: could not execute query: ERROR:  role \"bob\" does not exist"));
        assert!(e.read("Command was: ALTER TABLE public.t OWNER TO bob;"));
        assert!(!e.only_harmless());
        assert!(e.text().starts_with("ERROR:  role \"bob\""), "{}", e.text());
        assert!(!e.text().contains("transaction_timeout"));
    }

    #[test]
    fn settings_are_quoted_as_pg_dump_does() {
        assert_eq!(set_clause("work_mem=64MB").as_deref(), Some("SET work_mem TO E'64MB'"));
        assert_eq!(
            set_clause("search_path=\"My Schema\", public").as_deref(),
            Some("SET search_path TO \"My Schema\", public")
        );
        assert_eq!(
            set_clause("app.user=o'x").as_deref(),
            Some("SET app.\"user\" TO E'o''x'")
        );
        assert_eq!(set_clause("nonsense"), None);
    }
}
