//! Backup and restore. SQLite runs always; the servers need throwaway ones, because the tests
//! create, replace and drop databases:
//!
//!   docker run -d -e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD=Throwaway-Pw1 -p 127.0.0.1:51433:1433 mcr.microsoft.com/mssql/server:2022-latest
//!   set DBLAZAR_THROWAWAY_MSSQL=sa:Throwaway-Pw1@127.0.0.1,51433
//!   set DBLAZAR_LIVE_PG=postgres://postgres:pw@localhost:55432/postgres      (and pg_dump installed)
//!   set DBLAZAR_LIVE_PG_NEWER=…    optional: a newer major version, to restore from it to the older
//!   cargo test -p dblazar-db --test backup -- --ignored

// Test helpers: clippy.toml's exemption covers only the #[test] functions themselves.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dblazar_db::backup::{Job, JobError, JobEvent, JobOutput, JobSpec};
use dblazar_db::{ConnectTarget, ConnectionProfile, Event, PgSettings, ProfileKind, QueryOutcome, Session};

const LONG: Duration = Duration::from_secs(120);

fn target(profile: ConnectionProfile, password: Option<&str>) -> ConnectTarget {
    ConnectTarget {
        profile,
        password: password.map(str::to_string),
        database: None,
    }
}

fn job(t: &ConnectTarget, spec: JobSpec) -> Job {
    Job::start(t.clone(), spec, Arc::new(|| {}))
}

fn run(t: &ConnectTarget, spec: JobSpec) -> Result<JobOutput, JobError> {
    job(t, spec).wait(LONG, |_, _| {})
}

fn fails(t: &ConnectTarget, spec: JobSpec) -> String {
    match run(t, spec) {
        Err(JobError::Failed(e)) => e,
        r => panic!("expected a failure, got {r:?}"),
    }
}

/// Stop a job at its first percentage; returns how it ended.
fn stop_midway(t: &ConnectTarget, spec: JobSpec) -> Result<JobOutput, JobError> {
    let mut j = job(t, spec);
    let end = std::time::Instant::now() + LONG;
    loop {
        match j.try_recv() {
            Some(JobEvent::Progress { fraction: Some(f), .. }) if f > 0.0 => j.cancel(),
            Some(JobEvent::Done(r)) => return r,
            _ => std::thread::sleep(Duration::from_millis(1)),
        }
        assert!(std::time::Instant::now() < end, "never ended");
    }
}

fn backup(database: &str, file: &str) -> JobSpec {
    JobSpec::Backup {
        database: database.into(),
        file: file.into(),
        overwrite: false,
    }
}

fn restore(file: &str, database: &str, replace: bool) -> JobSpec {
    JobSpec::Restore {
        file: file.into(),
        database: database.into(),
        replace,
        owners: true,
    }
}

fn open(t: &ConnectTarget, database: Option<&str>) -> Session {
    let mut t = t.clone();
    t.database = database.map(str::to_string);
    let s = Session::open(t, Arc::new(|| {}));
    match s.recv_timeout(LONG) {
        Some(Event::Connected { .. }) => s,
        e => panic!("{e:?}"),
    }
}

fn query(s: &Session, sql: &str) -> QueryOutcome {
    s.execute(sql.into(), 1000);
    loop {
        match s.recv_timeout(LONG) {
            Some(Event::QueryDone { outcome, .. }) => return outcome,
            Some(Event::Progress { .. }) => {}
            e => panic!("{e:?}"),
        }
    }
}

