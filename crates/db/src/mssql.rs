//! SQL Server session worker (tiberius over tokio, one current-thread runtime per session).
//!
//! Scripts are split on `GO` lines (`GO n` repeats) and each batch is sent as a plain SQL
//! batch, exactly like SSMS — so `USE`, `#temp` tables and `SET` options persist for the
//! session. Rows stream in and are stored compactly; the row cap and the Stop button send a
//! TDS attention (`cancel_query`), which keeps the connection usable.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, FromSql, QueryItem, SqlBrowser};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use dblazar_core::Dialect;
use dblazar_core::result::{ColumnMeta, ResultSetBuilder};
use dblazar_core::schema::{ColumnInfo, RoutineInfo, RoutineKind, SchemaSnapshot, TableInfo, TableKind};

use crate::format::hex_preview;
use crate::profile::{Encrypt, MsSqlAuth, MsSqlSettings, ProfileKind, parse_server};
use crate::session::{
    CancelToken, ConnectTarget, Event, EventSink, Message, MessageKind, ProgressTicker, QueryOutcome, Request,
};

pub(crate) mod backup;

type Conn = Client<Compat<TcpStream>>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
/// A schema connection unused for longer than this is checked before it is trusted.
const IDLE_CHECK: Duration = Duration::from_secs(30);
const PING_TIMEOUT: Duration = Duration::from_secs(5);
const SCHEMA_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) fn run(target: ConnectTarget, rx: Receiver<Request>, sink: EventSink, cancel: Arc<CancelToken>) {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            sink.send(Event::ConnectFailed(format!(
                "could not start the network runtime: {e}"
            )));
            sink.send(Event::Closed);
            return;
        }
    };
    rt.block_on(serve(target, rx, sink, cancel));
}

async fn serve(target: ConnectTarget, rx: Receiver<Request>, sink: EventSink, cancel: Arc<CancelToken>) {
    let ProfileKind::MsSql(settings) = &target.profile.kind else {
        sink.send(Event::ConnectFailed("not a SQL Server profile".into()));
        sink.send(Event::Closed);
        return;
    };
    let password = target.password.clone();
    let mut database = target
        .database
        .clone()
        .or_else(|| (!settings.database.trim().is_empty()).then(|| settings.database.trim().to_string()));

    let mut client = match connect(settings, password.as_deref(), database.as_deref()).await {
        Ok(c) => c,
        Err(e) => {
            sink.send(Event::ConnectFailed(e));
            sink.send(Event::Closed);
            return;
        }
    };
    let (db, version) = session_info(&mut client).await;
    database = db.clone().or(database);
    sink.send(Event::Connected {
        database: db,
        server: version,
    });

    let mut broken = false;
    let mut last_used = Instant::now();
    while let Ok(req) = rx.recv() {
        let idle = last_used.elapsed() > IDLE_CHECK;
        if broken {
            match connect(settings, password.as_deref(), database.as_deref()).await {
                Ok(c) => {
                    client = c;
                    broken = false;
                }
                Err(e) => {
                    if let Request::Execute { id, .. } = req {
                        let text = format!("Reconnecting failed: {e}");
                        let outcome = QueryOutcome {
                            messages: vec![Message {
                                kind: MessageKind::Error,
                                text: text.clone(),
                            }],
                            error: Some(text),
                            ..Default::default()
                        };
                        sink.send(Event::QueryDone { id, outcome });
                    } else {
                        sink.send(Event::Error(format!("Reconnecting failed: {e}")));
                    }
                    continue;
                }
            }
        }
        match req {
            Request::Execute { id, sql, max_rows } => {
                let (mut outcome, lost) = execute(&mut client, id, &sql, max_rows, &cancel, &sink).await;
                if lost {
                    broken = true;
                    outcome.messages.push(Message {
                        kind: MessageKind::Info,
                        text: "The connection was reset; it reconnects on the next run (#temp tables and SET options are gone).".into(),
                    });
                } else if let Some(db) = current_db(&mut client).await {
                    database = Some(db.clone());
                    outcome.database = Some(db);
                }
                sink.send(Event::QueryDone { id, outcome });
            }
            Request::UseDatabase(name) => {
                let sql = format!("USE {}", quote_bracket(&name));
                let res = match client.simple_query(sql).await {
                    Ok(stream) => stream.into_results().await.map(|_| ()),
                    Err(e) => Err(e),
                };
                match res {
                    Ok(()) => {
                        let db = current_db(&mut client).await.unwrap_or(name);
                        database = Some(db.clone());
                        sink.send(Event::DatabaseChanged(db));
                    }
                    Err(e) => {
                        broken = is_connection_error(&e);
                        sink.send(Event::Error(server_message(&e)));
                    }
                }
            }
            Request::ListDatabases => match list_databases(&mut client).await {
                Ok(list) => sink.send(Event::Databases {
                    current: database.clone(),
                    list,
                    switchable: true,
                }),
                Err(e) => {
                    broken = is_connection_error(&e);
                    sink.send(Event::Error(server_message(&e)));
                }
            },
            Request::LoadSchema { database: db } => {
                let which = db
                    .clone()
                    .or_else(|| database.clone())
                    .unwrap_or_else(|| "master".into());
                // This connection sits unused between refreshes, so it may have died quietly
                // (server restart, laptop sleep, a firewall). It holds no session state:
                // replace it and go on.
                let mut result = if idle && !ping(&mut client).await {
                    Err(SchemaError::Lost("no answer".into()))
                } else {
                    timed_schema(&mut client, &which).await
                };
                if matches!(result, Err(SchemaError::Lost(_))) {
                    result = match connect(settings, password.as_deref(), database.as_deref()).await {
                        Ok(c) => {
                            client = c;
                            timed_schema(&mut client, &which).await
                        }
                        Err(e) => Err(SchemaError::Lost(format!("reconnecting failed: {e}"))),
                    };
                }
                broken = matches!(result, Err(SchemaError::Lost(_)));
                match result {
                    Ok(snapshot) => sink.send(Event::Schema {
                        database: Some(which),
                        snapshot,
                    }),
                    Err(SchemaError::Lost(e) | SchemaError::Refused(e)) => {
                        sink.send(Event::Error(format!("Loading schema of {which} failed: {e}")));
                    }
                }
            }
        }
        last_used = Instant::now();
    }
    let _ = client.close().await;
    sink.send(Event::Closed);
}

