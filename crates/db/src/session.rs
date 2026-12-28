//! A live database session: one worker thread owning one connection, driven by messages
//! so the UI thread never blocks. Each query tab gets its own session (like SSMS windows:
//! its own connection, current database, `#temp` tables and transaction).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dblazar_core::Dialect;
use dblazar_core::result::ResultSet;
use dblazar_core::schema::SchemaSnapshot;

use crate::profile::{ConnectionProfile, ProfileKind};

/// Called by the worker whenever it posts an event (the UI requests a repaint).
pub type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
pub enum Request {
    /// Run a script. `id` lets Stop target exactly this run.
    Execute {
        id: u64,
        sql: String,
        max_rows: usize,
    },
    UseDatabase(String),
    ListDatabases,
    /// Load tables/columns/routines of `database` (None = current).
    LoadSchema {
        database: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Info,
    Error,
    RowsAffected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub kind: MessageKind,
    pub text: String,
}

/// Everything one Execute produced.
#[derive(Debug, Default)]
pub struct QueryOutcome {
    pub result_sets: Vec<ResultSet>,
    pub messages: Vec<Message>,
    /// Sum of rows affected by data-changing statements (None if nothing reported a count).
    pub rows_affected: Option<u64>,
    pub elapsed: Duration,
    /// The row cap stopped reading.
    pub truncated: bool,
    /// Stopped by the user.
    pub canceled: bool,
    /// First error, if any statement failed (earlier results are still kept).
    pub error: Option<String>,
    /// The session's current database after the run (SQL Server: `USE` inside a script).
    pub database: Option<String>,
}

#[derive(Debug)]
pub enum Event {
    Connected {
        database: Option<String>,
        server: String,
    },
    ConnectFailed(String),
    /// Rows read so far by the running query.
    Progress {
        id: u64,
        rows: usize,
    },
    QueryDone {
        id: u64,
        outcome: QueryOutcome,
    },
    Databases {
        current: Option<String>,
        list: Vec<String>,
        switchable: bool,
    },
    DatabaseChanged(String),
    Schema {
        database: Option<String>,
        snapshot: SchemaSnapshot,
    },
    /// A non-query request failed (switching database, loading schema …).
    Error(String),
    /// The worker ended (connection closed or lost for good).
    Closed,
}

/// Lets the UI stop the running query from its own thread.
#[derive(Default)]
pub struct CancelToken {
    /// Id of the query that should stop (0 = none).
    target: AtomicU64,
    /// Woken on cancel (the network workers wait on this beside their socket).
    notify: tokio::sync::Notify,
    /// SQLite: interrupts `sqlite3_step` from another thread.
    pub(crate) sqlite: Mutex<Option<rusqlite::InterruptHandle>>,
}

impl CancelToken {
    pub fn cancel(&self, id: u64) {
        self.target.store(id, Ordering::SeqCst);
        self.notify.notify_one();
        if let Ok(guard) = self.sqlite.lock()
            && let Some(h) = guard.as_ref()
        {
            h.interrupt();
        }
    }

    pub(crate) fn is_canceled(&self, id: u64) -> bool {
        self.target.load(Ordering::SeqCst) == id
    }

    pub(crate) async fn canceled(&self, id: u64) {
        while !self.is_canceled(id) {
            self.notify.notified().await;
        }
    }
}

/// What a worker needs to connect.
#[derive(Clone, Debug)]
pub struct ConnectTarget {
    pub profile: ConnectionProfile,
    pub password: Option<String>,
    /// Database to start in (overrides the profile's).
    pub database: Option<String>,
}

/// Handle to a session worker. Dropping it closes the connection.
pub struct Session {
    tx: Sender<Request>,
    rx: Receiver<Event>,
    cancel: Arc<CancelToken>,
    dialect: Dialect,
    next_id: AtomicU64,
}

impl Session {
    /// Start a worker thread that connects and then serves requests.
    pub fn open(target: ConnectTarget, notify: Notify) -> Session {
        let (req_tx, req_rx) = channel::<Request>();
        let (ev_tx, ev_rx) = channel::<Event>();
        let cancel = Arc::new(CancelToken::default());
        let dialect = target.profile.dialect();
        let worker_cancel = cancel.clone();
        let sink = EventSink { tx: ev_tx, notify };
        let name = format!("dblazar-session-{}", target.profile.name);
        let spawned = std::thread::Builder::new()
            .name(name)
            .spawn(move || match &target.profile.kind {
                ProfileKind::Sqlite { .. } => crate::sqlite::run(target, req_rx, sink, worker_cancel),
                ProfileKind::MsSql(_) => crate::mssql::run(target, req_rx, sink, worker_cancel),
                ProfileKind::Postgres(_) => crate::postgres::run(target, req_rx, sink, worker_cancel),
            });
        if let Err(e) = spawned {
            log::error!("could not start session thread: {e}");
        }
        Session {
            tx: req_tx,
            rx: ev_rx,
            cancel,
            dialect,
            next_id: AtomicU64::new(1),
        }
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// Queue a request; returns false if the worker is gone.
    pub fn send(&self, r: Request) -> bool {
        self.tx.send(r).is_ok()
    }

    /// Queue a script; returns its id (for Stop and matching the result).
    pub fn execute(&self, sql: String, max_rows: usize) -> Option<u64> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.send(Request::Execute { id, sql, max_rows }).then_some(id)
    }

    pub fn cancel(&self, id: u64) {
        self.cancel.cancel(id);
    }

    /// Next pending event, if any (never blocks).
    pub fn try_recv(&self) -> Option<Event> {
        match self.rx.try_recv() {
            Ok(e) => Some(e),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => None,
        }
    }

    /// Block up to `timeout` for the next event (tests and tools only).
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Event> {
        self.rx.recv_timeout(timeout).ok()
    }
}

/// Worker side of the event channel.
pub(crate) struct EventSink {
    pub(crate) tx: Sender<Event>,
    pub(crate) notify: Notify,
}

impl EventSink {
    pub(crate) fn send(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            (self.notify)();
        }
    }
}

/// Throttles progress events to a few per second.
pub(crate) struct ProgressTicker {
    last: std::time::Instant,
}

impl ProgressTicker {
    pub(crate) fn new() -> Self {
        ProgressTicker {
            last: std::time::Instant::now(),
        }
    }

    pub(crate) fn due(&mut self) -> bool {
        if self.last.elapsed() >= Duration::from_millis(200) {
            self.last = std::time::Instant::now();
            true
        } else {
            false
        }
    }
}
