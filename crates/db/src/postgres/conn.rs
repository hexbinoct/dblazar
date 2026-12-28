//! One PostgreSQL connection over the simple query protocol (`postgres-protocol` encodes and
//! decodes the messages). DBlazar talks to the wire itself because it needs what
//! `tokio-postgres` hides for plain scripts: column types, command tags, and notices in order.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use bytes::BytesMut;
use fallible_iterator::FallibleIterator as _;
use postgres_protocol::authentication::md5_hash;
use postgres_protocol::authentication::sasl::{ChannelBinding, SCRAM_SHA_256, ScramSha256};
use postgres_protocol::message::backend::{ErrorFields, Message};
use postgres_protocol::message::frontend;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::profile::{PgSettings, PgSsl};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
const READ_CHUNK: usize = 64 * 1024;

/// An ErrorResponse or NoticeResponse.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ServerMessage {
    pub severity: String,
    /// SQLSTATE, e.g. `42P01`.
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub context: Option<String>,
    /// 1-based character position in the query text.
    pub position: Option<usize>,
}

impl ServerMessage {
    pub(super) fn read(mut fields: ErrorFields<'_>) -> ServerMessage {
        let mut m = ServerMessage::default();
        while let Ok(Some(f)) = fields.next() {
            let v = String::from_utf8_lossy(f.value_bytes()).into_owned();
            match f.type_() {
                b'S' if m.severity.is_empty() => m.severity = v,
                b'V' => m.severity = v, // never translated
                b'C' => m.code = v,
                b'M' => m.message = v,
                b'D' => m.detail = Some(v),
                b'H' => m.hint = Some(v),
                b'W' => m.context = Some(v),
                b'P' => m.position = v.parse().ok(),
                _ => {}
            }
        }
        m
    }

    /// `ERROR: relation "x" does not exist (42P01)` plus detail/hint/context lines.
    pub(super) fn text(&self, line: Option<usize>) -> String {
        let mut s = format!("{}: {}", self.severity, self.message);
        match line {
            Some(l) => s.push_str(&format!(" (line {l}, SQLSTATE {})", self.code)),
            None => s.push_str(&format!(" (SQLSTATE {})", self.code)),
        }
        for (label, v) in [
            ("DETAIL", &self.detail),
            ("HINT", &self.hint),
            ("CONTEXT", &self.context),
        ] {
            if let Some(v) = v {
                s.push_str(&format!("\n{label}: {v}"));
            }
        }
        s
    }
}

#[derive(Clone, Debug)]
pub(super) enum PgError {
    Server(Box<ServerMessage>),
    /// The network, TLS or protocol failed; the connection is unusable.
    Link(String),
}

impl PgError {
    /// Is the connection gone? (FATAL errors such as an administrator's shutdown end it too.)
    pub(super) fn is_lost(&self) -> bool {
        match self {
            PgError::Server(m) => matches!(m.severity.as_str(), "FATAL" | "PANIC"),
            PgError::Link(_) => true,
        }
    }
}

impl std::fmt::Display for PgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PgError::Server(m) => f.write_str(&m.text(None)),
            PgError::Link(e) => f.write_str(e),
        }
    }
}

impl From<std::io::Error> for PgError {
    fn from(e: std::io::Error) -> Self {
        PgError::Link(e.to_string())
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Io for T {}

/// Transaction state as of the last ReadyForQuery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TxStatus {
    Idle,
    InTransaction,
    /// A statement failed inside a transaction: only ROLLBACK works now.
    Aborted,
}

pub(super) struct Conn {
    io: Box<dyn Io>,
    buf: BytesMut,
    addr: SocketAddr,
    host: String,
    ssl: PgSsl,
    /// Process id and secret for cancel requests.
    key: Option<(i32, i32)>,
    pub(super) tx: TxStatus,
    pub(super) database: String,
    pub(super) server_version: String,
    pub(super) last_used: Instant,
}

/// Connect and log in. An empty `database` means the one named after the user, falling back
/// to `postgres`.
pub(super) async fn connect(s: &PgSettings, password: Option<&str>, database: Option<&str>) -> Result<Conn, String> {
    let database = database.map(str::trim).filter(|d| !d.is_empty());
    let fut = async {
        match Conn::open(s, password, database.unwrap_or(s.user.trim())).await {
            Err(PgError::Server(m)) if m.code == "3D000" && database.is_none() => {
                Conn::open(s, password, "postgres").await
            }
            r => r,
        }
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, fut).await {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(_) => Err(format!(
            "Timed out after {}s connecting to {}:{}",
            CONNECT_TIMEOUT.as_secs(),
            s.host,
            s.port()
        )),
    }
}

/// `localhost` often resolves to `::1` first, where a Docker port mapping may not listen, and
/// Windows takes about two seconds to report a refused connection. So try IPv4 first there.
async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, PgError> {
    let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| PgError::Link(format!("Could not find the server {host}: {e}")))?
        .collect();
    if host.eq_ignore_ascii_case("localhost") {
        addrs.sort_by_key(|a| !a.is_ipv4());
    }
    Ok(addrs)
}