enum SchemaError {
    /// The connection is unusable.
    Lost(String),
    /// The server answered with an error.
    Refused(String),
}

/// Does the server still answer?
async fn ping(client: &mut Conn) -> bool {
    matches!(
        tokio::time::timeout(PING_TIMEOUT, current_db(client)).await,
        Ok(Some(_))
    )
}

async fn timed_schema(client: &mut Conn, database: &str) -> Result<SchemaSnapshot, SchemaError> {
    match tokio::time::timeout(SCHEMA_TIMEOUT, load_schema(client, database)).await {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) if is_connection_error(&e) => Err(SchemaError::Lost(server_message(&e))),
        Ok(Err(e)) => Err(SchemaError::Refused(server_message(&e))),
        Err(_) => Err(SchemaError::Lost(format!(
            "no answer after {}s",
            SCHEMA_TIMEOUT.as_secs()
        ))),
    }
}

pub(crate) fn quote_bracket(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

fn build_config(s: &MsSqlSettings, password: Option<&str>, database: Option<&str>) -> Config {
    let addr = parse_server(&s.server, s.port);
    let mut config = Config::new();
    config.host(&addr.host);
    if let Some(p) = addr.port {
        config.port(p);
    }
    if let Some(i) = &addr.instance {
        config.instance_name(i);
    }
    if let Some(db) = database.filter(|d| !d.trim().is_empty()) {
        config.database(db);
    }
    config.application_name("dblazar");
    config.encryption(match s.encrypt {
        Encrypt::LoginOnly => EncryptionLevel::Off,
        Encrypt::Off => EncryptionLevel::NotSupported,
        Encrypt::On => EncryptionLevel::On,
        Encrypt::Required => EncryptionLevel::Required,
        Encrypt::Strict => EncryptionLevel::Strict,
    });
    if s.trust_cert {
        config.trust_cert();
    }
    // An IDE must not kill long queries; the user has a Stop button.
    config.command_timeout(None);
    match &s.auth {
        MsSqlAuth::SqlLogin { user } => config.authentication(AuthMethod::sql_server(user, password.unwrap_or(""))),
        MsSqlAuth::Windows => {
            #[cfg(windows)]
            config.authentication(AuthMethod::Integrated);
        }
    }
    config
}

async fn connect(s: &MsSqlSettings, password: Option<&str>, database: Option<&str>) -> Result<Conn, String> {
    if cfg!(not(windows)) && s.auth == MsSqlAuth::Windows {
        return Err("Windows authentication works only in DBlazar for Windows. Use a SQL Server login.".into());
    }
    let config = build_config(s, password, database);
    let fut = async {
        let tcp = TcpStream::connect_named(&config)
            .await
            .map_err(|e| describe_connect_error(&e, s))?;
        let _ = tcp.set_nodelay(true);
        Client::connect(config.clone(), tcp.compat_write())
            .await
            .map_err(|e| describe_connect_error(&e, s))
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, fut).await {
        Ok(r) => r,
        Err(_) => Err(format!(
            "Timed out after {}s connecting to {}",
            CONNECT_TIMEOUT.as_secs(),
            s.server
        )),
    }
}

fn describe_connect_error(e: &tiberius::error::Error, s: &MsSqlSettings) -> String {
    let base = server_message(e);
    let addr = parse_server(&s.server, s.port);
    let hint = if addr.instance.is_some() && base.to_lowercase().contains("browser") {
        "\nThe SQL Server Browser service resolves instance names; start it, or give the instance's TCP port instead."
    } else if base.contains("10061") || base.to_lowercase().contains("refused") {
        "\nNothing is listening there. Is TCP/IP enabled for the instance, and is the port right?"
    } else if base.contains("10054") || base.to_lowercase().contains("reset") {
        "\nThe server closed the connection. If this is the admin (DAC) port it allows only one connection."
    } else if is_tls_version_mismatch(&base) && s.encrypt != Encrypt::Off {
        "\nThe server only offers TLS versions this PC has turned off (SQL Server 2008 R2 and older speak \
         only TLS 1.0). Set Encryption to \"Off (old servers)\" in the connection settings; the login, \
         password included, then crosses the network unencrypted, so do it only on a trusted network or VPN."
    } else {
        ""
    };
    format!("{base}{hint}")
}

/// No TLS version/cipher both sides accept: Schannel's SEC_E_ALGORITHM_MISMATCH (0x80090331),
/// or OpenSSL's "unsupported protocol" (Linux).
fn is_tls_version_mismatch(message: &str) -> bool {
    let lower = message.to_lowercase();
    message.contains("-2146893007")
        || lower.contains("do not possess a common algorithm")
        || lower.contains("unsupported protocol")
}

fn server_message(e: &tiberius::error::Error) -> String {
    match e {
        tiberius::error::Error::Server(t) => {
            if t.line() > 0 {
                format!(
                    "Msg {}, Level {}, Line {}: {}",
                    t.code(),
                    t.class(),
                    t.line(),
                    t.message()
                )
            } else {
                format!("Msg {}, Level {}: {}", t.code(), t.class(), t.message())
            }
        }
        other => other.to_string(),
    }
}

fn is_connection_error(e: &tiberius::error::Error) -> bool {
    !matches!(e, tiberius::error::Error::Server(_))
}

async fn session_info(client: &mut Conn) -> (Option<String>, String) {
    let q = "SELECT DB_NAME(), CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), CAST(SERVERPROPERTY('Edition') AS nvarchar(128)), @@SERVERNAME";
    match client.simple_query(q).await {
        Ok(s) => match s.into_row().await {
            Ok(Some(row)) => {
                let db: Option<&str> = row.get(0);
                let ver: Option<&str> = row.get(1);
                let ed: Option<&str> = row.get(2);
                let name: Option<&str> = row.get(3);
                (
                    db.map(str::to_string),
                    format!(
                        "{} · SQL Server {} {}",
                        name.unwrap_or("?"),
                        ver.unwrap_or("?"),
                        ed.unwrap_or("")
                    )
                    .trim()
                    .to_string(),
                )
            }
            _ => (None, "SQL Server".into()),
        },
        Err(_) => (None, "SQL Server".into()),
    }
}

async fn current_db(client: &mut Conn) -> Option<String> {
    let row = client
        .simple_query("SELECT DB_NAME()")
        .await
        .ok()?
        .into_row()
        .await
        .ok()??;
    row.get::<&str, _>(0).map(str::to_string)
}

fn type_info(t: ColumnType) -> (&'static str, bool) {
    match t {
        ColumnType::Null => ("", false),
        ColumnType::Bit | ColumnType::Bitn => ("bit", true),
        ColumnType::Int1 => ("tinyint", true),
        ColumnType::Int2 => ("smallint", true),
        ColumnType::Int4 => ("int", true),
        ColumnType::Int8 => ("bigint", true),
        ColumnType::Intn => ("int", true),
        ColumnType::Float4 => ("real", true),
        ColumnType::Float8 | ColumnType::Floatn => ("float", true),
        ColumnType::Money => ("money", true),
        ColumnType::Money4 => ("smallmoney", true),
        ColumnType::Decimaln => ("decimal", true),
        ColumnType::Numericn => ("numeric", true),
        ColumnType::Datetime | ColumnType::Datetimen => ("datetime", false),
        ColumnType::Datetime4 => ("smalldatetime", false),
        ColumnType::Daten => ("date", false),
        ColumnType::Timen => ("time", false),
        ColumnType::Datetime2 => ("datetime2", false),
        ColumnType::DatetimeOffsetn => ("datetimeoffset", false),
        ColumnType::Guid => ("uniqueidentifier", false),
        ColumnType::BigVarChar => ("varchar", false),
        ColumnType::BigChar => ("char", false),
        ColumnType::NVarchar => ("nvarchar", false),
        ColumnType::NChar => ("nchar", false),
        ColumnType::BigVarBin => ("varbinary", false),
        ColumnType::BigBinary => ("binary", false),
        ColumnType::Xml => ("xml", false),
        ColumnType::Text => ("text", false),
        ColumnType::NText => ("ntext", false),
        ColumnType::Image => ("image", false),
        ColumnType::Udt => ("udt", false),
        ColumnType::SSVariant => ("sql_variant", false),
    }
}

fn opt<T: std::fmt::Display>(b: &mut ResultSetBuilder, v: Option<T>) -> Result<(), dblazar_core::result::ArenaFull> {
    match v {
        Some(v) => b.push_display(v),
        None => b.push_null(),
    }
}

/// Append one value in SSMS-like text form. Returns false when the arena is full.
fn push_value(b: &mut ResultSetBuilder, v: &ColumnData<'static>) -> bool {
    use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
    let r = match v {
        ColumnData::U8(x) => opt(b, *x),
        ColumnData::I16(x) => opt(b, *x),
        ColumnData::I32(x) => opt(b, *x),
        ColumnData::I64(x) => opt(b, *x),
        ColumnData::F32(x) => opt(b, *x),
        ColumnData::F64(x) => opt(b, *x),
        ColumnData::Bit(x) => opt(b, x.map(|x| if x { "1" } else { "0" })),
        ColumnData::String(x) => opt(b, x.as_deref()),
        ColumnData::Guid(x) => opt(b, x.map(|g| g.to_string().to_uppercase())),
        ColumnData::Binary(x) => opt(b, x.as_deref().map(hex_preview)),
        ColumnData::Numeric(x) => opt(b, *x),
        ColumnData::Xml(x) => opt(b, x.as_deref()),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) => match NaiveDateTime::from_sql(v) {
            Ok(Some(dt)) => b.push_display(dt.format("%Y-%m-%d %H:%M:%S%.3f")),
            _ => b.push_null(),
        },
        ColumnData::DateTime2(_) => match NaiveDateTime::from_sql(v) {
            Ok(Some(dt)) => b.push_str(&format!(
                "{}.{:07}",
                dt.format("%Y-%m-%d %H:%M:%S"),
                dt.nanosecond() / 100
            )),
            _ => b.push_null(),
        },
        ColumnData::Date(_) => match NaiveDate::from_sql(v) {
            Ok(Some(d)) => b.push_display(d.format("%Y-%m-%d")),
            _ => b.push_null(),
        },
        ColumnData::Time(_) => match NaiveTime::from_sql(v) {
            Ok(Some(t)) => b.push_str(&format!("{}.{:07}", t.format("%H:%M:%S"), t.nanosecond() / 100)),
            _ => b.push_null(),
        },
        ColumnData::DateTimeOffset(_) => match DateTime::<FixedOffset>::from_sql(v) {
            Ok(Some(dt)) => b.push_str(&format!(
                "{}.{:07} {}",
                dt.format("%Y-%m-%d %H:%M:%S"),
                dt.nanosecond() / 100,
                dt.format("%:z")
            )),
            _ => b.push_null(),
        },
    };
    r.is_ok()
}

