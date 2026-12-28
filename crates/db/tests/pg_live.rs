//! The PostgreSQL worker against a real server. Point it at a throwaway one, for example
//!
//!   docker run -d --name dblazar-pg -e POSTGRES_PASSWORD=pw -p 127.0.0.1:55432:5432 postgres:17-alpine
//!   set DBLAZAR_LIVE_PG=postgres://postgres:pw@localhost:55432/postgres
//!   cargo test -p dblazar-db --test pg_live -- --ignored
//!
//! Permanent objects are created only in a database of the test's own, dropped at the end.

// Test helpers: clippy.toml's exemption covers only the #[test] functions themselves.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use dblazar_core::schema::{RoutineKind, SchemaSnapshot, TableKind};
use dblazar_db::{
    ConnectTarget, ConnectionProfile, Event, MessageKind, PgSettings, PgSsl, ProfileKind, QueryOutcome, Request,
    Session,
};

mod proxy;
use proxy::{DROP, FREEZE, Proxy};

fn target() -> ConnectTarget {
    let url =
        std::env::var("DBLAZAR_LIVE_PG").expect("set DBLAZAR_LIVE_PG=postgres://user:password@host:port/database");
    let (settings, password) = PgSettings::from_url(&url).expect("DBLAZAR_LIVE_PG is not a postgres:// URL");
    let mut profile = ConnectionProfile::new_postgres("live", "", "");
    profile.kind = ProfileKind::Postgres(settings);
    ConnectTarget {
        profile,
        password,
        database: None,
    }
}

fn settings(t: &mut ConnectTarget) -> &mut PgSettings {
    match &mut t.profile.kind {
        ProfileKind::Postgres(s) => s,
        _ => unreachable!(),
    }
}

fn event(s: &Session) -> Event {
    s.recv_timeout(Duration::from_secs(30)).expect("an event within 30 s")
}

fn open(t: ConnectTarget) -> Session {
    let s = Session::open(t, Arc::new(|| {}));
    match event(&s) {
        Event::Connected { database, server } => {
            assert!(database.is_some() && server.contains("PostgreSQL 1"), "{server}");
        }
        e => panic!("{e:?}"),
    }
    s
}

fn outcome(s: &Session) -> QueryOutcome {
    loop {
        match event(s) {
            Event::QueryDone { outcome, .. } => return outcome,
            Event::Progress { .. } => {}
            e => panic!("{e:?}"),
        }
    }
}

fn run_capped(s: &Session, sql: &str, max_rows: usize) -> QueryOutcome {
    s.execute(sql.into(), max_rows).expect("session alive");
    outcome(s)
}

fn run(s: &Session, sql: &str) -> QueryOutcome {
    run_capped(s, sql, 100_000)
}

fn ok(s: &Session, sql: &str) -> QueryOutcome {
    let o = run(s, sql);
    assert!(o.error.is_none(), "{sql}: {:?}", o.error);
    o
}

fn cell(o: &QueryOutcome, set: usize, col: usize) -> Option<&str> {
    o.result_sets.get(set).and_then(|r| r.cell(0, col))
}

fn has_info(o: &QueryOutcome, text: &str) -> bool {
    o.messages
        .iter()
        .any(|m| m.kind == MessageKind::Info && m.text.contains(text))
}

fn schema(s: &Session, database: Option<&str>) -> Result<SchemaSnapshot, String> {
    s.send(Request::LoadSchema {
        database: database.map(Into::into),
    });
    match s.recv_timeout(Duration::from_secs(90)) {
        Some(Event::Schema { snapshot, .. }) => Ok(snapshot),
        Some(Event::Error(e)) => Err(e),
        e => panic!("{e:?}"),
    }
}

#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn scripts_values_and_messages() {
    let s = open(target());
    let o = ok(
        &s,
        "create temp table t(id int primary key, name text, price numeric(10,2));
         insert into t values (1, 'a;b', 1.50), (2, null, 2);
         update t set price = price + 1 where id = 2;
         select * from t order by id; select count(*) as n from t",
    );
    assert_eq!(o.rows_affected, Some(3));
    assert_eq!(o.result_sets.len(), 2);
    let rs = &o.result_sets[0];
    let types: Vec<_> = rs.columns.iter().map(|c| (c.type_name.as_str(), c.numeric)).collect();
    assert_eq!(types, [("integer", true), ("text", false), ("numeric", true)]);
    assert_eq!((rs.cell(0, 1), rs.cell(1, 2)), (Some("a;b"), Some("3.00")));
    assert!(rs.is_null(1, 1));

    let o = ok(
        &s,
        r#"create type pg_temp.mood as enum ('happy', 'sad');
          select true, null::int, '\x0aff'::bytea, 'é ✓', array[1,2], '{"a": 1}'::jsonb,
                 timestamptz '2024-01-02 03:04:05+00' at time zone 'utc', 'sad'::pg_temp.mood, repeat('x', 100)::bytea"#,
    );
    let got: Vec<_> = (0..8).map(|c| cell(&o, 0, c)).collect();
    assert_eq!(
        got,
        [
            Some("true"),
            None,
            Some("\\x0aff"),
            Some("é ✓"),
            Some("{1,2}"),
            Some("{\"a\": 1}"),
            Some("2024-01-02 03:04:05"),
            Some("sad")
        ]
    );
    assert!(cell(&o, 0, 8).is_some_and(|b| b.ends_with("… (100 bytes)")));
    assert!(
        o.result_sets[0].columns[7].type_name.contains("mood"),
        "enum type is named"
    );

    let o = ok(
        &s,
        "do $$ begin raise notice 'hello; %', 42; end $$; copy (select 1, 'x') to stdout; select; -- done",
    );
    assert!(has_info(&o, "NOTICE: hello; 42"), "{:?}", o.messages);
    assert_eq!(cell(&o, 0, 0), Some("1\tx"));

    let o = run(&s, "copy t from stdin; select 1");
    assert!(o.error.is_some_and(|e| e.contains("COPY FROM STDIN")));
    assert_eq!(cell(&ok(&s, "select count(*) from t"), 0, 0), Some("2"));
}

