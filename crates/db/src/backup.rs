//! Backup and restore. A [`Job`] is one run on its own thread and connection, so it never waits
//! behind a query tab, and a tab never waits behind it.
//!
//! - SQL Server: `BACKUP` / `RESTORE DATABASE`. The *server* reads and writes the file.
//! - PostgreSQL: `pg_dump` / `pg_restore` (custom format), which must be installed here.
//! - SQLite: its online backup API.
//!
//! One rule for all of them: **a restore leaves the existing database alone until the new one is
//! complete.** The servers restore under a temporary name and swap at the end; SQLite writes in
//! one transaction. So a damaged file, a full disk or Stop costs nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dblazar_core::Dialect;

use crate::profile::ProfileKind;
use crate::session::{CancelToken, ConnectTarget, Notify};

/// The only "query" of a job's [`CancelToken`].
const RUN: u64 = 1;
/// How long closing the app waits for a job to clean up after itself.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobSpec {
    /// The server's backup folder and what is in it (SQL Server; nothing for the others).
    ServerFiles,
    /// What a backup file holds.
    Inspect { file: String },
    Backup {
        /// SQLite: ignored, the profile's file is backed up.
        database: String,
        file: String,
        /// Without it an existing file is an error.
        overwrite: bool,
    },
    Restore {
        file: String,
        /// The database to create or replace; SQLite: the file to write.
        database: String,
        /// Without it an existing database is an error.
        replace: bool,
        /// PostgreSQL: also restore owners and privileges, whose roles must exist.
        owners: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOutput {
    ServerFiles {
        folder: Option<String>,
        backups: Vec<String>,
    },
    Contents {
        /// Name of the database that was backed up, if the file says so.
        database: Option<String>,
        text: String,
    },
    /// A backup or restore finished.
    Finished(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    #[error("Stopped.")]
    Canceled,
    #[error("{0}")]
    Failed(String),
}

impl From<String> for JobError {
    fn from(e: String) -> Self {
        JobError::Failed(e)
    }
}

impl From<&str> for JobError {
    fn from(e: &str) -> Self {
        JobError::Failed(e.into())
    }
}

pub(crate) type JobResult<T = JobOutput> = Result<T, JobError>;

#[derive(Clone, Debug, PartialEq)]
pub enum JobEvent {
    Progress {
        /// 0…1, when it can be told.
        fraction: Option<f32>,
        text: String,
    },
    /// Always the last event.
    Done(JobResult),
}

/// A running backup or restore. Dropping it stops it and waits for its cleanup.
pub struct Job {
    rx: Receiver<JobEvent>,
    cancel: Arc<CancelToken>,
    thread: Option<JoinHandle<()>>,
    done: bool,
}

impl Job {
    pub fn start(target: ConnectTarget, spec: JobSpec, notify: Notify) -> Job {
        let (tx, rx) = channel();
        let cancel = Arc::new(CancelToken::default());
        let cx = JobCx {
            tx,
            notify,
            cancel: cancel.clone(),
        };
        let spawned = std::thread::Builder::new()
            .name("dblazar-backup".into())
            .spawn(move || {
                let result = run(&target, &spec, &cx);
                cx.send(JobEvent::Done(result));
            });
        Job {
            rx,
            cancel,
            thread: spawned
                .map_err(|e| log::error!("could not start the backup thread: {e}"))
                .ok(),
            done: false,
        }
    }

    /// Ask it to stop. It answers with `Done` once it has cleaned up; the final swap of a
    /// restore is not interrupted.
    pub fn cancel(&self) {
        self.cancel.cancel(RUN);
    }

    /// Next pending event, if any (never blocks).
    pub fn try_recv(&mut self) -> Option<JobEvent> {
        let e = match self.rx.try_recv() {
            Ok(e) => e,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => return self.vanished(),
        };
        self.done |= matches!(e, JobEvent::Done(_));
        Some(e)
    }

    /// Block until the job ends, passing progress on (tests and tools only).
    pub fn wait(mut self, timeout: Duration, mut progress: impl FnMut(Option<f32>, &str)) -> JobResult {
        let end = Instant::now() + timeout;
        loop {
            match self.rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(JobEvent::Progress { fraction, text }) => progress(fraction, &text),
                Ok(JobEvent::Done(r)) => return r,
                Err(RecvTimeoutError::Timeout) => return Err("no answer in time".into()),
                Err(RecvTimeoutError::Disconnected) => {
                    return match self.vanished() {
                        Some(JobEvent::Done(r)) => r,
                        _ => Err("already finished".into()),
                    };
                }
            }
        }
    }

    /// The thread is gone: an error, unless it had reported its end.
    fn vanished(&mut self) -> Option<JobEvent> {
        (!std::mem::replace(&mut self.done, true))
            .then(|| JobEvent::Done(Err("It ended unexpectedly; see crash.log.".into())))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
        let end = Instant::now() + CLEANUP_TIMEOUT;
        while self.thread.as_ref().is_some_and(|t| !t.is_finished()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The job's side: progress out, Stop in.
pub(crate) struct JobCx {
    tx: Sender<JobEvent>,
    notify: Notify,
    cancel: Arc<CancelToken>,
}

impl JobCx {
    fn send(&self, e: JobEvent) {
        if self.tx.send(e).is_ok() {
            (self.notify)();
        }
    }

    pub(crate) fn progress(&self, fraction: Option<f32>, text: impl Into<String>) {
        let text = text.into();
        self.send(JobEvent::Progress { fraction, text });
    }

    pub(crate) fn is_canceled(&self) -> bool {
        self.cancel.is_canceled(RUN)
    }

    pub(crate) async fn canceled(&self) {
        self.cancel.canceled(RUN).await;
    }

    /// `Err(Canceled)` once the user pressed Stop.
    pub(crate) fn check(&self) -> JobResult<()> {
        if self.is_canceled() {
            Err(JobError::Canceled)
        } else {
            Ok(())
        }
    }
}

fn run(target: &ConnectTarget, spec: &JobSpec, cx: &JobCx) -> JobResult {
    let block_on = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| JobError::Failed(format!("could not start the network runtime: {e}")))
    };
    let password = target.password.as_deref();
    match &target.profile.kind {
        ProfileKind::Sqlite { path, .. } => crate::sqlite::backup::run(path, spec, cx),
        ProfileKind::MsSql(s) => block_on()?.block_on(crate::mssql::backup::run(s, password, spec, cx)),
        ProfileKind::Postgres(s) => block_on()?.block_on(crate::postgres::backup::run(s, password, spec, cx)),
    }
}

/// Usual extension of a backup file.
pub fn extension(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::MsSql => "bak",
        Dialect::Postgres => "dump",
        Dialect::Sqlite => "db",
    }
}

/// `sales_2026-12-28_174500.bak`
pub fn suggested_name(database: &str, dialect: Dialect) -> String {
    let now = chrono::Local::now().format("%Y-%m-%d_%H%M%S");
    format!("{}_{now}.{}", safe_file_name(database), extension(dialect))
}

/// A database name as (part of) a file name on any system.
pub(crate) fn safe_file_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\'' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(80)
        .collect();
    let s = s.trim_matches(|c| c == '.' || c == ' ');
    if s.is_empty() { "database".into() } else { s.into() }
}

