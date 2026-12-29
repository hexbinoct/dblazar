use super::*;
use crate::profile::ConnectionProfile;
use crate::session::{Notify, Session};

fn no_notify() -> Notify {
    Arc::new(|| {})
}

fn mem() -> (Connection, CancelToken, EventSink, Receiver<Event>) {
    let conn = open(":memory:", false).unwrap_or_else(|e| panic!("{e}"));
    let (tx, rx) = std::sync::mpsc::channel();
    let cancel = CancelToken::default();
    if let Ok(mut g) = cancel.sqlite.lock() {
        *g = Some(conn.get_interrupt_handle());
    }
    (
        conn,
        cancel,
        EventSink {
            tx,
            notify: no_notify(),
        },
        rx,
    )
}

#[test]
fn runs_every_statement_and_keeps_result_sets_separate() {
    let (conn, cancel, sink, _rx) = mem();
    let out = execute(
        &conn,
        1,
        "create table t(id integer primary key, name text, price real);
         insert into t(name, price) values ('a', 1.5), ('b', null);
         select id, name, price from t order by id;
         select count(*) as n from t;",
        1000,
        &cancel,
        &sink,
    );
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.rows_affected, Some(2));
    assert_eq!(out.result_sets.len(), 2);
    let rs = &out.result_sets[0];
    assert_eq!(
        rs.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        vec!["id", "name", "price"]
    );
    assert!(rs.columns[0].numeric && !rs.columns[1].numeric && rs.columns[2].numeric);
    assert_eq!(rs.cell(0, 2), Some("1.5"));
    assert!(rs.is_null(1, 2));
    // count(*) has no declared type: numeric from its first value
    assert!(out.result_sets[1].columns[0].numeric);
    assert_eq!(out.result_sets[1].cell(0, 0), Some("2"));
    assert!(
        out.messages
            .iter()
            .any(|m| m.kind == MessageKind::RowsAffected && m.text == "(2 rows affected)")
    );
}

#[test]
fn trigger_bodies_with_semicolons_work() {
    let (conn, cancel, sink, _rx) = mem();
    let out = execute(
        &conn,
        1,
        "create table a(x int); create table log(x int);
         create trigger trg after insert on a begin insert into log values (new.x); insert into log values (new.x * 10); end;
         insert into a values (7);
         select x from log order by x;",
        100,
        &cancel,
        &sink,
    );
    assert!(out.error.is_none(), "{:?}", out.error);
    let rs = &out.result_sets[0];
    assert_eq!((rs.cell(0, 0), rs.cell(1, 0)), (Some("7"), Some("70")));
}

#[test]
fn stops_at_first_error_keeping_earlier_results() {
    let (conn, cancel, sink, _rx) = mem();
    let out = execute(
        &conn,
        1,
        "select 1 as one; select * from missing_table; select 3",
        100,
        &cancel,
        &sink,
    );
    assert_eq!(out.result_sets.len(), 1);
    let err = out.error.unwrap_or_default();
    assert!(err.contains("Statement 2") && err.contains("no such table"), "{err}");
}

#[test]
fn row_cap_truncates_across_sets() {
    let (conn, cancel, sink, _rx) = mem();
    let sql = "with recursive n(i) as (select 1 union all select i+1 from n where i < 5000) select i from n";
    let out = execute(&conn, 1, sql, 1200, &cancel, &sink);
    assert!(out.truncated);
    assert_eq!(out.result_sets[0].row_count(), 1200);
    assert!(out.result_sets[0].truncated);
}

#[test]
fn cancel_interrupts_a_long_query() {
    let (conn, cancel, sink, _rx) = mem();
    let cancel = Arc::new(cancel);
    let c2 = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        c2.cancel(9);
    });
    let started = Instant::now();
    // Effectively endless: a huge recursive count.
    let out = execute(
        &conn,
        9,
        "with recursive n(i) as (select 1 union all select i+1 from n) select count(*) from n",
        10,
        &cancel,
        &sink,
    );
    let _ = stopper.join();
    assert!(out.canceled, "{:?}", out.error);
    assert!(started.elapsed() < Duration::from_secs(5));
    // the connection still works
    let again = execute(&conn, 10, "select 42", 10, &cancel, &sink);
    assert_eq!(again.result_sets[0].cell(0, 0), Some("42"));
}

#[test]
fn schema_lists_tables_views_columns_with_pk() {
    let (conn, cancel, sink, _rx) = mem();
    execute(
        &conn,
        1,
        "create table users(id integer primary key, email text not null); create view v_users as select email from users;",
        10,
        &cancel,
        &sink,
    );
    let snap = load_schema(&conn).unwrap_or_default();
    let users = snap.tables.iter().find(|t| t.name == "users");
    assert!(users.is_some_and(|t| t.columns.len() == 2 && t.columns[0].pk && !t.columns[1].nullable));
    assert!(
        snap.tables
            .iter()
            .any(|t| t.name == "v_users" && t.kind == TableKind::View)
    );
    assert!(snap.databases.contains(&"main".to_string()));
}

#[test]
fn blobs_show_as_hex() {
    let (conn, cancel, sink, _rx) = mem();
    let out = execute(&conn, 1, "select x'0aff' as b", 10, &cancel, &sink);
    assert_eq!(out.result_sets[0].cell(0, 0), Some("0x0AFF"));
}

#[test]
fn missing_file_is_a_clear_error_unless_create() {
    let path = std::env::temp_dir().join(format!("dblazar-missing-{}.db", uuid::Uuid::new_v4()));
    let p = path.to_string_lossy().to_string();
    assert!(open(&p, false).is_err_and(|e| e.contains("File not found")));
    assert!(open(&p, true).is_ok());
    let _ = std::fs::remove_file(&path);
}

/// End to end through the public Session API (worker thread + channels).
#[test]
fn session_round_trip_on_a_file_database() {
    let path = std::env::temp_dir().join(format!("dblazar-session-{}.db", uuid::Uuid::new_v4()));
    let mut profile = ConnectionProfile::new_sqlite("t", &path.to_string_lossy());
    if let ProfileKind::Sqlite { create, .. } = &mut profile.kind {
        *create = true;
    }
    let s = Session::open(
        ConnectTarget {
            profile,
            password: None,
            database: None,
        },
        no_notify(),
    );
    // A slow disk (CI) makes the script long enough to report its progress first.
    let wait = |s: &Session| loop {
        match s.recv_timeout(Duration::from_secs(10)) {
            Some(Event::Progress { .. }) => {}
            e => break e,
        }
    };
    assert!(matches!(wait(&s), Some(Event::Connected { .. })));
    let id = s.execute(
        "create table k(v text); insert into k values ('hi'); select v from k;".into(),
        100,
    );
    match wait(&s) {
        Some(Event::QueryDone { id: got, outcome }) => {
            assert_eq!(Some(got), id);
            assert_eq!(outcome.result_sets[0].cell(0, 0), Some("hi"));
        }
        other => panic!("unexpected {other:?}"),
    }
    s.send(Request::LoadSchema { database: None });
    assert!(matches!(wait(&s), Some(Event::Schema { snapshot, .. }) if snapshot.tables.iter().any(|t| t.name == "k")));
    drop(s);
    std::thread::sleep(Duration::from_millis(100));
    let _ = std::fs::remove_file(&path);
}