/// Run SQL and return the first column of the last result.
fn sql(t: &ConnectTarget, database: Option<&str>, text: &str) -> Vec<String> {
    let o = query(&open(t, database), text);
    assert_eq!(o.error, None, "{text}");
    let Some(r) = o.result_sets.last() else {
        return Vec::new();
    };
    (0..r.row_count())
        .map(|i| r.cell(i, 0).unwrap_or("NULL").to_string())
        .collect()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        let d = std::env::temp_dir().join(format!("dblazar-backup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_string()
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn damage(from: &str, to: &str) {
    let mut bytes = std::fs::read(from).unwrap();
    let middle = bytes.len() / 2;
    for b in &mut bytes[middle..middle + 4096] {
        *b ^= 0x5a;
    }
    std::fs::write(to, bytes).unwrap();
}

// ------------------------------------------------------------------ SQLite

fn sqlite(path: &str) -> ConnectTarget {
    let mut p = ConnectionProfile::new_sqlite("t", path);
    if let ProfileKind::Sqlite { create, .. } = &mut p.kind {
        *create = true;
    }
    target(p, None)
}

const SQLITE_ROWS: &str = "create table t(i integer primary key, s text);
    with recursive n(i) as (select 1 union all select i + 1 from n where i < 100000)
    insert into t select i, 'row ' || i from n;";

#[test]
fn sqlite_backup_and_restore() {
    let d = TempDir::new();
    let (db, bak) = (d.file("live.db"), d.file("copy.db"));
    let t = sqlite(&db);
    // an open tab in WAL mode: the newest rows are not in the main file yet
    let tab = open(&t, None);
    query(&tab, "pragma journal_mode = wal");
    assert_eq!(query(&tab, SQLITE_ROWS).error, None);

    let mut fractions = Vec::new();
    let r = job(&t, backup("main", &bak)).wait(LONG, |f, _| fractions.extend(f));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.contains("Backed up and checked")),
        "{r:?}"
    );
    assert_eq!(fractions.last(), Some(&1.0));
    assert_eq!(sql(&sqlite(&bak), None, "select count(*) from t"), ["100000"]);
    assert!(fails(&t, backup("main", &bak)).contains("already exists"));
    assert!(fails(&t, backup("main", &db)).contains("the database itself"));

    match run(&t, JobSpec::Inspect { file: bak.clone() }) {
        Ok(JobOutput::Contents { text, .. }) => assert!(text.contains("1 table,"), "{text}"),
        r => panic!("{r:?}"),
    }

    // restore over the live file while the tab stays open; the tab sees the old rows again
    assert_eq!(query(&tab, "delete from t where i > 10").error, None);
    assert!(fails(&t, restore(&bak, &db, false)).contains("already exists"));
    assert!(run(&t, restore(&bak, &db, true)).is_ok());
    let o = query(&tab, "select count(*) from t");
    assert_eq!(o.result_sets[0].cell(0, 0), Some("100000"));

    // and to a new file
    let new = d.file("new.db");
    assert!(run(&t, restore(&bak, &new, false)).is_ok());
    assert_eq!(sql(&sqlite(&new), None, "select count(*) from t"), ["100000"]);
    assert!(!d.names().iter().any(|n| n.contains("partial")), "{:?}", d.names());
}

#[test]
fn sqlite_damaged_or_stopped_restores_change_nothing() {
    let d = TempDir::new();
    let (db, bak, bad) = (d.file("live.db"), d.file("copy.db"), d.file("bad.db"));
    let t = sqlite(&db);
    sql(&t, None, SQLITE_ROWS);
    assert!(run(&t, backup("main", &bak)).is_ok());
    sql(&t, None, "delete from t where i > 10");
    let rows = || sql(&t, None, "select count(*) from t");

    damage(&bak, &bad);
    fails(&t, restore(&bad, &db, true));
    std::fs::write(&bad, "hello, this is not a database at all, just text").unwrap();
    fails(&t, restore(&bad, &db, true));
    assert_eq!(rows(), ["10"]);

    // someone is writing
    let other = open(&t, None);
    query(&other, "begin immediate; insert into t values (0, 'x')");
    let e = fails(&t, restore(&bak, &db, true));
    assert!(e.contains("try again") && e.contains("not changed"), "{e}");
    query(&other, "commit");
    assert_eq!(rows(), ["11"]);

    // stopped before it began writing for good
    let j = job(&t, restore(&bak, &db, true));
    j.cancel();
    assert_eq!(j.wait(LONG, |_, _| {}), Err(JobError::Canceled));
    assert_eq!(rows(), ["11"]);
    let j = job(&t, backup("main", &d.file("stopped.db")));
    j.cancel();
    assert_eq!(j.wait(LONG, |_, _| {}), Err(JobError::Canceled));
    assert!(!d.names().iter().any(|n| n.contains("stopped")), "{:?}", d.names());
}

// ------------------------------------------------------------------ SQL Server

fn mssql() -> ConnectTarget {
    let v = std::env::var("DBLAZAR_THROWAWAY_MSSQL").expect("set DBLAZAR_THROWAWAY_MSSQL=user:password@host,port");
    let (login, server) = v.rsplit_once('@').unwrap();
    let (user, password) = login.split_once(':').unwrap();
    target(ConnectionProfile::new_mssql("t", server, user), Some(password))
}

fn mssql_databases(t: &ConnectTarget, like: &str) -> Vec<String> {
    let q = format!(
        "select name + ' ' + user_access_desc collate database_default from sys.databases where name like '{like}%' order by name"
    );
    sql(t, None, &q)
}

/// The server's folder, and a prefix no other run uses.
fn mssql_place(t: &ConnectTarget) -> (String, String) {
    let Ok(JobOutput::ServerFiles { folder: Some(f), .. }) = run(t, JobSpec::ServerFiles) else {
        panic!("no backup folder");
    };
    (f, format!("dblz{}", &uuid::Uuid::new_v4().simple().to_string()[..8]))
}

/// Extensions of the files on the server that belong to `id`.
fn mssql_files(t: &ConnectTarget, folder: &str, id: &str) -> Vec<String> {
    let q = format!(
        "set nocount on; create table #d(name nvarchar(500), depth int, is_file int); \
         insert #d exec master.sys.xp_dirtree N'{folder}', 1, 1; \
         select right(name, 3) from #d where name like '{id}%' order by 1"
    );
    sql(t, None, &q)
}

/// The listing can miss an entry while another test changes the folder, so it gets a few tries.
fn mssql_expect_files(t: &ConnectTarget, folder: &str, id: &str, expected: &[&str]) {
    let mut found = Vec::new();
    for _ in 0..10 {
        found = mssql_files(t, folder, id);
        if found == expected {
            return;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    panic!("files of {id}: {found:?}, expected {expected:?}");
}

fn mssql_delete_files(t: &ConnectTarget, folder: &str, id: &str) {
    sql(t, None, &format!("exec master.sys.xp_delete_files N'{folder}{id}*'"));
    mssql_expect_files(t, folder, id, &[]);
}

#[test]
#[ignore = "needs a throwaway SQL Server; set DBLAZAR_THROWAWAY_MSSQL"]
fn mssql_backup_and_restore() {
    let t = mssql();
    let (folder, id) = mssql_place(&t);
    let (db, file) = (format!("{id} it's]x"), format!("{folder}{id} it's.bak"));
    let q = format!("[{}]", db.replace(']', "]]"));
    sql(&t, None, &format!("create database {q}"));
    sql(
        &t,
        Some(&db),
        "create table t(s nvarchar(50)); insert t values (N'سلام'), (N'two')",
    );

    let mut fractions = Vec::new();
    let r = job(&t, backup(&db, &file)).wait(LONG, |f, _| fractions.extend(f));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.contains("checked it")),
        "{r:?}"
    );
    assert!(fractions.is_sorted() && fractions.last() == Some(&1.0), "{fractions:?}");
    assert!(fails(&t, backup(&db, &file)).contains("already exists"));
    let Ok(JobOutput::ServerFiles { backups, .. }) = run(&t, JobSpec::ServerFiles) else {
        panic!("no list");
    };
    assert!(backups.contains(&file), "{backups:?}");
    match run(&t, JobSpec::Inspect { file: file.clone() }) {
        Ok(JobOutput::Contents { database, text }) => {
            assert_eq!(database.as_ref(), Some(&db));
            assert!(
                text.contains("SQL Server version 1") && !text.contains("newest of"),
                "{text}"
            );
        }
        r => panic!("{r:?}"),
    }

    // replace it while somebody has a transaction open in it
    let tab = open(&t, Some(&db));
    query(&tab, "begin tran; delete t");
    assert!(fails(&t, restore(&file, &db, false)).contains("already exists"));
    let r = run(&t, restore(&file, &db, true));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.ends_with("replacing the old one")),
        "{r:?}"
    );
    assert_eq!(sql(&t, Some(&db), "select s from t order by s desc"), ["سلام", "two"]);
    assert_eq!(mssql_databases(&t, &id), [format!("{db} MULTI_USER")]);

    // under a new name, beside the original
    let copy = format!("{id}_copy");
    assert!(run(&t, restore(&file, &copy, false)).is_ok());
    assert_eq!(sql(&t, Some(&copy), "select count(*) from t"), ["2"]);

    // overwriting the backup really starts the file afresh
    let spec = JobSpec::Backup {
        database: copy.clone(),
        file: file.clone(),
        overwrite: true,
    };
    assert!(run(&t, spec).is_ok());
    match run(&t, JobSpec::Inspect { file: file.clone() }) {
        Ok(JobOutput::Contents { database, text }) => {
            assert_eq!(database.as_ref(), Some(&copy));
            assert!(!text.contains("newest of"), "{text}");
        }
        r => panic!("{r:?}"),
    }
    mssql_expect_files(&t, &folder, &id, &["bak", "ldf", "ldf", "mdf", "mdf"]);
    sql(&t, None, &format!("drop database {q}; drop database [{copy}]"));
    mssql_delete_files(&t, &folder, &id);
}