async fn open_tcp(host: &str, port: u16) -> Result<(TcpStream, SocketAddr), PgError> {
    let mut last = None;
    for addr in resolve(host, port).await? {
        match TcpStream::connect(addr).await {
            Ok(tcp) => return Ok((tcp, addr)),
            Err(e) => last = Some(e),
        }
    }
    Err(PgError::Link(match last {
        Some(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            format!("Nothing is listening at {host}:{port}. Is PostgreSQL running there, and is the port right?")
        }
        Some(e) => format!("Could not connect to {host}:{port}: {e}"),
        None => format!("{host} has no address"),
    }))
}

/// Negotiate TLS on a fresh socket as `ssl` asks.
async fn secure(mut tcp: TcpStream, host: &str, ssl: PgSsl) -> Result<Box<dyn Io>, PgError> {
    let _ = tcp.set_nodelay(true);
    if ssl == PgSsl::Disable {
        return Ok(Box::new(tcp));
    }
    let mut out = BytesMut::new();
    frontend::ssl_request(&mut out);
    tcp.write_all(&out).await?;
    // Exactly one byte: anything after it must come through TLS.
    if tcp.read_u8().await? != b'S' {
        return if ssl == PgSsl::Prefer {
            Ok(Box::new(tcp))
        } else {
            Err(PgError::Link(
                "The server does not support SSL. Set SSL to \"If supported\" or \"Off\" to connect without encryption."
                    .into(),
            ))
        };
    }
    let verify = ssl == PgSsl::VerifyFull;
    let tls = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(!verify)
        .danger_accept_invalid_hostnames(!verify)
        .build()
        .map_err(|e| PgError::Link(format!("SSL: {e}")))?;
    let stream = tokio_native_tls::TlsConnector::from(tls)
        .connect(host, tcp)
        .await
        .map_err(|e| PgError::Link(format!("SSL handshake with {host} failed: {e}")))?;
    Ok(Box::new(stream))
}

impl Conn {
    async fn open(s: &PgSettings, password: Option<&str>, database: &str) -> Result<Conn, PgError> {
        let host = s.host.trim();
        let user = s.user.trim();
        let (tcp, addr) = open_tcp(host, s.port()).await?;
        let mut c = Conn {
            io: secure(tcp, host, s.ssl).await?,
            buf: BytesMut::with_capacity(READ_CHUNK),
            addr,
            host: host.to_string(),
            ssl: s.ssl,
            key: None,
            tx: TxStatus::Idle,
            database: database.to_string(),
            server_version: String::new(),
            last_used: Instant::now(),
        };
        let mut out = BytesMut::new();
        let params = [
            ("user", user),
            ("database", database),
            ("application_name", "dblazar"),
            ("client_encoding", "UTF8"),
        ];
        frontend::startup_message(params, &mut out)?;
        c.write(&out).await?;
        c.log_in(user, password.unwrap_or("")).await?;
        Ok(c)
    }