/// `sales_restoring_20261228174500123`: a name nobody uses, at most `max` bytes long.
pub(crate) fn temp_name(database: &str, what: &str, max: usize) -> String {
    let suffix = format!("_{what}_{}", chrono::Utc::now().format("%Y%m%d%H%M%S%3f"));
    let mut end = database.len().min(max.saturating_sub(suffix.len()));
    while !database.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{suffix}", database.get(..end).unwrap_or_default())
}

pub(crate) fn size_text(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["bytes", "KB", "MB", "GB"] {
        if n < 1024.0 {
            return if unit == "bytes" {
                format!("{bytes} bytes")
            } else {
                format!("{n:.1} {unit}")
            };
        }
        n /= 1024.0;
    }
    format!("{n:.1} TB")
}

/// A local file being written: under another name until it is complete, removed if it never is.
pub(crate) struct NewFile {
    pub(crate) partial: PathBuf,
    path: PathBuf,
    placed: bool,
}

impl NewFile {
    pub(crate) fn create(file: &str, overwrite: bool) -> JobResult<NewFile> {
        let file = file.trim();
        if file.is_empty() {
            return Err("Choose a file.".into());
        }
        let path = PathBuf::from(file);
        if path.is_dir() {
            return Err(format!("{file} is a folder; add a file name.").into());
        }
        if path.exists() && !overwrite {
            return Err(format!("{file} already exists.").into());
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty() && !d.is_dir()) {
            return Err(format!("The folder {} does not exist.", dir.display()).into());
        }
        let mut partial = path.clone().into_os_string();
        partial.push(temp_name("", "partial", 64));
        Ok(NewFile {
            partial: partial.into(),
            path,
            placed: false,
        })
    }

    /// Give the finished file its name. Returns its size.
    pub(crate) fn place(mut self) -> JobResult<u64> {
        let io = |e: std::io::Error| JobError::Failed(format!("{}: {e}", self.path.display()));
        let f = std::fs::File::options().write(true).open(&self.partial).map_err(io)?;
        f.sync_all().map_err(io)?;
        let size = f.metadata().map_err(io)?.len();
        drop(f);
        std::fs::rename(&self.partial, &self.path).map_err(io)?;
        self.placed = true;
        Ok(size)
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if !self.placed {
            let _ = std::fs::remove_file(&self.partial);
        }
    }
}

/// Do both paths name the same existing file?
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_file_name("a/b:c"), "a_b_c");
        assert_eq!(safe_file_name(".. "), "database");
        let n = suggested_name("sales", Dialect::MsSql);
        assert!(n.starts_with("sales_20") && n.ends_with(".bak"), "{n}");
        // PostgreSQL cuts names at 63 bytes; a cut-off suffix would not be unique
        let t = temp_name(&"ü".repeat(60), "restoring", 63);
        assert!(t.len() <= 63 && t.contains("_restoring_20"), "{t}");
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(512), "512 bytes");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(5 * 1024 * 1024 * 1024), "5.0 GB");
    }

    #[test]
    fn an_unfinished_file_leaves_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("dblazar-newfile-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.dump");
        let file = path.to_str().unwrap();
        let f = NewFile::create(file, false).unwrap();
        std::fs::write(&f.partial, "half").unwrap();
        drop(f);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        std::fs::write(&path, "old").unwrap();
        assert!(NewFile::create(file, false).is_err(), "never overwrites unasked");
        let f = NewFile::create(file, true).unwrap();
        std::fs::write(&f.partial, "new!").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old", "until it is complete");
        assert_eq!(f.place(), Ok(4));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new!");
        let _ = std::fs::remove_dir_all(dir);
    }
}