#[test]
#[ignore = "needs a throwaway SQL Server; set DBLAZAR_THROWAWAY_MSSQL"]
fn mssql_failed_or_stopped_restores_change_nothing() {
    let t = mssql();
    let (folder, id) = mssql_place(&t);
    let file = format!("{folder}{id}.bak");
    sql(
        &t,
        None,
        &format!("create database {id}; alter database {id} set recovery simple"),
    );
    // about 300 MB, so there is something to stop
    let fill = "create table t(i int, b char(8000) default 'x'); insert t(i) select top 40000 1 from sys.all_columns a, sys.all_columns b";
    sql(&t, Some(&id), fill);
    let r = run(&t, backup(&id, &file));
    assert!(r.is_ok(), "{r:?}");
    sql(&t, Some(&id), "create table since_then(i int)");
    let intact = || {
        assert_eq!(sql(&t, Some(&id), "select count(*) from since_then"), ["0"]);
        assert_eq!(mssql_databases(&t, &id), [format!("{id} MULTI_USER")]);
        mssql_expect_files(&t, &folder, &id, &["bak", "ldf", "mdf"]); // nothing left on the disk
    };

    assert_eq!(stop_midway(&t, restore(&file, &id, true)), Err(JobError::Canceled));
    intact();
    assert_eq!(
        stop_midway(&t, restore(&file, &format!("{id}_new"), false)),
        Err(JobError::Canceled)
    );
    intact();

    // not a backup, not there, not allowed
    let master = sql(
        &t,
        None,
        "select physical_name from master.sys.database_files where file_id = 1",
    );
    for bad in [master[0].as_str(), "/no/such.bak"] {
        fails(&t, restore(bad, &id, true));
        intact();
    }
    assert!(fails(&t, restore(&file, "MSDB", true)).contains("system database"));
    let e = fails(&t, backup(&id, &format!("{file}/x.bak")));
    assert!(
        e.contains("Cannot open backup device") && !e.contains("terminating"),
        "{e}"
    );

    let e = stop_midway(&t, backup(&id, &format!("{folder}{id}_stopped.bak")));
    assert_eq!(e, Err(JobError::Canceled));
    intact();
    sql(&t, None, &format!("drop database {id}"));
    mssql_delete_files(&t, &folder, &id);
}