enum BatchEnd {
    Done,
    /// Canceled or row cap reached: stop the whole script.
    Stop,
    /// The connection is unusable.
    Lost,
}

struct RunState<'a> {
    id: u64,
    budget: usize,
    out: QueryOutcome,
    cancel: &'a CancelToken,
    sink: &'a EventSink,
    ticker: ProgressTicker,
    total_rows: usize,
}

async fn execute(
    client: &mut Conn,
    id: u64,
    sql: &str,
    max_rows: usize,
    cancel: &CancelToken,
    sink: &EventSink,
) -> (QueryOutcome, bool) {
    let started = Instant::now();
    let mut st = RunState {
        id,
        budget: max_rows,
        out: QueryOutcome::default(),
        cancel,
        sink,
        ticker: ProgressTicker::new(),
        total_rows: 0,
    };
    let mut lost = false;
    'script: for (range, repeat) in dblazar_core::split::batches(sql, Dialect::MsSql) {
        let Some(text) = sql.get(range) else { continue };
        for _ in 0..repeat {
            if cancel.is_canceled(id) {
                st.out.canceled = true;
                break 'script;
            }
            match run_batch(client, text, &mut st).await {
                BatchEnd::Done => {}
                BatchEnd::Stop => break 'script,
                BatchEnd::Lost => {
                    lost = true;
                    break 'script;
                }
            }
        }
    }
    st.out.elapsed = started.elapsed();
    (st.out, lost)
}

