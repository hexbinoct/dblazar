//! PostgreSQL session worker (one current-thread tokio runtime per session).
//!
//! A script is split into statements (`dblazar_core::split::statements`) that are sent one at a
//! time, as psql does: each commits on its own unless the script opens a transaction. Sending
//! the whole script at once would make it one implicit transaction, and stopping a long SELECT
//! at the row cap would then undo the UPDATE before it. The script stops at the first error.
//!
//! PostgreSQL has no `USE`: switching databases opens a new connection.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use fallible_iterator::FallibleIterator as _;
use postgres_protocol::message::backend::{DataRowBody, Message as Wire, RowDescriptionBody};

use dblazar_core::Dialect;
use dblazar_core::lexer::{TokenKind, tokenize};
use dblazar_core::result::{ColumnMeta, ResultSetBuilder};
use dblazar_core::schema::{ColumnInfo, RoutineInfo, RoutineKind, SchemaSnapshot, TableInfo, TableKind};

use crate::format::hex_preview;
use crate::profile::{PgSettings, ProfileKind};
use crate::session::{
    CancelToken, ConnectTarget, Event, EventSink, Message, MessageKind, ProgressTicker, QueryOutcome, Request,
};

pub(crate) mod backup;
mod conn;
mod types;

use conn::{Conn, PgError, ServerMessage, TxStatus, connect};
use types::Show;

/// How long the server may take to acknowledge a cancel before the connection is given up.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// A connection unused for longer than this is checked before it is trusted.
const IDLE_CHECK: Duration = Duration::from_secs(30);
const PING_TIMEOUT: Duration = Duration::from_secs(5);
const SCHEMA_TIMEOUT: Duration = Duration::from_secs(60);
/// SQLSTATE query_canceled.
const CANCELED: &str = "57014";

pub(crate) fn run(target: ConnectTarget, rx: Receiver<Request>, sink: EventSink, cancel: Arc<CancelToken>) {
    match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt.block_on(serve(target, rx, &sink, &cancel)),
        Err(e) => sink.send(Event::ConnectFailed(format!(
            "could not start the network runtime: {e}"
        ))),
    }
    sink.send(Event::Closed);
}

/// The connection and what it takes to open it again.
struct Link<'a> {
    settings: &'a PgSettings,
    password: Option<&'a str>,
    database: String,
    conn: Option<Conn>,
}

impl Link<'_> {
    async fn open(&self, database: &str) -> Result<Conn, String> {
        connect(self.settings, self.password, Some(database)).await
    }

    /// A working connection: checks one that sat idle and replaces it when it is dead (server
    /// restart, laptop sleep, a firewall dropping quiet connections). The flag says whether it
    /// is a new one.
    async fn ready(&mut self) -> Result<(&mut Conn, bool), String> {
        let alive = match self.conn.as_mut() {
            Some(c) => c.last_used.elapsed() < IDLE_CHECK || c.ping(PING_TIMEOUT).await,
            None => false,
        };
        if !alive {
            self.conn = None;
            self.conn = Some(self.open(&self.database).await?);
        }
        match self.conn.as_mut() {
            Some(c) => Ok((c, !alive)),
            None => Err("not connected".into()),
        }
    }

    fn tx(&self) -> TxStatus {
        self.conn.as_ref().map_or(TxStatus::Idle, |c| c.tx)
    }
}