/// May create databases, but is no administrator.
#[test]
#[ignore = "needs a throwaway SQL Server; set DBLAZAR_THROWAWAY_MSSQL"]
fn mssql_restore_with_a_limited_login() {
    let admin = mssql();
    let (folder, id) = mssql_place(&admin);
    let file = format!("{folder}{id}.bak");
    let password = "Xk9-quartz-77";
    sql(
        &admin,
        None,
        &format!(
            "create login {id}_login with password = '{password}'; alter server role dbcreator add member {id}_login; create database {id}"
        ),
    );
    sql(&admin, Some(&id), "create table t(i int); insert t values (1)");
    assert!(run(&admin, backup(&id, &file)).is_ok());
    let mut limited = admin.clone();
    limited.password = Some(password.into());
    if let ProfileKind::MsSql(s) = &mut limited.profile.kind {
        s.auth = dblazar_db::MsSqlAuth::SqlLogin {
            user: format!("{id}_login"),
        };
    }

    let e = fails(&limited, restore(&file, &id, true));
    assert!(e.contains("no access"), "{e}");
    let r = run(&limited, restore(&file, &format!("{id}_new"), false));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.contains("ALTER AUTHORIZATION")),
        "{r:?}"
    );
    assert_eq!(sql(&admin, Some(&format!("{id}_new")), "select i from t"), ["1"]);

    // its own database, but somebody else's backup
    let own = format!("{id}_own");
    sql(&limited, None, &format!("create database {own}"));
    sql(&limited, Some(&own), "create table mine(i int)");
    let e = fails(&limited, restore(&file, &own, true));
    assert!(e.contains("another owner") && e.contains("Nothing was changed"), "{e}");
    assert_eq!(sql(&limited, Some(&own), "select count(*) from mine"), ["0"]);

    // its own database and backup: no difference to an administrator
    let own_file = format!("{folder}{id}_own.bak");
    assert!(run(&limited, backup(&own, &own_file)).is_ok());
    sql(&limited, Some(&own), "insert mine values (1)");
    let r = run(&limited, restore(&own_file, &own, true));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.ends_with("replacing the old one")),
        "{r:?}"
    );
    assert_eq!(sql(&limited, Some(&own), "select count(*) from mine"), ["0"]);

    let all = [
        format!("{id} MULTI_USER"),
        format!("{id}_new MULTI_USER"),
        format!("{own} MULTI_USER"),
    ];
    assert_eq!(mssql_databases(&admin, &id), all);
    sql(
        &admin,
        None,
        &format!("drop database {id}, {id}_new, {own}; drop login {id}_login"),
    );
    mssql_delete_files(&admin, &folder, &id);
}

