//! Live check of the SQL Server session worker against a real server.
//!
//!   cargo run -p dblazar-db --example mssql_live -- <saved-connection-name> [database]
//!
//! Uses a connection saved in the DBlazar app (password from Windows Credential Manager, or
//! `DBLAZAR_LIVE_PASSWORD`; never printed), so no server names or credentials live in this
//! repository. Without a database argument it picks the first user database.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dblazar_db::{Event, MessageKind, QueryOutcome, Request, Session, saved_target};

type R<T> = Result<T, String>;

fn check(cond: bool, what: &str) -> R<()> {
    if cond {
        println!("✓ {what}");
        Ok(())
    } else {
        Err(format!("✗ {what}"))
    }
}

fn wait_event(s: &Session) -> R<Event> {
    s.recv_timeout(Duration::from_secs(60))
        .ok_or_else(|| "timed out waiting for the session".to_string())
}

fn run(s: &Session, sql: &str, max_rows: usize) -> R<QueryOutcome> {
    let id = s.execute(sql.to_string(), max_rows).ok_or("session gone")?;
    loop {
        match wait_event(s)? {
            Event::QueryDone { id: got, outcome } if got == id => return Ok(outcome),
            Event::Progress { .. } => {}
            other => println!("  (event: {other:?})"),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(name) = args.first() else {
        eprintln!("usage: mssql_live <saved-connection-name> [database]");
        std::process::exit(2);
    };
    match live(name, args.get(1).map(String::as_str)) {
        Ok(()) => println!("\nAll live SQL Server checks passed."),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn live(name: &str, database: Option<&str>) -> R<()> {
    let target = saved_target(name)?;
    let t0 = Instant::now();
    let s = Session::open(target, Arc::new(|| {}));
    match wait_event(&s)? {
        Event::Connected { database, server } => {
            println!("✓ connected in {:?} to {server}, db = {database:?}", t0.elapsed())
        }
        Event::ConnectFailed(e) => return Err(format!("connect failed: {e}")),
        other => return Err(format!("unexpected {other:?}")),
    }

    s.send(Request::ListDatabases);
    let dbs = match wait_event(&s)? {
        Event::Databases { list, .. } => list,
        other => return Err(format!("unexpected {other:?}")),
    };
    check(dbs.len() > 1, &format!("{} databases listed", dbs.len()))?;
    const SYSTEM: [&str; 4] = ["master", "tempdb", "model", "msdb"];
    let target_db = database
        .map(str::to_string)
        .or_else(|| dbs.iter().find(|d| !SYSTEM.contains(&d.as_str())).cloned())
        .unwrap_or_else(|| dbs[0].clone());

    s.send(Request::UseDatabase(target_db.clone()));
    check(
        matches!(wait_event(&s)?, Event::DatabaseChanged(ref d) if *d == target_db),
        &format!("USE {target_db}"),
    )?;

    s.send(Request::LoadSchema { database: None });
    match wait_event(&s)? {
        Event::Schema { snapshot, database } => {
            let pk = snapshot
                .tables
                .iter()
                .flat_map(|t| t.columns.iter())
                .filter(|c| c.pk)
                .count();
            check(
                !snapshot.tables.is_empty() && pk > 0,
                &format!(
                    "schema of {database:?}: {} tables, {} routines, {pk} pk columns",
                    snapshot.tables.len(),
                    snapshot.routines.len()
                ),
            )?;
        }
        other => return Err(format!("unexpected {other:?}")),
    }

    run(
        &s,
        "CREATE TABLE #dblazar_t(id int); INSERT #dblazar_t VALUES (1),(2),(3)",
        100,
    )?;
    let o = run(&s, "SELECT id FROM #dblazar_t ORDER BY id", 100)?;
    check(
        o.result_sets.first().map(|r| r.row_count()) == Some(3),
        "#temp table survives between runs (plain batches, one session)",
    )?;

    let o = run(
        &s,
        "PRINT 'hello'; SELECT 1 AS a; SELECT 'x' AS b, 2 AS c; UPDATE #dblazar_t SET id = id + 10 WHERE id > 1",
        100,
    )?;
    println!("  messages: {:?}", o.messages);
    check(o.result_sets.len() == 2, "two result sets kept separate")?;
    check(
        o.messages
            .iter()
            .any(|m| m.kind == MessageKind::Info && m.text == "hello"),
        "PRINT message captured",
    )?;
    check(
        o.rows_affected == Some(2),
        &format!("rows affected counted for DML only ({:?})", o.rows_affected),
    )?;

    let o = run(
        &s,
        "SELECT 1 AS before_error; SELECT * FROM no_such_table_dblazar; SELECT 3 AS after_error",
        100,
    )?;
    println!("  sets={} error={:?}", o.result_sets.len(), o.error);
    check(
        o.result_sets.len() == 1 && o.error.as_deref().is_some_and(|e| e.contains("no_such_table_dblazar")),
        "error mid-batch reported; results before it kept (Msg 208 aborts the rest of the batch, as in SSMS)",
    )?;

    let o = run(&s, "SELECT 1 AS x\nGO\nSELECT 2 AS y\nGO 2", 100)?;
    check(o.result_sets.len() == 3, "GO splits batches; GO 2 repeats")?;

    let o = run(&s, "USE master; SELECT DB_NAME()", 100)?;
    check(
        o.database.as_deref() == Some("master"),
        "USE inside a script is reported back",
    )?;

    let o = run(
        &s,
        "SELECT TOP 50000 a.object_id, a.name, a.create_date FROM sys.all_objects a CROSS JOIN sys.all_objects b",
        1000,
    )?;
    check(
        o.truncated && o.result_sets.first().map(|r| r.row_count()) == Some(1000),
        "row cap truncates and keeps the session",
    )?;
    let rs = o.result_sets.first().ok_or("no rows")?;
    check(
        rs.cell(0, 2).is_some_and(|d| d.len() == 23),
        &format!("datetime formatted SSMS-style: {:?}", rs.cell(0, 2)),
    )?;

    let id = s
        .execute("WAITFOR DELAY '00:00:20'; SELECT 1".into(), 10)
        .ok_or("gone")?;
    std::thread::sleep(Duration::from_millis(400));
    let t1 = Instant::now();
    s.cancel(id);
    let o = loop {
        match wait_event(&s)? {
            Event::QueryDone { outcome, .. } => break outcome,
            _ => continue,
        }
    };
    check(
        o.canceled && t1.elapsed() < Duration::from_secs(5),
        &format!("Stop cancels WAITFOR in {:?}", t1.elapsed()),
    )?;
    println!(
        "  stop outcome: canceled={} error={:?} messages={:?}",
        o.canceled, o.error, o.messages
    );
    let o = run(&s, "SELECT COUNT(*) FROM #dblazar_t", 10)?;
    println!(
        "  after stop: error={:?} messages={:?} cell={:?}",
        o.error,
        o.messages,
        o.result_sets.first().and_then(|r| r.cell(0, 0))
    );
    check(
        o.result_sets.first().and_then(|r| r.cell(0, 0)) == Some("3"),
        "session (and its #temp table) still usable after Stop",
    )?;

    let o = run(
        &s,
        "SELECT CAST(1.50 AS decimal(10,2)) d, NEWID() g, CAST(0x0AFF AS varbinary(2)) b, CAST('2024-01-02 03:04:05.1234567' AS datetime2) dt2, CAST(NULL AS int) n, CAST(1 AS bit) bt",
        10,
    )?;
    let rs = o.result_sets.first().ok_or("no rows")?;
    println!("  values: {:?}", (0..6).map(|c| rs.cell(0, c)).collect::<Vec<_>>());
    check(
        rs.cell(0, 0) == Some("1.50")
            && rs.cell(0, 2) == Some("0x0AFF")
            && rs.cell(0, 3) == Some("2024-01-02 03:04:05.1234567")
            && rs.is_null(0, 4)
            && rs.cell(0, 5) == Some("1"),
        "decimal / binary / datetime2 / NULL / bit formatting",
    )?;
    check(
        rs.columns[0].numeric && !rs.columns[1].numeric,
        "numeric flags from column types",
    )?;

    s.send(Request::UseDatabase("no_such_db_dblazar".into()));
    check(
        matches!(wait_event(&s)?, Event::Error(ref e) if e.contains("no_such_db_dblazar")),
        "switching to a missing database is a clean error",
    )?;
    Ok(())
}
