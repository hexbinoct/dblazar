//! Lost connections of the SQL Server worker, against a real server saved in DBlazar by name
//! (`examples/mssql_live.rs` checks everything else):
//!
//!   set DBLAZAR_LIVE_MSSQL=<saved connection name>
//!   cargo test -p dblazar-db --test mssql_live -- --ignored

// Test helpers: clippy.toml's exemption covers only the #[test] functions themselves.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use dblazar_db::{ConnectTarget, Event, ProfileKind, Request, Session, saved_target};

mod proxy;
use proxy::{DROP, FREEZE, Proxy};

fn event(s: &Session) -> Event {
    s.recv_timeout(Duration::from_secs(90)).expect("an event within 90 s")
}

fn open(t: ConnectTarget) -> Session {
    let s = Session::open(t, Arc::new(|| {}));
    match event(&s) {
        Event::Connected { .. } => s,
        e => panic!("{e:?}"),
    }
}

/// A target that reaches the saved server through a proxy.
fn proxied() -> (Proxy, ConnectTarget) {
    let name = std::env::var("DBLAZAR_LIVE_MSSQL").expect("set DBLAZAR_LIVE_MSSQL to a saved connection's name");
    let mut t = saved_target(&name).unwrap();
    let s = open(t.clone());
    s.execute(
        "SELECT local_tcp_port FROM sys.dm_exec_connections WHERE session_id = @@SPID".into(),
        1,
    );
    let port = loop {
        if let Event::QueryDone { outcome, .. } = event(&s) {
            break outcome.result_sets[0].cell(0, 0).unwrap().parse().unwrap();
        }
    };
    let ProfileKind::MsSql(m) = &mut t.profile.kind else {
        panic!("{name} is not a SQL Server connection");
    };
    let host = dblazar_db::profile::parse_server(&m.server, m.port).host;
    let proxy = Proxy::start((host.replace("localhost", "127.0.0.1"), port));
    m.server = "127.0.0.1".into();
    m.port = Some(proxy.port);
    (proxy, t)
}

fn load_schema(s: &Session) -> Result<usize, String> {
    s.send(Request::LoadSchema { database: None });
    match event(s) {
        Event::Schema { snapshot, .. } => Ok(snapshot.databases.len()),
        Event::Error(e) => Err(e),
        e => panic!("{e:?}"),
    }
}

#[test]
#[ignore = "needs a live SQL Server; set DBLAZAR_LIVE_MSSQL"]
fn schema_reload_survives_a_dropped_connection() {
    let (proxy, t) = proxied();
    let s = open(t);
    load_schema(&s).unwrap();
    for _ in 0..3 {
        proxy.hit(DROP);
        load_schema(&s).expect("reconnects by itself");
    }
}

/// Takes 40 s: a silent connection is only checked after 30 s without use.
#[test]
#[ignore = "needs a live SQL Server; set DBLAZAR_LIVE_MSSQL"]
fn schema_reload_survives_a_connection_that_went_silent() {
    let (proxy, t) = proxied();
    let s = open(t);
    load_schema(&s).unwrap();
    proxy.hit(FREEZE);
    std::thread::sleep(Duration::from_secs(31));
    let t0 = Instant::now();
    load_schema(&s).expect("schema over a new connection");
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
}