#[test]
#[ignore = "needs a throwaway SQL Server; set DBLAZAR_THROWAWAY_MSSQL"]
fn mssql_replaces_a_database_that_does_not_open() {
    let t = mssql();
    let (folder, id) = mssql_place(&t);
    let file = format!("{folder}{id}.bak");
    sql(&t, None, &format!("create database {id}"));
    sql(&t, Some(&id), "create table t(i int); insert t values (1)");
    assert!(run(&t, backup(&id, &file)).is_ok());
    sql(
        &t,
        None,
        &format!("alter database {id} set offline with rollback immediate"),
    );
    let r = run(&t, restore(&file, &id, true));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.contains("was OFFLINE")),
        "{r:?}"
    );
    assert_eq!(sql(&t, Some(&id), "select i from t"), ["1"]);
    assert_eq!(mssql_databases(&t, &id), [format!("{id} MULTI_USER")]);
    sql(&t, None, &format!("drop database {id}"));
    mssql_delete_files(&t, &folder, &id);
}

// ------------------------------------------------------------------ PostgreSQL

fn pg(var: &str) -> ConnectTarget {
    let url = std::env::var(var).unwrap_or_else(|_| panic!("set {var}=postgres://user:password@host:port/database"));
    let (s, password) = PgSettings::from_url(&url).unwrap();
    let mut p = ConnectionProfile::new_postgres("t", &s.host.clone(), &s.user.clone());
    p.kind = ProfileKind::Postgres(s);
    target(p, password.as_deref())
}

