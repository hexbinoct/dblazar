//! SQL Server backup and restore (`BACKUP` / `RESTORE DATABASE`). The server reads and writes the
//! file, so paths are the server's.
//!
//! Backups are always `COPY_ONLY`: one made by hand must not become the base of somebody's
//! scheduled differential backups.

use futures_util::TryStreamExt;
use tiberius::{QueryItem, Row};

use super::{Conn, connect, is_connection_error, quote_bracket, server_message};
use crate::backup::{JobCx, JobError, JobOutput, JobResult, JobSpec, safe_file_name, temp_name};
use crate::profile::MsSqlSettings;

/// Rolling back a stopped `BACKUP`/`RESTORE` takes the server a moment.
const STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const SYSTEM_DATABASES: [&str; 4] = ["master", "model", "msdb", "tempdb"];
/// "%d percent processed."
const PERCENT_PROCESSED: u32 = 3211;
/// "%ls is terminating abnormally.": follows the message that says why.
const TERMINATING: u32 = 3013;

struct Server<'a> {
    settings: &'a MsSqlSettings,
    password: Option<&'a str>,
    client: Conn,
    cx: &'a JobCx,
    /// Files of the database being restored.
    files: Vec<String>,
}

pub(crate) async fn run(s: &MsSqlSettings, password: Option<&str>, spec: &JobSpec, cx: &JobCx) -> JobResult {
    let mut server = Server {
        settings: s,
        password,
        client: connect(s, password, Some("master")).await?,
        cx,
        files: Vec::new(),
    };
    // 5 = Azure SQL Database
    if server
        .number("SELECT CAST(SERVERPROPERTY('EngineEdition') AS int)")
        .await?
        == Some(5)
    {
        return Err("Azure SQL Database makes its own backups; restore them in the Azure portal.".into());
    }
    match spec {
        JobSpec::ServerFiles => server.files().await,
        JobSpec::Inspect { file } => {
            let set = server.newest_full_backup(file.trim()).await?;
            Ok(JobOutput::Contents {
                text: set.describe(),
                database: Some(set.database),
            })
        }
        JobSpec::Backup {
            database,
            file,
            overwrite,
        } => server.backup(database, file.trim(), *overwrite).await,
        JobSpec::Restore {
            file,
            database,
            replace,
            ..
        } => server.restore(file.trim(), database.trim(), *replace).await,
    }
}

/// One backup in a backup file (a file can hold several).
struct BackupSet {
    position: i16,
    database: String,
    finished: String,
    version: i32,
    checksums: bool,
    others: usize,
}

impl BackupSet {
    fn describe(&self) -> String {
        let mut s = format!(
            "Full backup of {}, finished {}, SQL Server version {}.",
            self.database, self.finished, self.version
        );
        if self.others > 0 {
            s.push_str(&format!(" The newest of {} backups in this file.", self.others + 1));
        }
        s
    }
}

struct DataFile {
    logical: String,
    /// `D` data, `L` log, `S` filestream/in-memory folder.
    kind: String,
}