fn record_error(out: &mut QueryOutcome, text: String) {
    if out.error.is_none() {
        out.error = Some(text.clone());
    }
    out.messages.push(Message {
        kind: MessageKind::Error,
        text,
    });
}

async fn run_batch(client: &mut Conn, text: &str, st: &mut RunState<'_>) -> BatchEnd {
    let mut stream = match client.simple_query_unforwarded(text).await {
        Ok(s) => s,
        Err(e) => {
            record_error(&mut st.out, server_message(&e));
            return if is_connection_error(&e) {
                BatchEnd::Lost
            } else {
                BatchEnd::Done
            };
        }
    };
    let mut builder: Option<ResultSetBuilder> = None;
    // A DONE count right after a result set is that SELECT's row count, not DML.
    let mut count_belongs_to_select = false;
    let mut stop: Option<bool> = None; // Some(true) = canceled, Some(false) = row cap
    let mut seen_server_errors = 0usize;
    loop {
        let item = tokio::select! {
            biased;
            () = st.cancel.canceled(st.id) => { stop = Some(true); break; }
            item = stream.try_next() => item,
        };
        match item {
            Ok(Some(QueryItem::Metadata(meta))) => {
                if let Some(b) = builder.take() {
                    st.out.result_sets.push(b.finish(false));
                }
                let cols = meta
                    .columns()
                    .iter()
                    .map(|c| {
                        let (ty, numeric) = type_info(c.column_type());
                        ColumnMeta {
                            name: c.name().to_string(),
                            type_name: ty.into(),
                            numeric,
                        }
                    })
                    .collect();
                builder = Some(ResultSetBuilder::new(cols));
                count_belongs_to_select = true;
            }
            Ok(Some(QueryItem::Row(row))) => {
                let Some(b) = builder.as_mut() else { continue };
                if st.budget == 0 {
                    stop = Some(false);
                    break;
                }
                let mut ok = true;
                for v in row.into_iter() {
                    if !push_value(b, &v) {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    stop = Some(false);
                    break;
                }
                st.budget -= 1;
                st.total_rows += 1;
                if st.ticker.due() {
                    st.sink.send(Event::Progress {
                        id: st.id,
                        rows: st.total_rows,
                    });
                }
            }
            Ok(Some(QueryItem::RowsAffected(n))) => {
                if count_belongs_to_select {
                    count_belongs_to_select = false;
                } else {
                    *st.out.rows_affected.get_or_insert(0) += n;
                    st.out.messages.push(Message {
                        kind: MessageKind::RowsAffected,
                        text: format!("({n} row{} affected)", if n == 1 { "" } else { "s" }),
                    });
                }
            }
            Ok(Some(QueryItem::Message(m))) => {
                if m.is_error {
                    seen_server_errors += 1;
                    let text = if m.line > 0 {
                        format!("Msg {}, Level {}, Line {}\n{}", m.number, m.class, m.line, m.message)
                    } else {
                        format!("Msg {}, Level {}\n{}", m.number, m.class, m.message)
                    };
                    record_error(&mut st.out, text);
                } else {
                    st.out.messages.push(Message {
                        kind: MessageKind::Info,
                        text: m.message,
                    });
                }
            }
            Ok(None) => break,
            Err(e) => {
                // The stream ends with the first server error once drained; it was
                // already reported as a message. Anything else means the link broke.
                if let tiberius::error::Error::Server(_) = &e {
                    if seen_server_errors == 0 {
                        record_error(&mut st.out, server_message(&e));
                    }
                    break;
                }
                if let Some(b) = builder.take() {
                    st.out.result_sets.push(b.finish(false));
                }
                record_error(&mut st.out, server_message(&e));
                return BatchEnd::Lost;
            }
        }
    }
    let capped = stop == Some(false);
    if let Some(b) = builder.take() {
        st.out.result_sets.push(b.finish(capped));
    }
    drop(stream);
    let Some(canceled) = stop else { return BatchEnd::Done };
    if canceled {
        st.out.canceled = true;
    } else {
        st.out.truncated = true;
    }
    // Tell the server to stop and drain its acknowledgement so the session stays usable.
    match tokio::time::timeout(CANCEL_TIMEOUT, client.cancel_query()).await {
        Ok(Ok(())) => BatchEnd::Stop,
        Ok(Err(e)) => {
            log::warn!("cancel_query failed: {e}");
            st.out.messages.push(Message {
                kind: MessageKind::Info,
                text: format!("Stop: {e}"),
            });
            BatchEnd::Lost
        }
        Err(_) => {
            log::warn!("cancel_query timed out");
            BatchEnd::Lost
        }
    }
}

/// Databases this login can open, system ones last.
const DATABASES: &str = "SELECT name FROM sys.databases WHERE state_desc = 'ONLINE' AND HAS_DBACCESS(name) = 1 \
                         ORDER BY CASE WHEN database_id <= 4 THEN 1 ELSE 0 END, name";

async fn list_databases(client: &mut Conn) -> Result<Vec<String>, tiberius::error::Error> {
    let rows = client.simple_query(DATABASES).await?.into_first_result().await?;
    Ok(rows
        .iter()
        .filter_map(|r| r.get::<&str, _>(0).map(str::to_string))
        .collect())
}

fn format_type(dt: &str, len: Option<i32>, precision: Option<u8>, scale: Option<i32>) -> String {
    match (dt, len) {
        (_, Some(-1)) => format!("{dt}(max)"),
        ("char" | "varchar" | "nchar" | "nvarchar" | "binary" | "varbinary", Some(l)) => format!("{dt}({l})"),
        ("decimal" | "numeric", _) => match (precision, scale) {
            (Some(p), Some(s)) => format!("{dt}({p},{s})"),
            _ => dt.to_string(),
        },
        _ => dt.to_string(),
    }
}

/// Tables, views, columns (with primary keys) and routines of `database`, read through
/// `[db].INFORMATION_SCHEMA` so the session does not have to switch databases.
async fn load_schema(client: &mut Conn, database: &str) -> Result<SchemaSnapshot, tiberius::error::Error> {
    let db = quote_bracket(database);
    let q = format!(
        "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM {db}.INFORMATION_SCHEMA.TABLES ORDER BY TABLE_SCHEMA, TABLE_NAME;
         SELECT c.TABLE_SCHEMA, c.TABLE_NAME, c.COLUMN_NAME, c.DATA_TYPE, c.IS_NULLABLE,
                c.CHARACTER_MAXIMUM_LENGTH, c.NUMERIC_PRECISION, c.NUMERIC_SCALE,
                CASE WHEN pk.COLUMN_NAME IS NULL THEN 0 ELSE 1 END
         FROM {db}.INFORMATION_SCHEMA.COLUMNS c
         LEFT JOIN (
           SELECT ku.TABLE_SCHEMA, ku.TABLE_NAME, ku.COLUMN_NAME
           FROM {db}.INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc
           JOIN {db}.INFORMATION_SCHEMA.KEY_COLUMN_USAGE ku
             ON tc.CONSTRAINT_NAME = ku.CONSTRAINT_NAME AND tc.TABLE_SCHEMA = ku.TABLE_SCHEMA
           WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY'
         ) pk ON pk.TABLE_SCHEMA = c.TABLE_SCHEMA AND pk.TABLE_NAME = c.TABLE_NAME AND pk.COLUMN_NAME = c.COLUMN_NAME
         ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION;
         SELECT ROUTINE_SCHEMA, ROUTINE_NAME, ROUTINE_TYPE FROM {db}.INFORMATION_SCHEMA.ROUTINES ORDER BY ROUTINE_SCHEMA, ROUTINE_NAME;
         {DATABASES};"
    );
    let sets = client.simple_query(q).await?.into_results().await?;
    let get = |i: usize| sets.get(i).map(Vec::as_slice).unwrap_or(&[]);

    let mut tables: Vec<TableInfo> = Vec::new();
    let mut by_key = std::collections::HashMap::<(String, String), usize>::new();
    for r in get(0) {
        let schema = r.get::<&str, _>(0).unwrap_or("").to_string();
        let name = r.get::<&str, _>(1).unwrap_or("").to_string();
        let kind = if r.get::<&str, _>(2) == Some("VIEW") {
            TableKind::View
        } else {
            TableKind::Table
        };
        by_key.insert((schema.clone(), name.clone()), tables.len());
        tables.push(TableInfo {
            schema: Some(schema),
            name,
            kind,
            columns: Vec::new(),
        });
    }
    for r in get(1) {
        let key = (
            r.get::<&str, _>(0).unwrap_or("").to_string(),
            r.get::<&str, _>(1).unwrap_or("").to_string(),
        );
        let Some(&i) = by_key.get(&key) else { continue };
        let dt = r.get::<&str, _>(3).unwrap_or("");
        let len = r.get::<i32, _>(5);
        let precision = r.get::<u8, _>(6);
        let scale = r.get::<i32, _>(7);
        if let Some(t) = tables.get_mut(i) {
            t.columns.push(ColumnInfo {
                name: r.get::<&str, _>(2).unwrap_or("").to_string(),
                data_type: format_type(dt, len, precision, scale),
                nullable: r.get::<&str, _>(4) == Some("YES"),
                pk: r.get::<i32, _>(8) == Some(1),
            });
        }
    }
    let routines = get(2)
        .iter()
        .map(|r| RoutineInfo {
            schema: r.get::<&str, _>(0).map(str::to_string),
            name: r.get::<&str, _>(1).unwrap_or("").to_string(),
            kind: if r.get::<&str, _>(2) == Some("FUNCTION") {
                RoutineKind::Function
            } else {
                RoutineKind::Procedure
            },
        })
        .collect();
    let databases = get(3)
        .iter()
        .filter_map(|r| r.get::<&str, _>(0).map(str::to_string))
        .collect();
    Ok(SchemaSnapshot {
        tables,
        routines,
        databases,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_display() {
        assert_eq!(format_type("nvarchar", Some(50), None, None), "nvarchar(50)");
        assert_eq!(format_type("varbinary", Some(-1), None, None), "varbinary(max)");
        assert_eq!(format_type("decimal", None, Some(18), Some(2)), "decimal(18,2)");
        assert_eq!(format_type("int", None, Some(10), Some(0)), "int");
        assert_eq!(quote_bracket("a]b"), "[a]]b]");
    }

    #[test]
    fn tls_mismatch_suggests_encryption_off() {
        // The exact error Windows 11 gives against SQL Server 2008 R2 RTM (TLS 1.0 only).
        let err = tiberius::error::Error::Tls(
            "The client and server cannot communicate, because they do not possess a common algorithm. \
             (os error -2146893007)"
                .into(),
        );
        let mut s = MsSqlSettings {
            server: "host\\sqlexpress".into(),
            port: None,
            auth: MsSqlAuth::SqlLogin { user: "sa".into() },
            database: String::new(),
            encrypt: Encrypt::LoginOnly,
            trust_cert: false,
        };
        assert!(describe_connect_error(&err, &s).contains("Off (old servers)"));
        // What OpenSSL says about the same server.
        let openssl = tiberius::error::Error::Tls(
            "error:0A000102:SSL routines:ssl_choose_client_version:unsupported protocol".into(),
        );
        assert!(describe_connect_error(&openssl, &s).contains("Off (old servers)"));
        s.encrypt = Encrypt::Off;
        assert!(!describe_connect_error(&err, &s).contains("Off (old servers)"));
    }
}