async fn serve(target: ConnectTarget, rx: Receiver<Request>, sink: &EventSink, cancel: &CancelToken) {
    let ProfileKind::Postgres(settings) = &target.profile.kind else {
        sink.send(Event::ConnectFailed("not a PostgreSQL profile".into()));
        return;
    };
    let password = target.password.as_deref();
    let wanted = target.database.as_deref().unwrap_or(&settings.database);
    let conn = match connect(settings, password, Some(wanted)).await {
        Ok(c) => c,
        Err(e) => {
            sink.send(Event::ConnectFailed(e));
            return;
        }
    };
    sink.send(Event::Connected {
        database: Some(conn.database.clone()),
        server: format!(
            "{}:{} · PostgreSQL {}",
            settings.host,
            settings.port(),
            conn.server_version
        ),
    });
    let mut link = Link {
        settings,
        password,
        database: conn.database.clone(),
        conn: Some(conn),
    };
    let mut type_names = HashMap::new();

    while let Ok(req) = rx.recv() {
        match req {
            Request::Execute { id, sql, max_rows } => {
                let outcome = run_script(&mut link, id, &sql, max_rows, cancel, sink, &mut type_names).await;
                sink.send(Event::QueryDone { id, outcome });
            }
            Request::UseDatabase(name) => {
                if link.tx() != TxStatus::Idle {
                    sink.send(Event::Error(
                        "A transaction is open. PostgreSQL switches databases by reconnecting, which would roll it \
                         back; COMMIT or ROLLBACK first."
                            .into(),
                    ));
                    continue;
                }
                match link.open(&name).await {
                    Ok(c) => {
                        link.database = name.clone();
                        if let Some(old) = link.conn.replace(c) {
                            old.close().await;
                        }
                        sink.send(Event::DatabaseChanged(name));
                    }
                    Err(e) => sink.send(Event::Error(e)),
                }
            }
            Request::ListDatabases => {
                let list = match link.ready().await {
                    Ok((c, _)) => list_databases(c).await.map_err(|e| e.to_string()),
                    Err(e) => Err(e),
                };
                sink.send(match list {
                    Ok(list) => Event::Databases {
                        current: Some(link.database.clone()),
                        list,
                        switchable: true,
                    },
                    Err(e) => Event::Error(e),
                });
            }
            Request::LoadSchema { database } => {
                let which = database.unwrap_or_else(|| link.database.clone());
                sink.send(match schema_of(&mut link, &which).await {
                    Ok(snapshot) => Event::Schema {
                        database: Some(which),
                        snapshot,
                    },
                    Err(e) => Event::Error(format!("Loading schema of {which} failed: {e}")),
                });
            }
        }
    }
    if let Some(c) = link.conn {
        c.close().await;
    }
}

// ------------------------------------------------------------------ running scripts

struct RunState<'a> {
    id: u64,
    budget: usize,
    out: QueryOutcome,
    cancel: &'a CancelToken,
    sink: &'a EventSink,
    ticker: ProgressTicker,
    total_rows: usize,
    /// Columns whose type name has to be looked up: (result set, column, type id).
    unnamed: Vec<(usize, usize, u32)>,
}

impl RunState<'_> {
    fn info(&mut self, text: impl Into<String>) {
        self.out.messages.push(Message {
            kind: MessageKind::Info,
            text: text.into(),
        });
    }

    fn error(&mut self, text: String) {
        self.out.messages.push(Message {
            kind: MessageKind::Error,
            text: text.clone(),
        });
        self.out.error.get_or_insert(text);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// Go on with the next statement.
    Continue,
    /// Error, Stop or row cap: the rest of the script is not run.
    Stop,
    /// The connection is gone.
    Lost,
}