    async fn log_in(&mut self, user: &str, password: &str) -> Result<(), PgError> {
        let mut scram: Option<ScramSha256> = None;
        loop {
            let mut out = BytesMut::new();
            match self.recv().await? {
                Message::AuthenticationOk => {}
                Message::AuthenticationCleartextPassword => frontend::password_message(password.as_bytes(), &mut out)?,
                Message::AuthenticationMd5Password(m) => {
                    let hash = md5_hash(user.as_bytes(), password.as_bytes(), m.salt());
                    frontend::password_message(hash.as_bytes(), &mut out)?;
                }
                Message::AuthenticationSasl(m) => {
                    if !m.mechanisms().any(|x| Ok(x == SCRAM_SHA_256))? {
                        return Err(PgError::Link(
                            "The server asks for a login method DBlazar does not support".into(),
                        ));
                    }
                    let s = ScramSha256::new(password.as_bytes(), ChannelBinding::unsupported());
                    frontend::sasl_initial_response(SCRAM_SHA_256, s.message(), &mut out)?;
                    scram = Some(s);
                }
                Message::AuthenticationSaslContinue(m) => {
                    if let Some(s) = scram.as_mut() {
                        s.update(m.data())?;
                        frontend::sasl_response(s.message(), &mut out)?;
                    }
                }
                Message::AuthenticationSaslFinal(m) => {
                    if let Some(s) = scram.as_mut() {
                        s.finish(m.data())?;
                    }
                }
                Message::AuthenticationGss
                | Message::AuthenticationSspi
                | Message::AuthenticationKerberosV5
                | Message::AuthenticationScmCredential => {
                    return Err(PgError::Link(
                        "The server asks for Kerberos/SSPI login, which DBlazar does not support; use a password login"
                            .into(),
                    ));
                }
                Message::BackendKeyData(k) => self.key = Some((k.process_id(), k.secret_key())),
                Message::ErrorResponse(e) => return Err(PgError::Server(Box::new(ServerMessage::read(e.fields())))),
                Message::ReadyForQuery(_) => return Ok(()),
                _ => {}
            }
            if !out.is_empty() {
                self.write(&out).await?;
            }
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), PgError> {
        self.io.write_all(bytes).await?;
        self.io.flush().await?;
        Ok(())
    }

    /// The next message. Safe to drop while waiting (`select!`): bytes already read stay in
    /// the buffer.
    pub(super) async fn recv(&mut self) -> Result<Message, PgError> {
        loop {
            if let Some(m) = Message::parse(&mut self.buf)? {
                match &m {
                    Message::ReadyForQuery(r) => {
                        self.last_used = Instant::now();
                        self.tx = match r.status() {
                            b'T' => TxStatus::InTransaction,
                            b'E' => TxStatus::Aborted,
                            _ => TxStatus::Idle,
                        };
                    }
                    Message::ParameterStatus(p) if p.name().is_ok_and(|n| n == "server_version") => {
                        self.server_version = p.value().unwrap_or("").to_string();
                    }
                    _ => {}
                }
                return Ok(m);
            }
            self.buf.reserve(READ_CHUNK);
            if self.io.read_buf(&mut self.buf).await? == 0 {
                return Err(PgError::Link("The server closed the connection".into()));
            }
        }
    }

    /// Send one query; the caller reads messages up to ReadyForQuery.
    pub(super) async fn send_query(&mut self, sql: &str) -> Result<(), PgError> {
        let mut out = BytesMut::with_capacity(sql.len() + 8);
        frontend::query(sql, &mut out)?;
        self.write(&out).await
    }

    /// Refuse a `COPY … FROM STDIN`, which waits for data DBlazar has no way to supply.
    pub(super) async fn refuse_copy_in(&mut self) -> Result<(), PgError> {
        let mut out = BytesMut::new();
        frontend::copy_fail("dblazar cannot send data for COPY FROM STDIN; use psql", &mut out)?;
        self.write(&out).await
    }

    /// Run a query of our own and return its rows as text.
    pub(super) async fn rows(&mut self, sql: &str) -> Result<Vec<Vec<Option<String>>>, PgError> {
        self.send_query(sql).await?;
        let mut rows = Vec::new();
        let mut error = None;
        loop {
            match self.recv().await? {
                Message::DataRow(row) => {
                    let mut out = Vec::new();
                    let mut cells = row.ranges();
                    while let Some(cell) = cells.next()? {
                        let bytes = cell.and_then(|r| row.buffer().get(r));
                        out.push(bytes.map(|b| String::from_utf8_lossy(b).into_owned()));
                    }
                    rows.push(out);
                }
                Message::ErrorResponse(e) => {
                    let e = PgError::Server(Box::new(ServerMessage::read(e.fields())));
                    if e.is_lost() {
                        return Err(e);
                    }
                    error.get_or_insert(e);
                }
                Message::ReadyForQuery(_) => return error.map_or(Ok(rows), Err),
                _ => {}
            }
        }
    }

    /// Does the server still answer? (An empty query works in any transaction state.)
    pub(super) async fn ping(&mut self, timeout: Duration) -> bool {
        matches!(tokio::time::timeout(timeout, self.rows("")).await, Ok(Ok(_)))
    }

    /// Ask the server to stop the running statement. PostgreSQL takes this on a second
    /// connection, which it closes once the signal is sent; waiting for that keeps a late
    /// signal from hitting the next statement.
    pub(super) async fn cancel(&self) -> Result<(), PgError> {
        let Some((pid, secret)) = self.key else {
            return Err(PgError::Link("the server gave no cancel key".into()));
        };
        let fut = async {
            let tcp = TcpStream::connect(self.addr).await?;
            let mut io = secure(tcp, &self.host, self.ssl).await?;
            let mut out = BytesMut::new();
            frontend::cancel_request(pid, secret, &mut out);
            io.write_all(&out).await?;
            io.flush().await?;
            let _ = io.read(&mut [0u8; 1]).await;
            Ok(())
        };
        tokio::time::timeout(CANCEL_TIMEOUT, fut)
            .await
            .unwrap_or_else(|_| Err(PgError::Link("the cancel request timed out".into())))
    }

    pub(super) async fn close(mut self) {
        let mut out = BytesMut::new();
        frontend::terminate(&mut out);
        let _ = tokio::time::timeout(Duration::from_secs(1), self.write(&out)).await;
    }
}