#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn errors_and_transactions() {
    let s = open(target());
    ok(&s, "create temp table t(id int)");
    // Each statement commits by itself, so the insert before the error stays.
    let o = run(
        &s,
        "insert into t values (1);\nselect 7 as kept;\n\nselect\n  nope\nfrom t;\ninsert into t values (2)",
    );
    let e = o.error.clone().unwrap_or_default();
    assert!(
        e.contains("\"nope\"") && e.contains("line 5") && e.contains("42703"),
        "{e}"
    );
    assert_eq!(cell(&o, 0, 0), Some("7"));
    assert!(has_info(&o, "remaining 1 statement did not run"), "{:?}", o.messages);
    assert_eq!(cell(&ok(&s, "select count(*) from t"), 0, 0), Some("1"));

    let o = ok(&s, "begin; insert into t values (3)");
    assert!(has_info(&o, "A transaction is open"));
    s.send(Request::UseDatabase("postgres".into()));
    assert!(
        matches!(event(&s), Event::Error(e) if e.contains("transaction is open")),
        "switching must not roll the transaction back"
    );
    assert!(has_info(&run(&s, "select 1/0"), "run ROLLBACK"));
    ok(&s, "rollback");
    assert_eq!(cell(&ok(&s, "select count(*) from t"), 0, 0), Some("1"));
}

#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn row_cap_never_undoes_work() {
    let s = open(target());
    // A plain read is canceled: far too many rows to read to the end.
    let t0 = Instant::now();
    let o = run_capped(&s, "select generate_series(1, 2000000000)", 1000);
    assert!(o.truncated && o.error.is_none() && !o.canceled, "{:?}", o.error);
    assert_eq!(o.result_sets[0].row_count(), 1000);
    assert!(t0.elapsed() < Duration::from_secs(15), "{:?}", t0.elapsed());

    // Exactly the cap is not truncated.
    assert!(!run_capped(&s, "select generate_series(1, 1000)", 1000).truncated);

    // A write that returns more rows than the cap still completes.
    let o = run_capped(
        &s,
        "create temp table t(id int); insert into t select generate_series(1, 5000) returning id",
        1000,
    );
    assert!(o.truncated && o.error.is_none(), "{:?}", o.error);
    assert_eq!(o.rows_affected, Some(5000));
    assert_eq!(cell(&ok(&s, "select count(*) from t"), 0, 0), Some("5000"));

    // So does an open transaction.
    ok(&s, "begin; delete from t where id <= 1000");
    let o = run_capped(&s, "select * from t", 10);
    assert!(o.truncated && o.error.is_none());
    ok(&s, "commit");
    assert_eq!(cell(&ok(&s, "select count(*) from t"), 0, 0), Some("4000"));
}

#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn stop_keeps_the_session() {
    let s = open(target());
    ok(&s, "create temp table keep(id int)");
    let id = s.execute("select pg_sleep(20); select 1".into(), 10).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let t0 = Instant::now();
    s.cancel(id);
    let o = outcome(&s);
    assert!(o.canceled && o.error.is_none(), "{:?}", o.messages);
    assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
    ok(&s, "select * from keep");
}