async fn run_script(
    link: &mut Link<'_>,
    id: u64,
    sql: &str,
    max_rows: usize,
    cancel: &CancelToken,
    sink: &EventSink,
    type_names: &mut HashMap<u32, String>,
) -> QueryOutcome {
    let started = Instant::now();
    let mut st = RunState {
        id,
        budget: max_rows,
        out: QueryOutcome {
            database: Some(link.database.clone()),
            ..Default::default()
        },
        cancel,
        sink,
        ticker: ProgressTicker::new(),
        total_rows: 0,
        unnamed: Vec::new(),
    };
    let tx_before = link.tx();
    let conn = match link.ready().await {
        Ok((_, true)) if tx_before != TxStatus::Idle => {
            // Running the rest of a transaction by itself would commit half of it.
            st.error(
                "The connection dropped while a transaction was open, so the server rolled it back. DBlazar has \
                 reconnected; nothing was run."
                    .into(),
            );
            return st.out;
        }
        Ok((c, new)) => {
            if new {
                st.info("The connection had dropped; reconnected (temporary tables and SET options are gone).");
            }
            c
        }
        Err(e) => {
            st.error(format!("Reconnecting failed: {e}"));
            return st.out;
        }
    };

    let statements = dblazar_core::split::statements(sql, Dialect::Postgres);
    let count = statements.len();
    let mut last = Next::Continue;
    for (n, range) in statements.into_iter().enumerate() {
        if cancel.is_canceled(id) {
            st.out.canceled = true;
            break;
        }
        let first_line = sql.get(..range.start).map_or(0, |s| s.matches('\n').count());
        let Some(text) = sql.get(range) else { continue };
        last = run_statement(conn, text, first_line, &mut st).await;
        if last != Next::Continue {
            let rest = count - n - 1;
            if rest > 0 {
                st.info(format!(
                    "The remaining {rest} statement{} did not run.",
                    if rest == 1 { "" } else { "s" }
                ));
            }
            break;
        }
    }
    st.out.elapsed = started.elapsed();
    if last == Next::Lost {
        link.conn = None;
        st.info("The connection was lost; it reconnects on the next run (temporary tables and SET options are gone).");
        return st.out;
    }
    match conn.tx {
        TxStatus::Aborted => st.info("The transaction is aborted; run ROLLBACK to end it."),
        TxStatus::InTransaction if tx_before == TxStatus::Idle => {
            st.info("A transaction is open; end it with COMMIT or ROLLBACK.");
        }
        _ => {}
    }
    if name_types(conn, &mut st, type_names).await.is_err_and(|e| e.is_lost()) {
        link.conn = None;
    }
    st.out
}

/// Send one statement and read everything it produces.
async fn run_statement(conn: &mut Conn, text: &str, first_line: usize, st: &mut RunState<'_>) -> Next {
    let own_transaction = conn.tx == TxStatus::Idle;
    if let Err(e) = conn.send_query(text).await {
        st.error(e.to_string());
        return Next::Lost;
    }
    let mut set: Option<(ResultSetBuilder, Vec<Show>)> = None;
    let mut next = Next::Continue;
    let mut capped = false;
    // Set once the server was told to stop: when to give up waiting for it.
    let mut deadline: Option<tokio::time::Instant> = None;
    loop {
        let message = tokio::select! {
            biased;
            () = st.cancel.canceled(st.id), if !st.out.canceled => {
                st.out.canceled = true;
                next = Next::Stop;
                if deadline.is_none() {
                    deadline = Some(tokio::time::Instant::now() + DRAIN_TIMEOUT);
                    if let Err(e) = conn.cancel().await {
                        st.info(format!("Stop: {e}"));
                    }
                }
                continue;
            }
            () = tokio::time::sleep_until(deadline.unwrap_or_else(tokio::time::Instant::now)), if deadline.is_some() => {
                Err(PgError::Link("The server did not react to the cancel request".into()))
            }
            m = conn.recv() => m,
        };
        let message = match message {
            Ok(m) => m,
            Err(e) => {
                finish_set(&mut set, false, st);
                st.error(e.to_string());
                return Next::Lost;
            }
        };
        let step: Result<(), PgError> = match message {
            Wire::RowDescription(d) => {
                finish_set(&mut set, false, st);
                describe(&d, st).map(|s| set = Some(s))
            }
            Wire::CopyOutResponse(_) => {
                let column = ColumnMeta {
                    name: "COPY".into(),
                    type_name: "text".into(),
                    numeric: false,
                };
                set = Some((ResultSetBuilder::new(vec![column]), vec![Show::AsIs]));
                Ok(())
            }
            Wire::DataRow(_) | Wire::CopyData(_) => {
                st.total_rows += 1;
                if st.ticker.due() {
                    st.sink.send(Event::Progress {
                        id: st.id,
                        rows: st.total_rows,
                    });
                }
                let mut full = false;
                let mut result = Ok(());
                if let Some((b, show)) = set.as_mut().filter(|_| !capped && !st.out.canceled) {
                    if st.budget == 0 {
                        full = true;
                    } else {
                        let pushed = match &message {
                            Wire::DataRow(row) => push_row(b, row, show),
                            Wire::CopyData(d) => Ok(push_copy_line(b, d.data())),
                            _ => Ok(true),
                        };
                        match pushed {
                            Ok(true) => st.budget -= 1,
                            Ok(false) => full = true,
                            Err(e) => result = Err(e),
                        }
                    }
                }
                if full {
                    capped = true;
                    next = Next::Stop;
                    st.out.truncated = true;
                    finish_set(&mut set, true, st);
                    // Canceling makes the server undo the statement and abort an open
                    // transaction, so only a plain read outside one is canceled. Anything else
                    // finishes while its remaining rows are dropped here.
                    if own_transaction && only_reads(text) {
                        deadline = Some(tokio::time::Instant::now() + DRAIN_TIMEOUT);
                        if let Err(e) = conn.cancel().await {
                            log::warn!("cancel at the row cap: {e}");
                            deadline = None; // read to the end instead
                        }
                    }
                }
                result
            }
            Wire::CommandComplete(c) => {
                finish_set(&mut set, false, st);
                if let Some(n) = c.tag().ok().and_then(rows_changed) {
                    *st.out.rows_affected.get_or_insert(0) += n;
                    st.out.messages.push(Message {
                        kind: MessageKind::RowsAffected,
                        text: format!("({n} row{} affected)", if n == 1 { "" } else { "s" }),
                    });
                }
                Ok(())
            }
            Wire::CopyInResponse(_) => conn.refuse_copy_in().await,
            Wire::NoticeResponse(n) => {
                let m = ServerMessage::read(n.fields());
                let mut text = format!("{}: {}", m.severity, m.message);
                for extra in [m.detail, m.hint].into_iter().flatten() {
                    text.push('\n');
                    text.push_str(&extra);
                }
                st.info(text);
                Ok(())
            }
            Wire::ErrorResponse(e) => {
                let m = ServerMessage::read(e.fields());
                next = Next::Stop;
                finish_set(&mut set, false, st);
                if m.code != CANCELED || deadline.is_none() {
                    let line = m.position.map(|p| {
                        let before = text.chars().take(p.saturating_sub(1));
                        first_line + 1 + before.filter(|&c| c == '\n').count()
                    });
                    st.error(m.text(line));
                }
                if PgError::Server(Box::new(m)).is_lost() {
                    return Next::Lost;
                }
                Ok(())
            }
            Wire::ReadyForQuery(_) => return next,
            _ => Ok(()),
        };
        if let Err(e) = step {
            finish_set(&mut set, false, st);
            st.error(e.to_string());
            return Next::Lost;
        }
    }
}

