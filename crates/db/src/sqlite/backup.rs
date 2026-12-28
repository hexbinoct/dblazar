//! SQLite backup and restore with its online backup API: works while others use the database,
//! and writes the target in one transaction.

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};

use crate::backup::{JobCx, JobError, JobOutput, JobResult, JobSpec, NewFile, same_file, size_text};

const PAGES_PER_STEP: i32 = 2000;
/// How long another program may hold a lock before the job gives up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn run(path: &str, spec: &JobSpec, cx: &JobCx) -> JobResult {
    match spec {
        JobSpec::ServerFiles => Ok(JobOutput::ServerFiles {
            folder: None,
            backups: Vec::new(),
        }),
        JobSpec::Inspect { file } => inspect(file),
        JobSpec::Backup { file, overwrite, .. } => backup(path, file, *overwrite, cx),
        JobSpec::Restore {
            file,
            database,
            replace,
            ..
        } => restore(file, database, *replace, cx),
    }
}

fn failed(e: impl std::fmt::Display) -> JobError {
    JobError::Failed(e.to_string())
}

fn open_to_read(file: &str) -> JobResult<Connection> {
    if !Path::new(file).is_file() {
        return Err(format!("File not found: {file}").into());
    }
    let conn = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(failed)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(failed)?;
    Ok(conn)
}

/// SQLite's own check of the file's structure.
fn verify(conn: &Connection) -> JobResult<()> {
    let r: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(failed)?;
    if r == "ok" {
        Ok(())
    } else {
        Err(format!("The file is damaged: {r}").into())
    }
}

fn inspect(file: &str) -> JobResult {
    let conn = open_to_read(file)?;
    verify(&conn)?;
    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )
        .map_err(failed)?;
    let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    let s = if tables == 1 { "" } else { "s" };
    Ok(JobOutput::Contents {
        database: None,
        text: format!(
            "SQLite database, {tables} table{s}, {}. No damage found.",
            size_text(size)
        ),
    })
}

fn backup(path: &str, file: &str, overwrite: bool, cx: &JobCx) -> JobResult {
    if path.trim() == ":memory:" {
        return Err("An in-memory database lives only in its tab; it cannot be backed up.".into());
    }
    if same_file(Path::new(path), Path::new(file.trim())) {
        return Err("That is the database itself; choose another file.".into());
    }
    let size = copy_to_new(&open_to_read(path)?, file, overwrite, cx)?;
    Ok(JobOutput::Finished(format!(
        "Backed up and checked: {} ({})",
        file.trim(),
        size_text(size)
    )))
}

fn restore(file: &str, target: &str, replace: bool, cx: &JobCx) -> JobResult {
    let target = target.trim();
    if target.is_empty() || target == ":memory:" {
        return Err("Choose the database file to restore to.".into());
    }
    if same_file(Path::new(file), Path::new(target)) {
        return Err("The backup and the database are the same file.".into());
    }
    let from = open_to_read(file)?;
    cx.progress(None, "Checking the backup…");
    verify(&from)?;
    if !Path::new(target).exists() {
        copy_to_new(&from, target, false, cx)?;
    } else if replace {
        // Into the live file rather than swapping files, which would pull it from under
        // programs that have it open.
        let mut to = super::open(target, false).map_err(JobError::Failed)?;
        copy(&from, &mut to, cx).map_err(|e| match e {
            JobError::Failed(e) => JobError::Failed(format!(
                "{e}\nThe database was not changed. If it is damaged, restore to a new file instead."
            )),
            e => e,
        })?;
    } else {
        return Err(format!("{target} already exists.").into());
    }
    Ok(JobOutput::Finished(format!("Restored {target}")))
}

fn copy_to_new(from: &Connection, file: &str, overwrite: bool, cx: &JobCx) -> JobResult<u64> {
    let new = NewFile::create(file, overwrite)?;
    // SQLite would replay the leftovers of an older database of this name into the new file.
    for suffix in ["-wal", "-journal"] {
        let left = format!("{}{suffix}", file.trim());
        if Path::new(&left).exists() {
            return Err(format!("{left} belongs to another database of this name that is open or was not closed properly. Choose another file name.").into());
        }
    }
    {
        let mut to = Connection::open(&new.partial).map_err(failed)?;
        copy(from, &mut to, cx)?;
        cx.progress(None, "Checking the copy…");
        verify(&to)?;
    }
    new.place()
}

/// Copy everything; without reaching the end, `to` stays as it was.
fn copy(from: &Connection, to: &mut Connection, cx: &JobCx) -> JobResult<()> {
    let backup = Backup::new(from, to).map_err(failed)?;
    let mut busy_since: Option<Instant> = None;
    loop {
        cx.check()?;
        match backup.step(PAGES_PER_STEP).map_err(failed)? {
            StepResult::Done => {
                cx.progress(Some(1.0), "Copying…");
                return Ok(());
            }
            StepResult::More => busy_since = None,
            // Busy, Locked
            _ => {
                if busy_since.get_or_insert_with(Instant::now).elapsed() > BUSY_TIMEOUT {
                    return Err("Another program or tab is writing to the database; try again when it is done.".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let p = backup.progress();
        if p.pagecount > 0 {
            let done = 1.0 - p.remaining as f32 / p.pagecount as f32;
            cx.progress(Some(done), "Copying…");
        }
    }
}