fn pg_id() -> String {
    format!("dblz{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
}

fn pg_databases(t: &ConnectTarget, like: &str) -> Vec<String> {
    let q = format!("select datname || ' ' || datallowconn from pg_database where datname like '{like}%' order by 1");
    sql(t, None, &q)
}

#[test]
#[ignore = "needs a throwaway PostgreSQL; set DBLAZAR_LIVE_PG"]
fn pg_backup_and_restore() {
    let t = pg("DBLAZAR_LIVE_PG");
    let d = TempDir::new();
    let id = pg_id();
    let (db, file) = (format!("{id} It's=\"x\\"), d.file("my dump.dump"));
    let q = format!("\"{}\"", db.replace('"', "\"\""));
    sql(
        &t,
        None,
        &format!(
            "create role {id}_app; create database {q} owner {id}_app encoding 'LATIN1' lc_collate 'C' lc_ctype 'C' template template0"
        ),
    );
    sql(
        &t,
        None,
        &format!("revoke all on database {q} from public; grant connect on database {q} to {id}_app with grant option"),
    );
    sql(
        &t,
        None,
        &format!(
            "alter database {q} set search_path to \"My Schema\", public; alter database {q} set default_transaction_read_only to on; alter database {q} connection limit 7; alter role {id}_app in database {q} set work_mem to '77MB'"
        ),
    );
    let traits = format!(
        "select concat_ws('|', pg_get_userbyid(datdba), pg_encoding_to_char(encoding), datcollate, datacl, datconnlimit, \
         (select string_agg(coalesce(setrole::regrole::text, '') || array_to_string(setconfig, ';'), '/' order by setrole) \
          from pg_db_role_setting where setdatabase = d.oid)) from pg_database d where datname = '{}'",
        db.replace('\'', "''")
    );
    let before = sql(&t, None, &traits);
    assert!(
        before[0].contains("LATIN1|C|{") && before[0].contains("My Schema"),
        "{before:?}"
    );
    sql(
        &t,
        Some(&db),
        "set default_transaction_read_only to off; create schema \"My Schema\"; create table t(s text); insert into t values ('één'), ('two'); create view v as select * from t",
    );

    let r = run(&t, backup(&db, &file));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.starts_with("Backed up")),
        "{r:?}"
    );
    assert!(fails(&t, backup(&db, &file)).contains("already exists"));
    match run(&t, JobSpec::Inspect { file: file.clone() }) {
        Ok(JobOutput::Contents { database, text }) => {
            assert_eq!(database.as_ref(), Some(&db));
            assert!(text.contains(", 1 table,"), "{text}");
        }
        r => panic!("{r:?}"),
    }

    // replace it while somebody has a transaction open in it
    let tab = open(&t, Some(&db));
    query(&tab, "set default_transaction_read_only to off");
    query(&tab, "begin; delete from \"My Schema\".t");
    assert!(fails(&t, restore(&file, &db, false)).contains("already exists"));
    let r = run(&t, restore(&file, &db, true));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.ends_with("replacing the old one")),
        "{r:?}"
    );
    assert_eq!(sql(&t, Some(&db), "select s from v order by s"), ["two", "één"]);
    assert_eq!(
        sql(&t, None, &traits),
        before,
        "what the backup does not hold is carried over"
    );
    assert_eq!(pg_databases(&t, &id), [format!("{db} true")]);

    let copy = format!("{id}_copy");
    let r = run(&t, restore(&file, &copy, false));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(sql(&t, Some(&copy), "select count(*) from \"My Schema\".v"), ["2"]);
    sql(&t, None, &format!("drop database {q}; drop database {copy}"));

    // the roles are gone: an all-or-nothing error that says what to do
    sql(&t, None, &format!("create database {copy}"));
    sql(
        &t,
        Some(&copy),
        &format!("create table t(i int); alter table t owner to {id}_app; insert into t values (1)"),
    );
    let file2 = d.file("roles.dump");
    assert!(run(&t, backup(&copy, &file2)).is_ok());
    sql(&t, None, &format!("drop database {copy}; drop role {id}_app"));
    let e = fails(&t, restore(&file2, &copy, false));
    assert!(e.contains("does not exist") && e.contains("untick"), "{e}");
    assert_eq!(pg_databases(&t, &id), [""; 0]);
    let spec = JobSpec::Restore {
        file: file2,
        database: copy.clone(),
        replace: false,
        owners: false,
    };
    let r = run(&t, spec);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(sql(&t, Some(&copy), "select count(*) from t"), ["1"]);
    sql(&t, None, &format!("drop database {copy}"));
}