fn finish_set(set: &mut Option<(ResultSetBuilder, Vec<Show>)>, truncated: bool, st: &mut RunState<'_>) {
    if let Some((b, _)) = set.take() {
        st.out.result_sets.push(b.finish(truncated));
    }
}

fn describe(d: &RowDescriptionBody, st: &mut RunState<'_>) -> Result<(ResultSetBuilder, Vec<Show>), PgError> {
    let mut columns = Vec::new();
    let mut show = Vec::new();
    let mut fields = d.fields();
    while let Some(f) = fields.next()? {
        let oid = f.type_oid();
        let known = types::name(oid);
        if known.is_none() {
            st.unnamed.push((st.out.result_sets.len(), columns.len(), oid));
        }
        columns.push(ColumnMeta {
            name: f.name().to_string(),
            type_name: known.unwrap_or("").to_string(),
            numeric: types::is_numeric(oid),
        });
        show.push(types::show(oid));
    }
    Ok((ResultSetBuilder::new(columns), show))
}

/// Append a row; false when the result cannot hold more text.
fn push_row(b: &mut ResultSetBuilder, row: &DataRowBody, show: &[Show]) -> Result<bool, PgError> {
    let mut cells = row.ranges();
    let mut show = show.iter();
    while let Some(cell) = cells.next()? {
        let how = show.next().copied().unwrap_or(Show::AsIs);
        let pushed = match cell.and_then(|r| row.buffer().get(r)) {
            None => b.push_null(),
            Some(bytes) => {
                let text = String::from_utf8_lossy(bytes);
                match how {
                    Show::Bool => b.push_str(if text == "t" { "true" } else { "false" }),
                    Show::Bytes => b.push_str(&types::bytes_preview(&text)),
                    Show::AsIs => b.push_str(&text),
                }
            }
        };
        if pushed.is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// One line of `COPY … TO STDOUT` (binary format is shown as hex).
fn push_copy_line(b: &mut ResultSetBuilder, data: &[u8]) -> bool {
    match std::str::from_utf8(data) {
        Ok(line) => b.push_str(line.trim_end_matches(['\r', '\n'])),
        Err(_) => b.push_str(&hex_preview(data)),
    }
    .is_ok()
}

/// Rows changed according to a command tag (`UPDATE 3`, `INSERT 0 5`); None for reads and DDL.
fn rows_changed(tag: &str) -> Option<u64> {
    let mut words = tag.split(' ');
    match words.next()? {
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" => words.next_back()?.parse().ok(),
        _ => None,
    }
}

/// Is this a query that changes nothing by itself? Errs on the side of "no".
fn only_reads(sql: &str) -> bool {
    let toks = tokenize(sql, Dialect::Postgres);
    let mut words = toks.iter().filter(|t| t.kind == TokenKind::Word).map(|t| t.upper(sql));
    let reads = words
        .next()
        .is_some_and(|w| matches!(w.as_str(), "SELECT" | "WITH" | "TABLE" | "VALUES"));
    reads && !words.any(|w| matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "INTO"))
}

/// Fill in the names of types that are not built in (enums, domains, extensions …).
async fn name_types(conn: &mut Conn, st: &mut RunState<'_>, known: &mut HashMap<u32, String>) -> Result<(), PgError> {
    let mut missing: Vec<u32> = st
        .unnamed
        .iter()
        .map(|u| u.2)
        .filter(|o| !known.contains_key(o))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() && conn.tx != TxStatus::Aborted {
        let list: Vec<String> = missing.iter().map(u32::to_string).collect();
        let sql = format!(
            "SELECT oid, pg_catalog.format_type(oid, NULL) FROM pg_catalog.pg_type WHERE oid IN ({})",
            list.join(",")
        );
        for row in conn.rows(&sql).await? {
            if let [Some(oid), Some(name)] = row.as_slice()
                && let Ok(oid) = oid.parse()
            {
                known.insert(oid, types::shorten(name));
            }
        }
    }
    for &(set, col, oid) in &st.unnamed {
        if let Some(name) = known.get(&oid)
            && let Some(c) = st.out.result_sets.get_mut(set).and_then(|s| s.columns.get_mut(col))
        {
            c.type_name = name.clone();
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ databases and schema

async fn list_databases(conn: &mut Conn) -> Result<Vec<String>, PgError> {
    let rows = conn
        .rows(
            "SELECT datname FROM pg_catalog.pg_database \
             WHERE datallowconn AND NOT datistemplate AND pg_catalog.has_database_privilege(oid, 'CONNECT') \
             ORDER BY datname = 'postgres', datname",
        )
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.into_iter().next().flatten())
        .collect())
}

/// Load the schema of `database`: over this session's connection when it is the current one
/// (reconnecting once if that turns out to be dead), else over a short-lived connection.
async fn schema_of(link: &mut Link<'_>, database: &str) -> Result<SchemaSnapshot, String> {
    if database != link.database {
        let mut c = link.open(database).await?;
        let r = load_schema(&mut c).await;
        c.close().await;
        return r.map_err(|e| e.to_string());
    }
    let mut retried = false;
    loop {
        let (conn, _) = link.ready().await?;
        match tokio::time::timeout(SCHEMA_TIMEOUT, load_schema(conn)).await {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) if e.is_lost() => {
                link.conn = None;
                if retried {
                    return Err(e.to_string());
                }
                retried = true;
            }
            Ok(Err(e)) => return Err(e.to_string()),
            Err(_) => {
                link.conn = None;
                return Err(format!("no answer after {}s", SCHEMA_TIMEOUT.as_secs()));
            }
        }
    }
}

/// Tables, views (also materialized), foreign and partitioned tables with their columns, and
/// functions/procedures that no extension brought in.
async fn load_schema(conn: &mut Conn) -> Result<SchemaSnapshot, PgError> {
    const USER_SCHEMA: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') \
                               AND n.nspname !~ '^pg_(toast|temp)'";
    let columns = format!(
        "SELECT n.nspname, c.relname, c.relkind IN ('v', 'm'), a.attname, \
                pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull, \
                COALESCE(a.attnum = ANY (i.indkey), false) \
         FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
         LEFT JOIN pg_catalog.pg_index i ON i.indrelid = c.oid AND i.indisprimary \
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND {USER_SCHEMA} \
         ORDER BY n.nspname, c.relname, c.oid, a.attnum"
    );
    let is_true = |v: Option<&Option<String>>| v.and_then(Option::as_deref) == Some("t");
    let text = |v: Option<&Option<String>>| v.and_then(Option::as_deref).unwrap_or("").to_string();
    let mut tables: Vec<TableInfo> = Vec::new();
    for r in conn.rows(&columns).await? {
        let (schema, name) = (text(r.first()), text(r.get(1)));
        let same = tables
            .last()
            .is_some_and(|t| t.name == name && t.schema.as_deref() == Some(schema.as_str()));
        if !same {
            tables.push(TableInfo {
                schema: Some(schema),
                name,
                kind: if is_true(r.get(2)) {
                    TableKind::View
                } else {
                    TableKind::Table
                },
                columns: Vec::new(),
            });
        }
        // A table can have no columns at all; the LEFT JOIN then gives one row of NULLs.
        if let (Some(t), Some(Some(column))) = (tables.last_mut(), r.get(3)) {
            t.columns.push(ColumnInfo {
                name: column.clone(),
                data_type: types::shorten(&text(r.get(4))),
                nullable: !is_true(r.get(5)),
                pk: is_true(r.get(6)),
            });
        }
    }
    // `prokind` arrived in PostgreSQL 11 with procedures; reading it through JSON works on both.
    let routines = format!(
        "SELECT DISTINCT n.nspname, p.proname, pg_catalog.to_jsonb(p) ->> 'prokind' = 'p' \
         FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE {USER_SCHEMA} AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
           WHERE d.classid = 'pg_catalog.pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') \
         ORDER BY 1, 2"
    );
    let routines = conn
        .rows(&routines)
        .await?
        .iter()
        .map(|r| RoutineInfo {
            schema: Some(text(r.first())),
            name: text(r.get(1)),
            kind: if is_true(r.get(2)) {
                RoutineKind::Procedure
            } else {
                RoutineKind::Function
            },
        })
        .collect();
    Ok(SchemaSnapshot {
        tables,
        routines,
        databases: list_databases(conn).await?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tags() {
        assert_eq!(rows_changed("INSERT 0 5"), Some(5));
        assert_eq!(rows_changed("UPDATE 3"), Some(3));
        assert_eq!(rows_changed("MERGE 0"), Some(0));
        assert_eq!(rows_changed("SELECT 9"), None);
        assert_eq!(rows_changed("CREATE TABLE"), None);
    }

    #[test]
    fn only_plain_reads_may_be_canceled_at_the_row_cap() {
        assert!(only_reads("select 'insert' from t"));
        assert!(only_reads("-- all\nwith a as (select 1) select * from a"));
        assert!(only_reads("table t"));
        for sql in [
            "with x as (insert into t values (1) returning *) select * from x",
            "update t set a = 1 returning *",
            "select * into t2 from t",
            "select * from t for update",
            "copy t to stdout",
            "call p()",
        ] {
            assert!(!only_reads(sql), "{sql}");
        }
    }

    #[test]
    fn error_text() {
        let m = ServerMessage {
            severity: "ERROR".into(),
            code: "42703".into(),
            message: "column \"nam\" does not exist".into(),
            hint: Some("Perhaps you meant \"name\".".into()),
            ..Default::default()
        };
        assert_eq!(
            m.text(Some(3)),
            "ERROR: column \"nam\" does not exist (line 3, SQLSTATE 42703)\nHINT: Perhaps you meant \"name\"."
        );
        assert!(!PgError::Server(Box::new(m)).is_lost());
    }
}