fn literal(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

fn text(row: &Row, col: &str) -> String {
    row.try_get::<&str, _>(col)
        .ok()
        .flatten()
        .unwrap_or_default()
        .to_string()
}

/// Folder of a path in the server's style, with its separator.
fn folder_of(path: &str) -> Option<&str> {
    path.rfind(['/', '\\']).and_then(|i| path.get(..=i))
}

fn with_separator(folder: &str) -> String {
    if folder.ends_with(['/', '\\']) {
        folder.to_string()
    } else if folder.contains('\\') {
        format!("{folder}\\")
    } else {
        format!("{folder}/")
    }
}

/// Where each file of a restored database goes. The names are new, so they never collide with
/// the files of the database being replaced.
fn placement(files: &[DataFile], base: &str, data: &str, log: &str) -> Vec<(String, String)> {
    let (mut n_data, mut n_log, mut n_other) = (0, 0, 0);
    let numbered = |n: &mut i32| {
        *n += 1;
        if *n == 1 { String::new() } else { format!("_{n}") }
    };
    files
        .iter()
        .map(|f| {
            let to = match f.kind.as_str() {
                "L" => format!("{log}{base}_log{}.ldf", numbered(&mut n_log)),
                "D" => {
                    let n = numbered(&mut n_data);
                    format!("{data}{base}{n}.{}", if n.is_empty() { "mdf" } else { "ndf" })
                }
                _ => format!("{data}{base}_files{}", numbered(&mut n_other)),
            };
            (f.logical.clone(), to)
        })
        .collect()
}

impl Server<'_> {
    async fn rows(&mut self, sql: &str) -> JobResult<Vec<Row>> {
        let failed = |e: tiberius::error::Error| JobError::Failed(server_message(&e));
        self.client
            .simple_query(sql)
            .await
            .map_err(failed)?
            .into_first_result()
            .await
            .map_err(failed)
    }

    async fn number(&mut self, sql: &str) -> JobResult<Option<i32>> {
        let rows = self.rows(sql).await?;
        Ok(rows.first().and_then(|r| r.try_get(0).ok().flatten()))
    }

    async fn string(&mut self, sql: &str) -> JobResult<Option<String>> {
        let rows = self.rows(sql).await?;
        Ok(rows
            .first()
            .and_then(|r| r.try_get::<&str, _>(0).ok().flatten())
            .map(str::to_string))
    }

    /// Run a statement, reporting its percentage as part of `span` (0…1) and heeding Stop.
    async fn exec(&mut self, sql: &str, doing: &str, span: Option<(f32, f32)>) -> JobResult<()> {
        self.cx.progress(span.map(|s| s.0), doing);
        let mut stream = self
            .client
            .simple_query_unforwarded(sql)
            .await
            .map_err(|e| JobError::Failed(server_message(&e)))?;
        let mut errors: Vec<String> = Vec::new();
        loop {
            let item = tokio::select! {
                biased;
                // Only statements with a percentage may be stopped; the rest are quick.
                () = self.cx.canceled(), if span.is_some() => break,
                item = stream.try_next() => item,
            };
            match item {
                Ok(Some(QueryItem::Message(m))) if m.is_error => {
                    if m.number != TERMINATING || errors.is_empty() {
                        errors.push(format!("{} (Msg {})", m.message, m.number));
                    }
                }
                Ok(Some(QueryItem::Message(m))) if m.number == PERCENT_PROCESSED => {
                    let digits: String = m.message.chars().filter(char::is_ascii_digit).collect();
                    if let (Ok(p), Some((from, to))) = (digits.parse::<f32>(), span) {
                        self.cx.progress(Some(from + (to - from) * p.min(100.0) / 100.0), doing);
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    return if errors.is_empty() {
                        Ok(())
                    } else {
                        Err(errors.join("\n").into())
                    };
                }
                Err(e) => {
                    if is_connection_error(&e) || errors.is_empty() {
                        errors.push(server_message(&e));
                    }
                    return Err(errors.join("\n").into());
                }
            }
        }
        drop(stream);
        self.cx.progress(None, "Stopping…");
        let stopped = tokio::time::timeout(STOP_TIMEOUT, self.client.cancel_query()).await;
        if !matches!(stopped, Ok(Ok(()))) {
            // Closing the connection makes the server give up too.
            self.reconnect().await?;
        }
        Err(JobError::Canceled)
    }

    async fn reconnect(&mut self) -> JobResult<()> {
        self.client = connect(self.settings, self.password, Some("master")).await?;
        Ok(())
    }

    async fn files(&mut self) -> JobResult {
        let known = self
            .string("SELECT CAST(SERVERPROPERTY('InstanceDefaultBackupPath') AS nvarchar(4000))")
            .await?;
        let folder = match known {
            Some(f) => Some(f),
            // Before SQL Server 2019 only the registry knows.
            None => self
                .rows(
                    "SET NOCOUNT ON; DECLARE @d nvarchar(4000); EXEC master.dbo.xp_instance_regread \
                     N'HKEY_LOCAL_MACHINE', N'Software\\Microsoft\\MSSQLServer\\MSSQLServer', \
                     N'BackupDirectory', @d OUTPUT, 'no_output'; SELECT @d",
                )
                .await
                .ok()
                .and_then(|r| r.first()?.try_get::<&str, _>(0).ok()?.map(str::to_string)),
        }
        .map(|f| with_separator(&f));
        let mut backups = Vec::new();
        if let Some(f) = &folder {
            // Not every login may list folders; typing the path still works.
            let sql = format!("EXEC master.sys.xp_dirtree {}, 1, 1", literal(f));
            for row in self.rows(&sql).await.unwrap_or_default() {
                let name = text(&row, "subdirectory");
                let is_file = row.try_get::<i32, _>("file").ok().flatten() == Some(1);
                if is_file && name.to_lowercase().ends_with(".bak") {
                    backups.push(format!("{f}{name}"));
                }
            }
        }
        backups.sort_by_key(|b| b.to_lowercase());
        Ok(JobOutput::ServerFiles { folder, backups })
    }

    /// Is there a file or folder of this name?
    async fn file_exists(&mut self, file: &str) -> bool {
        let sql = format!("EXEC master.sys.xp_fileexist {}", literal(file));
        let rows = self.rows(&sql).await.unwrap_or_default();
        // `bit` or `tinyint`, depending on the version
        rows.first().is_some_and(|r| {
            // file exists, is a folder
            (0..2).any(|i| {
                r.try_get::<bool, _>(i).ok().flatten() == Some(true) || r.try_get::<u8, _>(i).ok().flatten() == Some(1)
            })
        })
    }

    async fn backup(&mut self, database: &str, file: &str, overwrite: bool) -> JobResult {
        if database.eq_ignore_ascii_case("tempdb") {
            return Err("tempdb is emptied at every start and cannot be backed up.".into());
        }
        if file.is_empty() {
            return Err("Choose a file on the server.".into());
        }
        if !overwrite && self.file_exists(file).await {
            return Err(format!("{file} already exists on the server.").into());
        }
        // NOINIT adds to a file that exists after all (if the check above was not allowed).
        let media = if overwrite { "FORMAT, INIT" } else { "NOFORMAT, NOINIT" };
        // Express Edition (4) cannot compress.
        let express = self
            .number("SELECT CAST(SERVERPROPERTY('EngineEdition') AS int)")
            .await?
            == Some(4);
        let compress = if express { "" } else { "COMPRESSION, " };
        let disk = literal(file);
        let sql = format!(
            "BACKUP DATABASE {} TO DISK = {disk} WITH COPY_ONLY, {media}, CHECKSUM, {compress}STATS = 2",
            quote_bracket(database)
        );
        let result = self.exec(&sql, "Backing up…", Some((0.0, 0.8))).await;
        if matches!(result, Err(JobError::Canceled)) && self.file_exists(file).await {
            return Err(format!("Stopped. There is an incomplete file on the server: {file}").into());
        }
        result?;
        let set = self.newest_full_backup(file).await?;
        self.exec(
            &format!(
                "RESTORE VERIFYONLY FROM DISK = {disk} WITH FILE = {}, CHECKSUM, STATS = 5",
                set.position
            ),
            "Checking the backup…",
            Some((0.8, 1.0)),
        )
        .await
        .map_err(|e| match e {
            JobError::Canceled => JobError::Failed(format!("The backup is complete, but was not checked: {file}")),
            JobError::Failed(e) => JobError::Failed(format!("The backup was written but failed its check: {e}")),
        })?;
        Ok(JobOutput::Finished(format!(
            "Backed up {database} and checked it: {file} (on the server)"
        )))
    }

    async fn newest_full_backup(&mut self, file: &str) -> JobResult<BackupSet> {
        if file.is_empty() {
            return Err("Choose a file on the server.".into());
        }
        let rows = self
            .rows(&format!("RESTORE HEADERONLY FROM DISK = {}", literal(file)))
            .await?;
        let full: Vec<&Row> = rows
            .iter()
            .filter(|r| r.try_get::<u8, _>("BackupType").ok().flatten() == Some(1))
            .collect();
        let Some(row) = full.last() else {
            return Err("This file holds no full database backup (only log, differential or file backups).".into());
        };
        Ok(BackupSet {
            position: row.try_get::<i16, _>("Position").ok().flatten().unwrap_or(1),
            database: text(row, "DatabaseName"),
            finished: row
                .try_get::<chrono::NaiveDateTime, _>("BackupFinishDate")
                .ok()
                .flatten()
                .map_or_else(
                    || "at an unknown time".into(),
                    |d| d.format("%Y-%m-%d %H:%M").to_string(),
                ),
            version: row
                .try_get::<i32, _>("SoftwareVersionMajor")
                .ok()
                .flatten()
                .unwrap_or(0),
            checksums: row.try_get::<bool, _>("HasBackupChecksums").ok().flatten() == Some(true),
            others: rows.len() - 1,
        })
    }

    /// `ONLINE`, `RESTORING`, …; None when there is no such database.
    async fn state(&mut self, database: &str) -> JobResult<Option<String>> {
        let sql = format!(
            "SELECT state_desc FROM sys.databases WHERE name = {}",
            literal(database)
        );
        self.string(&sql).await
    }

    /// Does this database consist of the files we are restoring? Only then may it be dropped:
    /// somebody could have created one of the same name meanwhile.
    async fn is_ours(&mut self, database: &str) -> JobResult<bool> {
        let files: Vec<String> = self.files.iter().map(|f| literal(f)).collect();
        let sql = format!(
            "SELECT count(*) FROM sys.master_files WHERE database_id = DB_ID({}) AND physical_name IN ({})",
            literal(database),
            files.join(", ")
        );
        Ok(self.number(&sql).await?.unwrap_or(0) > 0)
    }

    /// May this login open it? (An administrator may, unless it is not online.)
    async fn has_access(&mut self, database: &str) -> JobResult<bool> {
        let sql = format!("SELECT HAS_DBACCESS({})", literal(database));
        Ok(self.number(&sql).await? == Some(1))
    }

    /// Folders for the data and log files: those of the database being replaced, else the
    /// server's defaults, else next to `master`.
    async fn folders(&mut self, database: &str) -> JobResult<(String, String)> {
        let mut found = Vec::new();
        for (kind, property) in [(0, "InstanceDefaultDataPath"), (1, "InstanceDefaultLogPath")] {
            let file_of = |db: &str| {
                format!(
                    "SELECT TOP 1 physical_name FROM sys.master_files \
                     WHERE type = {kind} AND database_id = DB_ID({}) ORDER BY file_id",
                    literal(db)
                )
            };
            let mut folder = self
                .string(&file_of(database))
                .await?
                .and_then(|p| folder_of(&p).map(str::to_string));
            if folder.is_none() {
                folder = self
                    .string(&format!("SELECT CAST(SERVERPROPERTY('{property}') AS nvarchar(4000))"))
                    .await?;
            }
            if folder.is_none() {
                folder = self
                    .string(&file_of("master"))
                    .await?
                    .and_then(|p| folder_of(&p).map(str::to_string));
            }
            let folder = folder.ok_or("Could not find out where the server keeps its data files.")?;
            found.push(with_separator(&folder));
        }
        let log = found.pop().unwrap_or_default();
        Ok((found.pop().unwrap_or_default(), log))
    }

    async fn restore(&mut self, file: &str, database: &str, replace: bool) -> JobResult {
        if database.is_empty() {
            return Err("Give the restored database a name.".into());
        }
        if SYSTEM_DATABASES.iter().any(|s| s.eq_ignore_ascii_case(database)) {
            return Err(format!("{database} is a system database; restore it with SQL Server's own tools.").into());
        }
        let old = self.state(database).await?;
        if old.is_some() && !replace {
            return Err(format!("The database {database} already exists.").into());
        }
        if old.as_deref() == Some("ONLINE") && !self.has_access(database).await? {
            return Err(format!(
                "Your login has no access to {database}, so it cannot replace it. \
                 Restore under another name, or ask a server administrator."
            )
            .into());
        }
        let set = self.newest_full_backup(file).await?;
        let from = format!("FROM DISK = {} WITH FILE = {}", literal(file), set.position);
        let files: Vec<DataFile> = self
            .rows(&format!("RESTORE FILELISTONLY {from}"))
            .await?
            .iter()
            .map(|r| DataFile {
                logical: text(r, "LogicalName"),
                kind: text(r, "Type"),
            })
            .collect();
        let (data, log) = self.folders(database).await?;
        let temp = temp_name(database, "restoring", 120);
        // The temporary name ends in a timestamp, which keeps the file names unique as well.
        let stamp = temp.rsplit('_').next().unwrap_or_default();
        let base = format!("{}_{stamp}", safe_file_name(database));
        let placed = placement(&files, &base, &data, &log);
        self.files = placed.iter().map(|(_, to)| to.clone()).collect();
        let moves: String = placed
            .iter()
            .map(|(name, to)| format!(", MOVE {} TO {}", literal(name), literal(to)))
            .collect();
        // Refused for a backup made without checksums.
        let checksum = if set.checksums { ", CHECKSUM" } else { "" };
        self.cx.check()?;
        // Only a replacement needs the detour: renaming takes access to the restored database,
        // which a login that is no administrator may not have.
        let name = if old.is_some() { temp.as_str() } else { database };
        let sql = format!(
            "RESTORE DATABASE {} {from}{moves}{checksum}, STATS = 2",
            quote_bracket(name)
        );
        let restored = self.exec(&sql, "Restoring…", Some((0.0, 1.0))).await;
        if let Err(e) = restored.and_then(|()| self.cx.check()) {
            return Err(self.discard(name, e).await);
        }
        let access = self.has_access(name).await.unwrap_or(true);
        match old {
            None if access => Ok(JobOutput::Finished(format!("Restored {database}"))),
            None => Ok(JobOutput::Finished(format!(
                "Restored {database}, but your login cannot open it, because the backup comes from another owner. \
                 A server administrator can give it to you: ALTER AUTHORIZATION ON DATABASE::{} TO <your login>",
                quote_bracket(database)
            ))),
            Some(_) if !access => {
                let why = format!(
                    "The backup is fine, but it comes from another owner, and only a server administrator may then \
                     put it in the place of {database}. Nothing was changed; you can restore it under another name."
                );
                Err(self.discard(&temp, why.into()).await)
            }
            Some(state) => self.swap(&temp, database, &state).await,
        }
    }

    /// Drop the unfinished database after `why`.
    async fn discard(&mut self, name: &str, why: JobError) -> JobError {
        self.cx.progress(None, "Cleaning up…");
        for attempt in 0..2 {
            if attempt > 0 && self.reconnect().await.is_err() {
                break;
            }
            let gone = match self.is_ours(name).await {
                Ok(false) => true,
                Ok(true) => {
                    let sql = format!("DROP DATABASE {}", quote_bracket(name));
                    self.exec(&sql, "Cleaning up…", None).await.is_ok()
                }
                Err(_) => false,
            };
            if gone {
                return self.delete_files(why).await;
            }
        }
        JobError::Failed(format!(
            "{why}\nThe unfinished database {name} could not be removed. Drop it by hand; \
             that may take a server administrator."
        ))
    }

    /// Dropping a database whose restore did not finish leaves its files on the disk.
    async fn delete_files(&mut self, why: JobError) -> JobError {
        let mut left = Vec::new();
        for file in std::mem::take(&mut self.files) {
            if self.file_exists(&file).await {
                // Works from SQL Server 2017 on.
                let sql = format!("EXEC master.sys.xp_delete_files {}", literal(&file));
                let _ = self.exec(&sql, "Cleaning up…", None).await;
                if self.file_exists(&file).await {
                    left.push(file);
                }
            }
        }
        if left.is_empty() {
            return why;
        }
        JobError::Failed(format!(
            "{why}\nThe server keeps files of the unfinished database; delete them by hand:\n{}",
            left.join("\n")
        ))
    }

    /// Put the restored database in the place of the old one.
    async fn swap(&mut self, temp: &str, database: &str, old_state: &str) -> JobResult {
        let (new, name) = (quote_bracket(temp), quote_bracket(database));
        let rename = format!("USE master; ALTER DATABASE {new} MODIFY NAME = {name}");
        let done = format!("Restored {database}, replacing the old one");
        if old_state != "ONLINE" {
            // Offline, damaged or half restored: it cannot be renamed, but dropped. SQL Server
            // then keeps its files, so even this can be undone.
            if let Err(e) = self
                .exec(&format!("DROP DATABASE {name}"), "Replacing the old database…", None)
                .await
            {
                return Err(self.discard(temp, e).await);
            }
            return match self.exec(&rename, "Replacing the old database…", None).await {
                Ok(()) => Ok(JobOutput::Finished(format!(
                    "{done}. That one was {old_state}, so its files are still on the server"
                ))),
                Err(e) => Err(format!("{e}\nThe restored database is complete, under the name {temp}.").into()),
            };
        }
        let old_name = temp_name(database, "replaced", 120);
        let old = quote_bracket(&old_name);
        // Being *in* the database keeps its single seat for us until it is renamed.
        let take = format!(
            "USE {name}; ALTER DATABASE {name} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
             ALTER DATABASE {name} MODIFY NAME = {old}"
        );
        let mut result = self.exec(&take, "Replacing the old database…", None).await;
        if result.is_ok() {
            result = self.exec(&rename, "Replacing the old database…", None).await;
        }
        if let Err(e) = result {
            // Put the old one back, whichever step failed.
            let back = format!(
                "USE master; IF DB_ID({}) IS NOT NULL AND DB_ID({}) IS NULL ALTER DATABASE {old} MODIFY NAME = {name}; \
                 IF DB_ID({}) IS NOT NULL ALTER DATABASE {name} SET MULTI_USER",
                literal(&old_name),
                literal(database),
                literal(database)
            );
            let undone = self.exec(&back, "Undoing…", None).await;
            let e = self.discard(temp, e).await;
            return Err(match undone {
                Ok(()) => e,
                Err(u) => JobError::Failed(format!(
                    "{e}\nPutting the old database back failed too ({u}). It is complete, under the name {old_name} or {database}."
                )),
            });
        }
        match self
            .exec(&format!("DROP DATABASE {old}"), "Removing the old database…", None)
            .await
        {
            Ok(()) => Ok(JobOutput::Finished(done)),
            Err(e) => Ok(JobOutput::Finished(format!(
                "Restored {database}. The old one could not be removed and is still there as {old_name}: {e}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_to_the_servers_folders_under_new_names() {
        let f = |logical: &str, kind: &str| DataFile {
            logical: logical.into(),
            kind: kind.into(),
        };
        let files = [f("a", "D"), f("b", "D"), f("l", "L"), f("fs", "S")];
        let to: Vec<String> = placement(&files, "sales_1", "D:\\data\\", "E:\\log\\")
            .into_iter()
            .map(|(_, to)| to)
            .collect();
        assert_eq!(
            to,
            [
                "D:\\data\\sales_1.mdf",
                "D:\\data\\sales_1_2.ndf",
                "E:\\log\\sales_1_log.ldf",
                "D:\\data\\sales_1_files"
            ]
        );
    }

    #[test]
    fn server_paths_and_literals() {
        assert_eq!(with_separator("C:\\b"), "C:\\b\\");
        assert_eq!(with_separator("/var/opt"), "/var/opt/");
        assert_eq!(with_separator("/var/opt/"), "/var/opt/");
        assert_eq!(folder_of("C:\\d\\x.mdf"), Some("C:\\d\\"));
        assert_eq!(literal("it's"), "N'it''s'");
    }
}