#[test]
#[ignore = "needs a throwaway PostgreSQL; set DBLAZAR_LIVE_PG"]
fn pg_failed_or_stopped_jobs_change_nothing() {
    let t = pg("DBLAZAR_LIVE_PG");
    let d = TempDir::new();
    let id = pg_id();
    sql(&t, None, &format!("create database {id}"));
    // random text, which does not compress away; the slow part of the restore is the index
    let fill = "create table a(i int); create table t as select md5(random()::text) s from generate_series(1, 1500000); create index on t(s); create index on t(reverse(s))";
    sql(&t, Some(&id), fill);
    let (file, bad) = (d.file("x.dump"), d.file("bad.dump"));
    assert!(matches!(stop_midway(&t, backup(&id, &file)), Err(JobError::Canceled)));
    assert_eq!(d.names(), [""; 0], "no half backup");
    let r = run(&t, backup(&id, &file));
    assert!(r.is_ok(), "{r:?}");
    sql(&t, Some(&id), "create table since_then(i int)");
    let intact = || {
        assert_eq!(sql(&t, Some(&id), "select count(*) from since_then"), ["0"]);
        assert_eq!(pg_databases(&t, &id), [format!("{id} true")]);
    };

    assert_eq!(stop_midway(&t, restore(&file, &id, true)), Err(JobError::Canceled));
    intact();
    damage(&file, &bad);
    fails(&t, restore(&bad, &id, true));
    intact();
    let half = std::fs::read(&file).unwrap();
    std::fs::write(&bad, &half[..half.len() / 2]).unwrap();
    fails(&t, restore(&bad, &id, true));
    intact();
    std::fs::write(
        &bad,
        format!("--\n-- PostgreSQL database dump\n--\n\n{}", "select 1;\n".repeat(99)),
    )
    .unwrap();
    assert!(fails(&t, restore(&bad, &id, true)).contains("psql"));
    assert!(fails(&t, restore(&file, "postgres", true)).contains("another name"));
    intact();
    sql(&t, None, &format!("drop database {id}"));
}

/// Hosted servers give nobody a superuser.
#[test]
#[ignore = "needs a throwaway PostgreSQL; set DBLAZAR_LIVE_PG"]
fn pg_replace_as_an_ordinary_role() {
    let admin = pg("DBLAZAR_LIVE_PG");
    let d = TempDir::new();
    let (id, file) = (pg_id(), d.file("x.dump"));
    sql(
        &admin,
        None,
        &format!("create role {id}_u login createdb password 'pw'"),
    );
    let mut t = admin.clone();
    t.password = Some("pw".into());
    if let ProfileKind::Postgres(s) = &mut t.profile.kind {
        s.user = format!("{id}_u");
        s.database = "postgres".into();
    }
    sql(&t, None, &format!("create database {id}"));
    sql(
        &t,
        None,
        &format!("alter database {id} set work_mem to '9MB'; revoke connect on database {id} from public"),
    );
    sql(&t, Some(&id), "create table t(i int); insert into t values (1), (2)");
    let r = run(&t, backup(&id, &file));
    assert!(r.is_ok(), "{r:?}");
    sql(&t, Some(&id), "delete from t");
    let r = run(&t, restore(&file, &id, true));
    assert!(
        matches!(&r, Ok(JobOutput::Finished(m)) if m.ends_with("replacing the old one")),
        "{r:?}"
    );
    assert_eq!(sql(&t, Some(&id), "select count(*) from t"), ["2"]);
    assert_eq!(sql(&t, Some(&id), "show work_mem"), ["9MB"]);
    // while an administrator, whom this role may not disconnect, is using it: put back as it was
    let tab = open(&admin, Some(&id));
    let e = fails(&t, restore(&file, &id, true));
    assert!(e.contains("being accessed by other users"), "{e}");
    assert_eq!(pg_databases(&admin, &id), [format!("{id} true")]);
    drop(tab);
    sql(&admin, None, &format!("drop database {id} with (force)"));
    sql(&admin, None, &format!("drop role {id}_u"));
}

/// The newer tool sets options the older server does not know.
#[test]
#[ignore = "needs two throwaway PostgreSQL servers; set DBLAZAR_LIVE_PG and DBLAZAR_LIVE_PG_NEWER"]
fn pg_restore_to_an_older_server() {
    let (old, new) = (pg("DBLAZAR_LIVE_PG"), pg("DBLAZAR_LIVE_PG_NEWER"));
    let d = TempDir::new();
    let (id, file) = (pg_id(), d.file("x.dump"));
    sql(&new, None, &format!("create database {id}"));
    sql(&new, Some(&id), "create table t(i int); insert into t values (5)");
    let r = run(&new, backup(&id, &file));
    assert!(r.is_ok(), "{r:?}");
    let r = run(&old, restore(&file, &id, false));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(sql(&old, Some(&id), "select i from t"), ["5"]);
    for t in [&old, &new] {
        sql(t, None, &format!("drop database {id}"));
    }
    assert!(Path::new(&file).exists());
}
