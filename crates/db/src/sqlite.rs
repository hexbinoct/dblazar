//! SQLite session worker (rusqlite, bundled SQLite — no system library needed).

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use dblazar_core::result::{ColumnMeta, ResultSetBuilder};
use dblazar_core::schema::{ColumnInfo, SchemaSnapshot, TableInfo, TableKind};

use crate::format::hex_preview;
use crate::profile::ProfileKind;
use crate::session::{
    CancelToken, ConnectTarget, Event, EventSink, Message, MessageKind, ProgressTicker, QueryOutcome, Request,
};

pub(crate) mod backup;

pub(crate) fn open(path: &str, create: bool) -> Result<Connection, String> {
    let conn = if path.trim() == ":memory:" {
        Connection::open_in_memory()
    } else {
        if !create && !Path::new(path).exists() {
            return Err(format!(
                "File not found: {path}\n(tick \"Create if missing\" to make a new database)"
            ));
        }
        let mut flags =
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        Connection::open_with_flags(path, flags)
    }
    .map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
    Ok(conn)
}

pub(crate) fn run(target: ConnectTarget, rx: Receiver<Request>, sink: EventSink, cancel: Arc<CancelToken>) {
    let ProfileKind::Sqlite { path, create } = &target.profile.kind else {
        sink.send(Event::ConnectFailed("not a SQLite profile".into()));
        sink.send(Event::Closed);
        return;
    };
    let conn = match open(path, *create) {
        Ok(c) => c,
        Err(e) => {
            sink.send(Event::ConnectFailed(e));
            sink.send(Event::Closed);
            return;
        }
    };
    if let Ok(mut g) = cancel.sqlite.lock() {
        *g = Some(conn.get_interrupt_handle());
    }
    sink.send(Event::Connected {
        database: Some("main".into()),
        server: format!("SQLite {}", rusqlite::version()),
    });

    while let Ok(req) = rx.recv() {
        match req {
            Request::Execute { id, sql, max_rows } => {
                let outcome = execute(&conn, id, &sql, max_rows, &cancel, &sink);
                sink.send(Event::QueryDone { id, outcome });
            }
            Request::UseDatabase(_) => {
                sink.send(Event::Error(
                    "A SQLite connection has one main database; use ATTACH for others.".into(),
                ));
            }
            Request::ListDatabases => match database_names(&conn) {
                Ok(list) => sink.send(Event::Databases {
                    current: Some("main".into()),
                    list,
                    switchable: false,
                }),
                Err(e) => sink.send(Event::Error(e)),
            },
            Request::LoadSchema { database } => match load_schema(&conn) {
                Ok(snapshot) => sink.send(Event::Schema { database, snapshot }),
                Err(e) => sink.send(Event::Error(format!("Loading schema failed: {e}"))),
            },
        }
    }
    sink.send(Event::Closed);
}

fn affinity_numeric(decl: &str) -> bool {
    let d = decl.to_ascii_uppercase();
    ["INT", "REAL", "FLOA", "DOUB", "NUMERIC", "DECIMAL", "BOOL"]
        .iter()
        .any(|k| d.contains(k))
}

fn push_value(b: &mut ResultSetBuilder, v: ValueRef<'_>) -> bool {
    match v {
        ValueRef::Null => b.push_null(),
        ValueRef::Integer(i) => b.push_display(i),
        ValueRef::Real(f) => b.push_display(f),
        ValueRef::Text(t) => b.push_str(&String::from_utf8_lossy(t)),
        ValueRef::Blob(bytes) => b.push_str(&hex_preview(bytes)),
    }
    .is_ok()
}

fn is_interrupt(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::OperationInterrupted)
}