#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn databases_and_schema() {
    let s = open(target());
    let db = format!("dblazar_test_{}", std::process::id());
    ok(&s, &format!("create database {db}"));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.send(Request::ListDatabases);
        match event(&s) {
            Event::Databases { list, switchable, .. } => {
                assert!(
                    switchable && list.contains(&db) && !list.contains(&"template1".to_string()),
                    "{list:?}"
                );
            }
            e => panic!("{e:?}"),
        }
        s.send(Request::UseDatabase(db.clone()));
        assert!(matches!(event(&s), Event::DatabaseChanged(d) if d == db));
        let o = ok(
            &s,
            "create schema crm;
             create table crm.\"Contact List\"(id uuid, part int, email varchar(80) not null, at timestamptz(3),
                                              primary key (part, id));
             create table empty_table();
             create table parts(k int, v text) partition by list (k);
             create view v as select 1 as one;
             create materialized view mv as select 2 as two;
             create function add(a int, b int) returns int begin atomic select a + b; end;
             create function add(a text) returns text language sql as $$ select a; $$;
             create procedure proc() language plpgsql as $$ begin null; end $$;
             select current_database(), add(1, 2)",
        );
        assert_eq!((cell(&o, 0, 0), cell(&o, 0, 1)), (Some(db.as_str()), Some("3")));
        assert_eq!(o.database.as_deref(), Some(db.as_str()));

        let snap = schema(&s, None).unwrap();
        let find = |n: &str| {
            snap.tables
                .iter()
                .find(|t| t.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        let contacts = find("Contact List");
        assert_eq!(contacts.schema.as_deref(), Some("crm"));
        let cols: Vec<_> = contacts
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable, c.pk))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "uuid", false, true),
                ("part", "integer", false, true),
                ("email", "varchar(80)", false, false),
                ("at", "timestamptz(3)", true, false),
            ]
        );
        assert!(find("empty_table").columns.is_empty());
        assert_eq!(find("parts").kind, TableKind::Table);
        assert_eq!((find("v").kind, find("mv").kind), (TableKind::View, TableKind::View));
        assert_eq!(snap.tables.len(), 5, "no system tables");
        let routines: Vec<_> = snap.routines.iter().map(|r| (r.name.as_str(), r.kind)).collect();
        assert_eq!(
            routines,
            [("add", RoutineKind::Function), ("proc", RoutineKind::Procedure)],
            "overloads listed once"
        );

        // Another session loads this database's schema without switching to it.
        let other = open(target());
        assert_eq!(schema(&other, Some(&db)).unwrap().tables.len(), 5);
        assert!(schema(&other, Some("no_such_db")).unwrap_err().contains("no_such_db"));
        s.send(Request::UseDatabase("no_such_db".into()));
        assert!(matches!(event(&s), Event::Error(e) if e.contains("no_such_db")));
        ok(&s, "select * from crm.\"Contact List\"");
    }));
    drop(s);
    ok(&open(target()), &format!("drop database {db} with (force)"));
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn connect_errors_and_ssl() {
    let failed = |t: ConnectTarget| match event(&Session::open(t, Arc::new(|| {}))) {
        Event::ConnectFailed(e) => e,
        e => panic!("{e:?}"),
    };
    let mut t = target();
    t.password = Some("wrong".into());
    assert!(failed(t).contains("28P01"));
    let mut t = target();
    t.database = Some("no_such_db".into());
    assert!(failed(t).contains("no_such_db"));
    let mut t = target();
    settings(&mut t).port = Some(1);
    assert!(failed(t).contains("Nothing is listening"));

    let mut t = target();
    settings(&mut t).ssl = PgSsl::Disable;
    let o = ok(&open(t), "show ssl");
    let mut t = target();
    settings(&mut t).ssl = PgSsl::Require;
    if cell(&o, 0, 0) == Some("on") {
        let s = open(t);
        let q = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";
        assert_eq!(cell(&ok(&s, q), 0, 0), Some("true"));
        // Stop travels over its own encrypted connection.
        let id = s.execute("select pg_sleep(20)".into(), 10).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        s.cancel(id);
        assert!(outcome(&s).canceled);
        let mut t = target();
        settings(&mut t).ssl = PgSsl::VerifyFull;
        assert!(failed(t).contains("SSL"), "a self-signed certificate is refused");
    } else {
        println!("server has ssl = off: encrypted connections not covered");
        assert!(failed(t).contains("does not support SSL"));
    }
}

// ------------------------------------------------------------------ lost connections

fn proxied() -> (Proxy, ConnectTarget) {
    let mut t = target();
    let s = settings(&mut t);
    let proxy = Proxy::start((s.host.replace("localhost", "127.0.0.1"), s.port()));
    s.host = "127.0.0.1".into();
    s.port = Some(proxy.port);
    (proxy, t)
}

#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn schema_reload_survives_a_dropped_connection() {
    let (proxy, t) = proxied();
    let s = open(t);
    schema(&s, None).unwrap();
    for _ in 0..3 {
        proxy.hit(DROP);
        schema(&s, None).expect("reconnects by itself");
    }
}

/// Takes 40 s: a silent connection is only checked after 30 s without use.
#[test]
#[ignore = "needs a live PostgreSQL; set DBLAZAR_LIVE_PG"]
fn idle_connections_that_went_silent_are_replaced() {
    let (proxy, t) = proxied();
    let meta = open(t.clone());
    let tab = open(t.clone());
    let in_tx = open(t);
    ok(&in_tx, "begin; select 1");
    proxy.hit(FREEZE);
    std::thread::sleep(Duration::from_secs(31));
    let t0 = Instant::now();
    schema(&meta, None).expect("schema over a new connection");
    let o = ok(&tab, "select 1");
    assert!(has_info(&o, "reconnected"), "{:?}", o.messages);
    // Half a transaction must not run (and commit) by itself on the new connection.
    let o = run(&in_tx, "select 2");
    assert!(
        o.error.is_some_and(|e| e.contains("nothing was run")) && o.result_sets.is_empty(),
        "lost transaction"
    );
    ok(&in_tx, "select 3");
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
}