/// Run every statement of `sql` in order. Stops at the first error (SQLite's behaviour);
/// statements before it stay applied.
pub(crate) fn execute(
    conn: &Connection,
    id: u64,
    sql: &str,
    max_rows: usize,
    cancel: &CancelToken,
    sink: &EventSink,
) -> QueryOutcome {
    let started = Instant::now();
    let mut out = QueryOutcome::default();
    let mut budget = max_rows;
    let mut affected: Option<u64> = None;
    let mut ticker = ProgressTicker::new();
    let mut total_rows = 0usize;
    let mut batch = rusqlite::Batch::new(conn, sql);
    let mut n = 0usize;
    loop {
        if cancel.is_canceled(id) {
            out.canceled = true;
            break;
        }
        let mut stmt = match batch.next() {
            Ok(Some(s)) => s,
            Ok(None) => break,
            Err(e) => {
                let text = if n > 0 {
                    format!("Statement {}: {e}", n + 1)
                } else {
                    e.to_string()
                };
                out.messages.push(Message {
                    kind: MessageKind::Error,
                    text: text.clone(),
                });
                out.error = Some(text);
                break;
            }
        };
        n += 1;
        if stmt.column_count() == 0 {
            match stmt.raw_execute() {
                Ok(_) => {
                    let changed = conn.changes();
                    if is_dml(stmt.expanded_sql().as_deref().unwrap_or("")) {
                        *affected.get_or_insert(0) += changed;
                        out.messages.push(Message {
                            kind: MessageKind::RowsAffected,
                            text: format!("({changed} row{} affected)", plural(changed)),
                        });
                    }
                }
                Err(e) if is_interrupt(&e) => {
                    out.canceled = true;
                    break;
                }
                Err(e) => {
                    let text = format!("Statement {n}: {e}");
                    out.messages.push(Message {
                        kind: MessageKind::Error,
                        text: text.clone(),
                    });
                    out.error = Some(text);
                    break;
                }
            }
            continue;
        }

        let decls: Vec<(String, Option<String>)> = stmt
            .columns()
            .map(|c| (c.name().to_string(), c.decl_type().map(str::to_string)))
            .collect();
        let columns = decls
            .iter()
            .map(|(name, decl)| ColumnMeta {
                name: name.clone(),
                type_name: decl.clone().unwrap_or_default(),
                numeric: decl.as_deref().is_some_and(affinity_numeric),
            })
            .collect();
        let mut b = ResultSetBuilder::new(columns);
        let mut typed: Vec<bool> = decls.iter().map(|(_, d)| d.is_some()).collect();
        let mut truncated = false;
        let mut failed = None;
        {
            let mut rows = stmt.raw_query();
            loop {
                if b.row_count() >= budget {
                    truncated = true;
                    break;
                }
                match rows.next() {
                    Ok(Some(row)) => {
                        for c in 0..decls.len() {
                            let v = row.get_ref(c).unwrap_or(ValueRef::Null);
                            // Expressions have no declared type: decide from the first value.
                            if let Some(t) = typed.get_mut(c)
                                && !*t
                                && !matches!(v, ValueRef::Null)
                            {
                                *t = true;
                                b.set_numeric(c, matches!(v, ValueRef::Integer(_) | ValueRef::Real(_)));
                            }
                            if !push_value(&mut b, v) {
                                truncated = true;
                                break;
                            }
                        }
                        total_rows += 1;
                        if ticker.due() {
                            sink.send(Event::Progress { id, rows: total_rows });
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
        }
        budget = budget.saturating_sub(b.row_count());
        out.result_sets.push(b.finish(truncated));
        if let Some(e) = failed {
            if is_interrupt(&e) {
                out.canceled = true;
            } else {
                let text = format!("Statement {n}: {e}");
                out.messages.push(Message {
                    kind: MessageKind::Error,
                    text: text.clone(),
                });
                out.error = Some(text);
            }
            break;
        }
        if truncated {
            out.truncated = true;
            break;
        }
    }
    out.rows_affected = affected;
    out.elapsed = started.elapsed();
    out.database = Some("main".into());
    out
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn is_dml(sql: &str) -> bool {
    let first = sql
        .trim_start()
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty())
        .unwrap_or("");
    matches!(
        first.to_ascii_uppercase().as_str(),
        "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "WITH"
    )
}

fn database_names(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_database_list ORDER BY seq")
        .map_err(|e| e.to_string())?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    names.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

/// Tables and views of every attached database (`main`, plus ATTACHed ones) with columns.
pub(crate) fn load_schema(conn: &Connection) -> Result<SchemaSnapshot, String> {
    let mut snapshot = SchemaSnapshot {
        databases: database_names(conn)?,
        ..Default::default()
    };
    for db in snapshot.databases.clone() {
        if db == "temp" {
            continue;
        }
        let q = format!(
            "SELECT name, type FROM {}.sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name COLLATE NOCASE",
            dblazar_core::Dialect::Sqlite.quote_ident(&db)
        );
        let mut stmt = conn.prepare(&q).map_err(|e| e.to_string())?;
        let objects: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let mut cols = conn
            .prepare("SELECT name, type, \"notnull\", pk FROM pragma_table_xinfo(?1, ?2) WHERE hidden = 0 ORDER BY cid")
            .map_err(|e| e.to_string())?;
        for (name, kind) in objects {
            let columns = cols
                .query_map([&name, &db], |r| {
                    Ok(ColumnInfo {
                        name: r.get(0)?,
                        data_type: {
                            let t: String = r.get(1)?;
                            if t.is_empty() { "ANY".into() } else { t }
                        },
                        nullable: r.get::<_, i64>(2)? == 0,
                        pk: r.get::<_, i64>(3)? > 0,
                    })
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            snapshot.tables.push(TableInfo {
                schema: Some(db.clone()),
                name,
                kind: if kind == "view" {
                    TableKind::View
                } else {
                    TableKind::Table
                },
                columns,
            });
        }
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests;
