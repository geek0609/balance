//! The books over the network: a browser app, a JSON interface for programs and
//! the Model Context Protocol for agents. Every request runs the same commands
//! as the command line, as the user who signed in.
use super::{
    arg,
    forms::{self, Input, Source},
    mcp, menus,
    remote::{Call, Uploads},
    usage, Arg, Failure, Globals, Kind, Output,
};
use crate::{access::User, tables::ReportTable, Error, Store};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

type Outcome<T> = std::result::Result<T, Failure>;

pub(super) const OPTIONS: &[Arg] = &[
    arg(
        "listen",
        Kind::Text,
        "Address and port. Defaults to 127.0.0.1:8790, this computer only. Use 0.0.0.0:8790 for the network",
    ),
    arg(
        "certificate",
        Kind::File,
        "PEM certificate for encryption. One is made when it is left out",
    ),
    arg("key", Kind::File, "Its private key"),
    arg(
        "plain",
        Kind::Flag,
        "No encryption, for use behind a proxy that adds it",
    ),
];

const CONNECTIONS: usize = 128;
const HEAD: usize = 32 * 1024;
/// The largest request before and after signing in.
const SMALL: usize = 16 * 1024;
const LARGE: usize = 64 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(20);
const UPLOAD: Duration = Duration::from_secs(180);
/// How long someone stays signed in without doing anything.
const IDLE: Duration = Duration::from_secs(12 * 60 * 60);
const SESSIONS: usize = 1000;

const PAGE: &str = include_str!("web/app.html");
const SCRIPT: &str = include_str!("web/app.js");
const STYLE: &str = include_str!("web/app.css");
const LOGO: &str = include_str!("../../assets/mark-small.svg");

#[derive(Clone)]
struct Session {
    /// Nobody while the books have no users.
    user: Option<(User, String)>,
    used: Instant,
}

struct Shared {
    database: PathBuf,
    /// Opens books without users. It is part of the address that is shown.
    key: Option<String>,
    tls: Option<Arc<ServerConfig>>,
    port: u16,
    sessions: Mutex<HashMap<[u8; 32], Session>>,
    /// Checking a password takes a lot of memory, so one at a time.
    door: Mutex<()>,
    open: AtomicUsize,
    stop: AtomicBool,
}

/// A running server. It stops when this is dropped.
pub struct Server {
    shared: Arc<Shared>,
    /// Addresses to open in a browser.
    pub links: Vec<String>,
    /// SHA-256 fingerprint of the certificate, to compare on the first visit.
    pub fingerprint: Option<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Wake the listener so that it notices.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], self.shared.port)),
            Duration::from_secs(1),
        );
    }
}

fn failed(what: &str, error: impl std::fmt::Display) -> Error {
    Error::Validation(format!("{what}: {error}"))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn token() -> crate::Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| failed("Cannot make a session", e))?;
    Ok(hex(&bytes))
}

fn mark(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// This computer's address on its network. Nothing is sent for this.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_unspecified() && !address.is_loopback()).then_some(address)
}

fn computer_name() -> Option<String> {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|name| name.trim().to_lowercase())
        .filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        })
}

/// A certificate of this computer's own, kept so that browsers only ask once.
fn own_certificate(folder: &Path) -> crate::Result<(PathBuf, PathBuf)> {
    const DAYS: u64 = 700;
    let (certificate, key) = (folder.join("server.pem"), folder.join("server-key.pem"));
    let fresh = certificate
        .metadata()
        .and_then(|about| about.modified())
        .ok()
        .and_then(|made| made.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(DAYS * 86_400));
    if fresh && key.is_file() {
        return Ok((certificate, key));
    }
    let wrong = |e: rcgen::Error| failed("Cannot make a certificate", e);
    let mut names = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
    names.extend(computer_name());
    names.extend(own_address().map(|address| address.to_string()));
    let mut params = rcgen::CertificateParams::new(names).map_err(wrong)?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Balance");
    let today = crate::parse_date(&super::today())?;
    let day = |days: i64| {
        use chrono::Datelike;
        let day = today + chrono::Duration::days(days);
        rcgen::date_time_ymd(day.year(), day.month() as u8, day.day() as u8)
    };
    params.not_before = day(-1);
    params.not_after = day(DAYS as i64 + 90);
    let pair = rcgen::KeyPair::generate().map_err(wrong)?;
    let made = params.self_signed(&pair).map_err(wrong)?;
    let save = |path: &Path, text: String| {
        std::fs::write(path, text).map_err(|e| failed("Cannot save the certificate", e))
    };
    std::fs::create_dir_all(folder).map_err(|e| failed("Cannot save the certificate", e))?;
    save(&key, pair.serialize_pem())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| failed("Cannot protect the key", e))?;
    }
    save(&certificate, made.pem())?;
    Ok((certificate, key))
}

fn encryption(certificate: &Path, key: &Path) -> crate::Result<(ServerConfig, String)> {
    let chain = CertificateDer::pem_file_iter(certificate)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| failed("Cannot read the certificate", e))?;
    let first = chain
        .first()
        .ok_or_else(|| Error::Validation("The certificate file has no certificate".into()))?;
    let fingerprint = Sha256::digest(first)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| failed("Cannot read the key", e))?;
    // The other provider has post-quantum key exchange but needs CMake and NASM
    // to build on Windows.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_no_client_auth().with_single_cert(chain, key))
        .map_err(|e| failed("Cannot use the certificate", e))?;
    Ok((config, fingerprint))
}

/// How to serve the books.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub listen: String,
    /// Certificate and key. One is made when this is empty.
    pub certificate: Option<(PathBuf, PathBuf)>,
    pub plain: bool,
    /// Where a certificate of our own is kept.
    pub folder: PathBuf,
}

/// Start serving in the background.
pub fn start(database: &Path, options: &Options) -> crate::Result<Server> {
    let store = Store::open_existing(database)?;
    let has_users = store.has_users()?;
    drop(store);
    let listener = TcpListener::bind(&options.listen)
        .map_err(|e| failed(&format!("Cannot listen on {}", options.listen), e))?;
    let address = listener
        .local_addr()
        .map_err(|e| failed("Cannot listen", e))?;
    let here = address.ip().is_loopback();
    if !here && !has_users {
        return Err(Error::Validation(
            "These books open without a password. Add a user with the role owner before opening them to the network".into(),
        ));
    }
    let given = options.certificate.is_some();
    let secure = given || !here && !options.plain;
    let (tls, fingerprint) = if secure {
        let (certificate, key) = match &options.certificate {
            Some(paths) => paths.clone(),
            None => own_certificate(&options.folder)?,
        };
        let (config, fingerprint) = encryption(&certificate, &key)?;
        (Some(Arc::new(config)), Some(fingerprint))
    } else {
        (None, None)
    };
    let key = if has_users { None } else { Some(token()?) };
    let scheme = if secure { "https" } else { "http" };
    let end = key
        .as_ref()
        .map_or_else(String::new, |key| format!("#key={key}"));
    let hosts = if address.ip().is_unspecified() {
        let mut hosts: Vec<String> = own_address().map(|a| a.to_string()).into_iter().collect();
        hosts.extend(computer_name());
        hosts.push("localhost".into());
        hosts
    } else if address.is_ipv6() {
        vec![format!("[{}]", address.ip())]
    } else {
        vec![address.ip().to_string()]
    };
    let links = hosts
        .iter()
        .map(|host| format!("{scheme}://{host}:{}/{end}", address.port()))
        .collect();
    let shared = Arc::new(Shared {
        database: database.to_owned(),
        key,
        tls,
        port: address.port(),
        sessions: Mutex::default(),
        door: Mutex::default(),
        open: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
    });
    let server = Arc::clone(&shared);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if server.stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok(stream) = stream else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            if server.open.fetch_add(1, Ordering::Relaxed) >= CONNECTIONS {
                server.open.fetch_sub(1, Ordering::Relaxed);
                continue;
            }
            let server = Arc::clone(&server);
            std::thread::spawn(move || {
                struct Leave<'a>(&'a AtomicUsize);
                impl Drop for Leave<'_> {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::Relaxed);
                    }
                }
                let _leave = Leave(&server.open);
                serve_connection(&server, stream);
            });
        }
    });
    Ok(Server {
        shared,
        links,
        fingerprint,
    })
}

/// Where certificates of our own are kept.
pub fn certificate_folder() -> PathBuf {
    directories::ProjectDirs::from("org", "Balance", "Balance")
        .map_or_else(std::env::temp_dir, |dirs| {
            dirs.data_local_dir().join("server")
        })
}

/// The `serve` command. It runs until the program is stopped.
pub(super) fn run(globals: &Globals, values: &Map<String, Value>) -> Outcome<Vec<u8>> {
    let text = |name: &str| values.get(name).and_then(Value::as_str).map(str::to_owned);
    let (certificate, key) = (text("certificate"), text("key"));
    let certificate = match (certificate, key) {
        (Some(certificate), Some(key)) => Some((certificate.into(), key.into())),
        (None, None) => None,
        _ => return Err(usage("--certificate and --key go together")),
    };
    let database = match &globals.database {
        Some(path) => path.clone(),
        None => super::default_database()?,
    };
    if let Ok(passphrase) = std::env::var("BALANCE_PASSPHRASE") {
        crate::encryption::give_passphrase(&passphrase);
    }
    let server = start(
        &database,
        &Options {
            listen: text("listen").unwrap_or_else(|| "127.0.0.1:8790".into()),
            certificate,
            plain: values.contains_key("plain"),
            folder: certificate_folder(),
        },
    )?;
    eprintln!("Balance is open at:");
    for link in &server.links {
        eprintln!("  {link}");
    }
    if let Some(fingerprint) = &server.fingerprint {
        eprintln!(
            "Certificate fingerprint (SHA-256), to compare when a browser warns:\n  {fingerprint}"
        );
    }
    eprintln!("Agents connect to /mcp at the same address. Press Ctrl+C to stop.");
    loop {
        std::thread::park();
    }
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
    keep_alive: bool,
}

struct Reply {
    status: u16,
    kind: &'static str,
    body: Vec<u8>,
    headers: Vec<(&'static str, String)>,
}

impl Reply {
    fn new(kind: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            kind,
            body: body.into(),
            headers: Vec::new(),
        }
    }
    fn json(value: &Value) -> Self {
        Self::new("application/json", value.to_string())
    }
    fn error(status: u16, message: &str) -> Self {
        Self {
            status,
            ..Self::json(&json!({ "error": message }))
        }
    }
    fn with(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }
}

impl From<Failure> for Reply {
    fn from(failure: Failure) -> Self {
        let status = if failure.code == 2 { 400 } else { 422 };
        Self::error(status, &failure.message.replace("--", ""))
    }
}
impl From<Error> for Reply {
    fn from(error: Error) -> Self {
        Failure::from(error).into()
    }
}

fn serve_connection(server: &Shared, stream: TcpStream) {
    let ready = stream.set_read_timeout(Some(PATIENCE)).is_ok()
        && stream.set_write_timeout(Some(PATIENCE)).is_ok();
    if !ready {
        return;
    }
    let _ = stream.set_nodelay(true);
    match &server.tls {
        None => converse(server, stream),
        Some(config) => {
            if let Ok(connection) = ServerConnection::new(Arc::clone(config)) {
                converse(server, StreamOwned::new(connection, stream));
            }
        }
    }
}

fn converse(server: &Shared, mut stream: impl Stream) {
    // What arrived after the last request.
    let mut held = Vec::new();
    loop {
        let (reply, keep_alive) = match read_request(server, &mut stream, &mut held) {
            Ok(None) => return,
            Ok(Some(request)) => {
                let keep_alive = request.keep_alive;
                (respond(server, request), keep_alive)
            }
            Err(reply) => (reply, false),
        };
        let keep_alive = keep_alive && !server.stop.load(Ordering::Relaxed);
        if send(&mut stream, reply, keep_alive).is_err() || !keep_alive {
            return;
        }
    }
}

fn send(stream: &mut impl Stream, reply: Reply, keep_alive: bool) -> std::io::Result<()> {
    let reason = match reply.status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         X-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; \
         style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-src 'self' blob:; \
         form-action 'none'; base-uri 'none'; frame-ancestors 'none'\r\n",
        reply.status,
        reply.kind,
        reply.body.len(),
        if keep_alive { "keep-alive" } else { "close" },
    );
    for (name, value) in &reply.headers {
        // Names of files can contain anything.
        let value: String = value.chars().filter(|c| !c.is_control()).collect();
        head += &format!("{name}: {value}\r\n");
    }
    head += "\r\n";
    stream.write_all(head.as_bytes())?;
    stream.write_all(&reply.body)?;
    stream.flush()
}

fn read_request(
    server: &Shared,
    stream: &mut impl Stream,
    held: &mut Vec<u8>,
) -> Result<Option<Request>, Reply> {
    let mut chunk = [0_u8; 16 * 1024];
    let mut started = (!held.is_empty()).then(Instant::now);
    let end = loop {
        if let Some(at) = held.windows(4).position(|four| four == b"\r\n\r\n") {
            break at;
        }
        if held.len() > HEAD {
            return Err(Reply::error(400, "The request is too long"));
        }
        if started.is_some_and(|since| since.elapsed() > PATIENCE) {
            return Ok(None);
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Ok(None),
            Ok(count) => held.extend_from_slice(&chunk[..count]),
        }
        started.get_or_insert_with(Instant::now);
    };
    let head = String::from_utf8_lossy(&held[..end]).into_owned();
    held.drain(..end + 4);
    let odd = || Reply::error(400, "This is not a request");
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some(version)) = (first.next(), first.next(), first.next())
    else {
        return Err(odd());
    };
    if !version.starts_with("HTTP/1.") {
        return Err(odd());
    }
    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(odd)?;
        if headers
            .insert(name.to_ascii_lowercase(), value.trim().to_owned())
            .is_some()
            && matches!(
                name.to_ascii_lowercase().as_str(),
                "content-length" | "host" | "authorization"
            )
        {
            return Err(odd());
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(Reply::error(400, "Send the length of the request"));
    }
    let length: usize = match headers.get("content-length") {
        Some(text) => text.parse().map_err(|_| odd())?,
        None => 0,
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter_map(|part| part.split_once('='))
        .map(|(name, value)| (unescape(name), unescape(value)))
        .collect();
    let keep_alive = version == "HTTP/1.1"
        && !headers
            .get("connection")
            .is_some_and(|value| value.eq_ignore_ascii_case("close"));
    let mut request = Request {
        method: method.into(),
        path: path.into(),
        query,
        headers,
        body: Vec::new(),
        keep_alive,
    };
    let most = if session(server, &request).is_some() {
        LARGE
    } else {
        SMALL
    };
    if length > most {
        return Err(Reply::error(413, "This is too large to send"));
    }
    let since = Instant::now();
    while held.len() < length {
        if since.elapsed() > UPLOAD {
            return Ok(None);
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Ok(None),
            Ok(count) => held.extend_from_slice(&chunk[..count]),
        }
    }
    request.body = held.drain(..length).collect();
    Ok(Some(request))
}

fn unescape(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        match first {
            b'+' => bytes.push(b' '),
            b'%' => {
                let code = tail
                    .get(..2)
                    .and_then(|two| std::str::from_utf8(two).ok())
                    .and_then(|two| u8::from_str_radix(two, 16).ok());
                match code {
                    Some(byte) => {
                        bytes.push(byte);
                        rest = &tail[2..];
                    }
                    None => bytes.push(b'%'),
                }
            }
            other => bytes.push(*other),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn given_token(request: &Request) -> Option<&str> {
    let bearer = request
        .headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "));
    let cookie = || {
        request
            .headers
            .get("cookie")?
            .split(';')
            .find_map(|part| part.trim().strip_prefix("balance="))
    };
    bearer.map(str::trim).or_else(cookie)
}

fn session(server: &Shared, request: &Request) -> Option<Session> {
    let id = mark(given_token(request)?);
    let mut sessions = lock(&server.sessions);
    let session = sessions.get_mut(&id)?;
    if session.used.elapsed() > IDLE {
        sessions.remove(&id);
        return None;
    }
    session.used = Instant::now();
    Some(session.clone())
}

/// The books as the session's user, whose role may have changed since.
fn open_books(server: &Shared, session: &Session) -> Result<Store, Reply> {
    let mut store = Store::open_existing(&server.database)?;
    let ended = || Reply::error(401, "Sign in again");
    match &session.user {
        None if store.has_users()? => return Err(ended()),
        None => {}
        Some((user, password)) => {
            if store.password_mark(user.id)?.as_ref() != Some(password) {
                return Err(ended());
            }
            let now = store.users()?.into_iter().find(|u| u.id == user.id);
            store.resume(Some(now.ok_or_else(ended)?));
        }
    }
    Ok(store)
}

fn respond(server: &Shared, request: Request) -> Reply {
    let get = request.method == "GET" || request.method == "HEAD";
    let page = match request.path.as_str() {
        "/" => Some(Reply::new("text/html; charset=utf-8", PAGE)),
        "/app.js" => Some(Reply::new("text/javascript; charset=utf-8", SCRIPT)),
        "/app.css" => Some(Reply::new("text/css; charset=utf-8", STYLE)),
        "/icon.svg" => Some(Reply::new("image/svg+xml", LOGO)),
        _ => None,
    };
    if let Some(page) = page {
        return if get {
            page
        } else {
            Reply::error(405, "This can only be read")
        };
    }
    if let Some(origin) = request.headers.get("origin") {
        // Another web site must not work in these books through a browser.
        let host = origin.split_once("://").map(|(_, host)| host);
        if host != request.headers.get("host").map(String::as_str) {
            return Reply::error(403, "This request comes from another web site");
        }
    }
    let post = request.method == "POST";
    if request.path == "/api/login" {
        return if post {
            login(server, &request).unwrap_or_else(|reply| reply)
        } else {
            Reply::error(405, "Send this with POST")
        };
    }
    let Some(session) = session(server, &request) else {
        return if request.path.starts_with("/api/") || request.path == "/mcp" {
            Reply::error(401, "Sign in first")
                .with("WWW-Authenticate", "Bearer realm=\"Balance\"".into())
        } else {
            Reply::error(404, "There is nothing here")
        };
    };
    let reply = match (request.path.as_str(), post) {
        ("/api/logout", true) => {
            if let Some(token) = given_token(&request) {
                lock(&server.sessions).remove(&mark(token));
            }
            Ok(Reply::json(&json!({})).with(
                "Set-Cookie",
                "balance=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict".into(),
            ))
        }
        ("/api/me", false) => about(server, &session),
        ("/api/forms", false) => Ok(Reply::json(&form_list())),
        ("/api/commands", false) => Ok(Reply::json(&super::catalogue())),
        ("/api/names", false) => names(server, &session, &request),
        ("/api/facts", false) => facts(server, &session, &request),
        ("/api/saved", false) => saved(server, &session, &request),
        ("/api/attachment", false) => attachment(server, &session, &request),
        ("/api/run", true) => run_call(server, &session, &request.body),
        ("/mcp", true) => Ok(agent(server, &session, &request.body)),
        ("/api/logout" | "/api/run" | "/mcp", false)
        | (
            "/api/me" | "/api/forms" | "/api/commands" | "/api/names" | "/api/facts" | "/api/saved"
            | "/api/attachment",
            true,
        ) => Err(Reply::error(405, "This needs the other method")),
        _ => Err(Reply::error(404, "There is nothing here")),
    };
    reply.unwrap_or_else(|reply| reply)
}

fn body(bytes: &[u8]) -> Result<Value, Reply> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| Reply::error(400, "Send a JSON object"))
}

fn login(server: &Shared, request: &Request) -> Result<Reply, Reply> {
    let given = body(&request.body)?;
    let text = |name: &str| given[name].as_str().unwrap_or_default();
    let _turn = lock(&server.door);
    let mut store = Store::open_existing(&server.database)?;
    let user = if store.has_users()? {
        let user = store
            .sign_in(text("user"), text("password"))
            .map_err(|e| Reply::error(401, &e.to_string()))?;
        // Read the mark the way later requests do, with nobody signed in.
        drop(store);
        let store = Store::open_existing(&server.database)?;
        let password = store
            .password_mark(user.id)?
            .ok_or_else(|| Reply::error(401, "The name or password is wrong"))?;
        Some((user, password))
    } else {
        // Compare digests, so that the time taken tells nothing.
        if server.key.as_deref().map(mark) != Some(mark(text("key"))) {
            return Err(Reply::error(401, "Open the address that balance-cli shows"));
        }
        None
    };
    let token = token()?;
    let mut sessions = lock(&server.sessions);
    sessions.retain(|_, session| session.used.elapsed() < IDLE);
    if sessions.len() >= SESSIONS {
        return Err(Reply::error(503, "Too many people are signed in"));
    }
    sessions.insert(
        mark(&token),
        Session {
            user,
            used: Instant::now(),
        },
    );
    let secure = if server.tls.is_some() { "; Secure" } else { "" };
    let cookie = format!("balance={token}; Path=/; HttpOnly; SameSite=Strict{secure}");
    // Programs keep the token themselves; a browser has no use for it.
    let shown = if given["token"] == true {
        json!({ "token": token })
    } else {
        json!({})
    };
    Ok(Reply::json(&shown).with("Set-Cookie", cookie))
}

fn about(server: &Shared, session: &Session) -> Result<Reply, Reply> {
    let store = open_books(server, session)?;
    let user = store.signed_in();
    let mut companies = Vec::new();
    for company in store.companies()? {
        let registrations: Vec<String> = store
            .gst_registrations(company.id)?
            .into_iter()
            .map(|r| r.name)
            .collect();
        companies.push(json!({
            "id": company.id,
            "name": company.name,
            "registrations": registrations,
        }));
    }
    Ok(Reply::json(&json!({
        "version": env!("CARGO_PKG_VERSION"),
        "user": user.as_ref().map(|u| &u.name),
        "role": user.as_ref().map(|u| u.role.as_str()),
        "today": super::today(),
        "companies": companies,
    })))
}

fn source_name(source: Source) -> String {
    format!("{source:?}")
}

fn form_list() -> Value {
    let forms: Vec<Value> = forms::forms()
        .into_iter()
        .filter(|form| {
            super::commands()
                .find(|command| command.name == form.name)
                .is_some_and(|command| super::remote::allowed(command).is_ok())
        })
        .map(|form| {
            let fields: Vec<Value> = form
                .fields
                .iter()
                .map(|field| {
                    let (kind, source, keys, choices) = match &field.input {
                        Input::Text => ("text", None, json!(null), json!(null)),
                        Input::Date => ("date", None, json!(null), json!(null)),
                        Input::Amount => ("amount", None, json!(null), json!(null)),
                        Input::Number => ("number", None, json!(null), json!(null)),
                        Input::Flag => ("flag", None, json!(null), json!(null)),
                        Input::File => ("file", None, json!(null), json!(null)),
                        Input::Secret => ("secret", None, json!(null), json!(null)),
                        Input::Choice(options) => ("choice", None, json!(null), json!(options)),
                        Input::Name(source) => ("name", Some(*source), json!(null), json!(null)),
                        Input::Pairs(source, second) => {
                            ("pairs", Some(*source), json!([second]), json!(null))
                        }
                        Input::Rows(source, keys) => {
                            ("rows", Some(*source), json!(keys), json!(null))
                        }
                    };
                    json!({
                        "name": field.name,
                        "label": menus::label(field.name),
                        "help": field.help,
                        "required": field.required,
                        "type": kind,
                        "source": source.map(source_name),
                        "keys": keys,
                        "choices": choices,
                    })
                })
                .collect();
            json!({
                "name": form.name,
                "title": menus::title(form.name),
                "about": form.about,
                "writes": form.writes,
                "fields": fields,
            })
        })
        .collect();
    let menu = |menu: menus::Menu| -> Vec<Value> {
        menu.iter()
            .map(|(heading, items)| {
                let items: Vec<&str> = items.iter().map(|(command, _)| *command).collect();
                json!({ "heading": heading, "items": items })
            })
            .collect()
    };
    json!({
        "forms": forms,
        "menus": [
            {"name": "Reports", "groups": menu(menus::REPORTS)},
            {"name": "GST and TDS", "groups": menu(menus::GST)},
            {"name": "Banking", "groups": menu(menus::BANK)},
            {"name": "Users and security", "groups": menu(menus::ACCESS)},
        ],
    })
}

/// The company a request is about, by id or name.
fn company(store: &Store, wanted: &str) -> Result<i64, Reply> {
    let list: Vec<(i64, String)> = store
        .companies()?
        .into_iter()
        .map(|c| (c.id, c.name))
        .collect();
    Ok(super::lookup::pick("company", wanted, &list)?)
}

fn names(server: &Shared, session: &Session, request: &Request) -> Result<Reply, Reply> {
    let store = open_books(server, session)?;
    let given = |name: &str| request.query.get(name).map_or("", String::as_str);
    let source = Source::ALL
        .into_iter()
        .find(|source| source_name(*source) == given("source"))
        .ok_or_else(|| Reply::error(400, "There is no such list"))?;
    let company = company(&store, given("company"))?;
    let names: Vec<String> = forms::suggestions(&store, company, source)?
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    Ok(Reply::json(&json!(names)))
}

/// What is worth knowing of a name just chosen: the balance and open bills of a
/// ledger, or the stock and last rate of an item.
fn facts(server: &Shared, session: &Session, request: &Request) -> Result<Reply, Reply> {
    let mut store = open_books(server, session)?;
    let given = |name: &str| request.query.get(name).map_or("", String::as_str);
    let company = company(&store, given("company"))?;
    let day = super::date(if given("date").is_empty() {
        "today"
    } else {
        given("date")
    })?;
    let database = server.database.clone();
    let c = super::Context::new(&mut store, &database, None, Map::new());
    let sale = !given("kind").eq_ignore_ascii_case("purchase");
    let money = |amount: i128| crate::tables::grouped(amount, 2, true);
    if given("source") == "StockItem" {
        let item = c.item_named(company, given("name"))?;
        let kind = if sale {
            crate::InvoiceKind::Sale
        } else {
            crate::InvoiceKind::Purchase
        };
        let party = c.ledger_named(company, given("party")).ok();
        let rate = c.store.last_rate(company, kind, party, item)?;
        let worth = c.store.stock_worth(company, &day)?;
        let on_hand = worth.get(&item).map_or(0, |worth| worth.quantity);
        let unit = c
            .store
            .stock_items(company)?
            .into_iter()
            .find(|one| one.id == item)
            .map(|one| one.unit)
            .unwrap_or_default();
        let mut text = format!("{} {unit} in stock", crate::format_quantity(on_hand));
        if let Some(rate) = rate {
            text += &format!(
                ", last {} at {}",
                if sale { "sold" } else { "bought" },
                money(rate.into())
            );
        }
        return Ok(Reply::json(
            &json!({ "text": text, "rate": rate.map(crate::format_amount) }),
        ));
    }
    let ledger = c.ledger_named(company, given("name"))?;
    let known = c.store.ledger_facts(company, ledger, &day)?;
    let mut text = format!(
        "Balance {} {}",
        money(i128::from(known.balance).abs()),
        if known.balance < 0 { "Cr" } else { "Dr" }
    );
    let mut open = Vec::new();
    if let Some(kind) = known.party {
        let bills = c.store.party_bills(company, ledger, kind, &day)?;
        open = bills
            .iter()
            .take(6)
            .map(|bill| format!("{} ({})", bill.number, money(bill.outstanding)))
            .collect();
        if bills.len() > open.len() {
            open.push(format!("{} more", bills.len() - open.len()));
        }
    }
    if !open.is_empty() {
        text += &format!(". Open bills: {}", open.join(", "));
    }
    Ok(Reply::json(&json!({ "text": text })))
}

/// A saved voucher with the command and values that change it.
fn saved(server: &Shared, session: &Session, request: &Request) -> Result<Reply, Reply> {
    use super::entry::SavedEntry;
    let mut store = open_books(server, session)?;
    let given = |name: &str| request.query.get(name).map_or("", String::as_str);
    let company = company(&store, given("company"))?;
    let voucher: i64 = given("voucher").parse().unwrap_or(0);
    Ok(Reply::json(&match super::entry::saved_entry(&mut store, company, voucher)? {
        SavedEntry::Invoice(mut values) => {
            let id = store
                .invoices_matching(company, &crate::invoice_reads::InvoiceFilter { voucher: Some(voucher), brief: true, ..Default::default() })?
                .first()
                .map_or(0, |invoice| invoice.id);
            values.insert("invoice".into(), json!(format!("#{id}")));
            json!({ "command": "invoice update", "args": values })
        }
        SavedEntry::Voucher(old) => {
            let names: HashMap<i64, String> = store.ledgers(company)?.into_iter().map(|l| (l.id, l.name)).collect();
            let side = |debit: bool| -> Vec<String> {
                old.postings
                    .iter()
                    .filter(|p| (p.amount > 0) == debit)
                    .map(|p| {
                        format!("{}={}", names.get(&p.ledger_id).map_or("", String::as_str), crate::format_amount(p.amount.abs()))
                    })
                    .collect()
            };
            json!({ "command": "voucher update", "args": {
                "voucher": voucher.to_string(),
                "type": crate::voucher_types::base_name(old.kind),
                "date": old.date,
                "narration": old.narration,
                "number": old.reference,
                "debit": side(true),
                "credit": side(false),
            }})
        }
        SavedEntry::Detailed(_) => {
            return Err(Reply::error(422, "This invoice has details the browser does not show, such as bills split by due date. Change it in the desktop app"))
        }
    }))
}

/// A file name for a header, without anything that could end it.
fn disposition(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " ._-()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("attachment; filename=\"{plain}\"")
}

fn attachment(server: &Shared, session: &Session, request: &Request) -> Result<Reply, Reply> {
    let store = open_books(server, session)?;
    let given = |name: &str| request.query.get(name).map_or("", String::as_str);
    let company = company(&store, given("company"))?;
    let id = given("id").parse().unwrap_or(0);
    let (name, content) = store.attached_file(company, id)?;
    // Never shown in place: the file can be anything.
    Ok(Reply::new("application/octet-stream", content)
        .with("Content-Disposition", disposition(&name)))
}

/// Files of a request by the option they are for.
fn uploads(request: &Value, kept: &mut Uploads) -> Outcome<Map<String, Value>> {
    let mut paths = Map::new();
    for (option, file) in request["files"].as_object().into_iter().flatten() {
        let save = |file: &Value, kept: &mut Uploads| -> Outcome<Value> {
            let content = file["content"]
                .as_str()
                .and_then(from_base64)
                .ok_or_else(|| usage("A file must have its content in base64"))?;
            let path = kept.keep(file["name"].as_str().unwrap_or_default(), &content)?;
            Ok(json!(path.display().to_string()))
        };
        let path = match file {
            Value::Array(files) => Value::Array(
                files
                    .iter()
                    .map(|file| save(file, kept))
                    .collect::<Outcome<_>>()?,
            ),
            file => save(file, kept)?,
        };
        paths.insert(option.clone(), path);
    }
    Ok(paths)
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0_u32, 0);
    for byte in text.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'\r' | b'\n' => continue,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Some(out)
}

fn perform(server: &Shared, session: &Session, request: &Value) -> Result<Output, Reply> {
    let mut kept = Uploads::default();
    let files = uploads(request, &mut kept)?;
    let call = Call::read(request, true, &files)?;
    let mut store = open_books(server, session)?;
    Ok(call.answer(&mut store, &server.database)?)
}

fn run_call(server: &Shared, session: &Session, bytes: &[u8]) -> Result<Reply, Reply> {
    let request = body(bytes)?;
    let format = request["format"].as_str().unwrap_or("json").to_owned();
    let command = request["command"].as_str().unwrap_or_default().to_owned();
    if !matches!(
        format.as_str(),
        "view" | "json" | "csv" | "html" | "xlsx" | "pdf" | "eml"
    ) {
        return Err(Reply::error(
            400,
            "format must be view, json, csv, html, xlsx, pdf or eml",
        ));
    }
    let output = perform(server, session, &request)?;
    let file = |kind: &'static str, bytes: Vec<u8>, title: &str| {
        Ok(Reply::new(kind, bytes).with(
            "Content-Disposition",
            disposition(&format!("{title}.{format}")),
        ))
    };
    match (output, format.as_str()) {
        (Output::Table(table), "csv") => {
            file("text/csv; charset=utf-8", table.to_csv()?, &table.title)
        }
        (Output::Table(table), "xlsx") => file(
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            table.to_xlsx()?,
            &table.title,
        ),
        (Output::Table(table), "pdf") => file(
            "application/pdf",
            crate::printing::pdf(&table.to_html())?,
            &table.title,
        ),
        (Output::Page(html), "pdf") => {
            file("application/pdf", crate::printing::pdf(&html)?, &command)
        }
        (Output::Mail(mail), "eml") => file("message/rfc822", mail.to_eml()?, &mail.subject),
        (Output::Mail(mail), "view") => Ok(Reply::json(&json!({ "mail": mail.to_json() }))),
        (Output::Mail(mail), _) => Ok(Reply::json(&mail.to_json())),
        (Output::Table(table), "html") => Ok(Reply::json(&json!({ "html": table.to_html() }))),
        (Output::Table(table), "view") => Ok(Reply::json(&view(&command, &table))),
        (Output::Table(table), _) => Ok(Reply::json(&table.to_json())),
        (Output::Page(html), _) => Ok(Reply::json(&json!({ "html": html }))),
        (Output::Text(text), _) => Ok(Reply::json(&json!({ "text": text }))),
        (Output::Value(value), "view") => Ok(Reply::json(&json!({ "value": value }))),
        (Output::Value(value), "json") => Ok(Reply::json(&value)),
        (Output::Value(_), _) => Err(Reply::error(400, "This answer only comes as json")),
    }
}

/// A table as it is shown, with where its rows lead.
fn view(command: &str, table: &ReportTable) -> Value {
    use crate::tables::{Cell, ColumnKind, RowStyle};
    let follow = menus::follow(command);
    let voucher = table.columns.iter().position(|c| c.name == "Voucher");
    let rows: Vec<Value> = table
        .rows
        .iter()
        .map(|row| {
            let cells: Vec<String> = (0..row.cells.len())
                .map(|at| table.cell_text(row, at))
                .collect();
            let id = match (follow, voucher.map(|at| &row.cells[at])) {
                (Some(_), _) => row.key,
                (None, Some(Cell::Number(id))) => i64::try_from(*id).ok(),
                _ => None,
            };
            let style = match row.style {
                RowStyle::Normal => "",
                RowStyle::Group => "group",
                RowStyle::Total => "total",
            };
            json!({ "cells": cells, "id": id, "indent": row.indent, "style": style })
        })
        .collect();
    let columns: Vec<Value> = table
        .columns
        .iter()
        .map(|column| {
            let number = !matches!(column.kind, ColumnKind::Text | ColumnKind::Date);
            json!({ "name": column.name, "number": number })
        })
        .collect();
    let (target, option) = follow.unwrap_or(("voucher show", "voucher"));
    json!({ "table": {
        "title": table.title,
        "company": table.company,
        "subtitle": table.subtitle,
        "columns": columns,
        "rows": rows,
        "notes": table.notes,
        "follow": {"command": target, "option": option},
    }})
}

fn agent(server: &Shared, session: &Session, bytes: &[u8]) -> Reply {
    let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
        return Reply::error(400, "This is not JSON");
    };
    let failed = |reply: Reply| {
        let error: Value = serde_json::from_slice(&reply.body).unwrap_or_default();
        Failure {
            message: error["error"].as_str().unwrap_or("Failed").to_owned(),
            code: 1,
        }
    };
    let mut run = |request: &Value| {
        let rule = || {
            let answer = perform(server, session, &json!({ "command": "proposal rule" }));
            match answer.map_err(failed)? {
                Output::Value(value) => Ok(value["agents"] == "propose"),
                _ => Ok(false),
            }
        };
        let request = mcp::guarded(request.clone(), rule)?;
        perform(server, session, &request).map_err(failed)
    };
    match mcp::answer(&message, &mut run) {
        Some(reply) => Reply::json(&reply),
        None => Reply {
            status: 202,
            ..Reply::new("application/json", "")
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Shop {
        path: PathBuf,
        server: Option<Server>,
    }
    impl Shop {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("balance-serve-{name}-{}.db", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let store = Store::open(&path).unwrap();
            store.create_company("Shop").unwrap();
            Self { path, server: None }
        }
        fn start(&mut self) {
            let options = Options {
                listen: "127.0.0.1:0".into(),
                ..Options::default()
            };
            self.server = Some(start(&self.path, &options).unwrap());
        }
        fn host(&self) -> String {
            let link = &self.server.as_ref().unwrap().links[0];
            link.split('/').nth(2).unwrap().to_owned()
        }
        fn send(&self, head: &str, token: &str, body: &str) -> (u16, String, String) {
            let host = self.host();
            let mut stream = TcpStream::connect(&host).unwrap();
            write!(
                stream,
                "{head} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut reply = Vec::new();
            stream.read_to_end(&mut reply).unwrap();
            let reply = String::from_utf8_lossy(&reply).into_owned();
            let (head, body) = reply.split_once("\r\n\r\n").unwrap();
            let status = head.split(' ').nth(1).unwrap().parse().unwrap();
            (status, head.to_owned(), body.to_owned())
        }
        fn login(&self, given: &Value) -> Option<String> {
            let (status, head, body) = self.send("POST /api/login", "", &given.to_string());
            assert!(status == 401 || head.contains("HttpOnly; SameSite=Strict"));
            let body: Value = serde_json::from_str(&body).unwrap();
            body["token"].as_str().map(str::to_owned)
        }
        fn run(&self, token: &str, command: &str, args: Value) -> (u16, Value) {
            let call = json!({"command": command, "args": args});
            let (status, _, body) = self.send("POST /api/run", token, &call.to_string());
            (status, serde_json::from_str(&body).unwrap())
        }
    }
    impl Drop for Shop {
        fn drop(&mut self) {
            self.server = None;
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(self.path.with_extension("db.lock"));
        }
    }

    #[test]
    fn a_browser_works_in_the_books() {
        let mut shop = Shop::new("open");
        shop.start();
        let (status, head, _) = shop.send("GET /", "", "");
        assert!(status == 200 && head.contains("Content-Security-Policy"));
        assert_eq!(shop.send("GET /api/me", "", "").0, 401);
        assert_eq!(shop.login(&json!({"key": "guess", "token": true})), None);
        let link = shop.server.as_ref().unwrap().links[0].clone();
        let key = link.split("key=").nth(1).unwrap();
        let token = shop.login(&json!({"key": key, "token": true})).unwrap();
        let ledger = json!({"name": "Rent", "under": "Indirect Expenses"});
        assert_eq!(shop.run(&token, "ledger create", ledger).0, 200);
        let (status, list) = shop.run(&token, "ledger list", json!({}));
        assert!(status == 200 && list.to_string().contains("Rent"), "{list}");
        let (_, _, names) = shop.send("GET /api/names?source=Ledger&company=Shop", &token, "");
        assert!(names.contains("Rent"), "{names}");
        assert_eq!(shop.send("GET /api/forms", &token, "").0, 200);
        // Paths and programs of this computer stay out of reach.
        for (command, args) in [
            ("database backup", json!({"to": "C:/copy.db"})),
            ("tally companies", json!({})),
            ("attachment save", json!({"attachment": 1, "folder": "C:/"})),
            ("bill folder", json!({"folder": "C:/"})),
        ] {
            let (status, answer) = shop.run(&token, command, args);
            assert!(
                status == 422 && answer.to_string().contains("only works"),
                "{answer}"
            );
        }
        let (status, answer) = shop.run(
            &token,
            "sheet import",
            json!({"file": "C:/secret.csv", "as": "ledgers"}),
        );
        assert!(
            status == 400 && answer.to_string().contains("along"),
            "{answer}"
        );
        let nested =
            json!({"entries": [{"command": "bank import", "args": {"file": "C:/secret.csv"}}]});
        let (status, answer) = shop.run(&token, "batch", nested);
        assert!(
            status == 422 && answer.to_string().contains("on its own"),
            "{answer}"
        );
        // An uploaded file does arrive.
        let call = json!({
            "command": "batch", "files": {"file": {"name": "a.jsonl",
            "content": "eyJjb21tYW5kIjoibGVkZ2VyIGNyZWF0ZSIsImFyZ3MiOnsibmFtZSI6IlRlYSIsInVuZGVyIjoiSW5kaXJlY3QgRXhwZW5zZXMifX0="}},
        });
        let (status, _, answer) = shop.send("POST /api/run", &token, &call.to_string());
        assert!(status == 200 && answer.contains("Tea"), "{answer}");
        // Another web site cannot use the browser's session.
        let head = "POST /api/run HTTP/1.1\r\nOrigin: https://elsewhere.example\r\nX:";
        assert_eq!(shop.send(head, &token, "{}").0, 403);
        let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
        assert_eq!(shop.send("POST /mcp", &token, &ping).0, 200);
        assert_eq!(shop.send("POST /mcp", "", &ping).0, 401);
        // A session without a user ends when the books get one.
        let mut store = Store::open_existing(&shop.path).unwrap();
        store
            .create_user("Owner", "long enough", crate::access::Role::Owner)
            .unwrap();
        assert_eq!(shop.run(&token, "ledger list", json!({})).0, 401);
    }

    #[test]
    fn everyone_works_as_themselves() {
        use crate::access::Role;
        let mut shop = Shop::new("users");
        let mut store = Store::open_existing(&shop.path).unwrap();
        store
            .create_user("Owner", "owner's secret", Role::Owner)
            .unwrap();
        let viewer = store
            .create_user("Vik", "viewer's secret", Role::Viewer)
            .unwrap();
        shop.start();
        assert_eq!(
            shop.login(&json!({"user": "Vik", "password": "wrong one"})),
            None
        );
        let vik = json!({"user": "Vik", "password": "viewer's secret", "token": true});
        let token = shop.login(&vik).unwrap();
        assert_eq!(shop.run(&token, "ledger list", json!({})).0, 200);
        let ledger = json!({"name": "Rent", "under": "Indirect Expenses"});
        assert_eq!(shop.run(&token, "ledger create", ledger.clone()).0, 422);
        store.update_user(viewer, Role::Accountant, true).unwrap();
        assert_eq!(shop.run(&token, "ledger create", ledger).0, 200);
        let log = store
            .audit_table(1, None, None, None, None, 10)
            .unwrap()
            .to_csv()
            .unwrap();
        assert!(String::from_utf8(log).unwrap().contains("Vik"));
        // A new password ends the sessions of the old one.
        store.set_password(viewer, None, "another secret").unwrap();
        assert_eq!(shop.run(&token, "ledger list", json!({})).0, 401);
        assert_eq!(shop.login(&vik), None);
    }

    #[test]
    fn the_network_needs_users_and_encryption() {
        let mut shop = Shop::new("network");
        let folder = shop.path.with_extension("certificates");
        let options = Options {
            listen: "0.0.0.0:0".into(),
            folder: folder.clone(),
            ..Options::default()
        };
        assert!(start(&shop.path, &options).is_err());
        Store::open_existing(&shop.path)
            .unwrap()
            .create_user("Owner", "owner's secret", crate::access::Role::Owner)
            .unwrap();
        let server = start(&shop.path, &options).unwrap();
        assert!(server.links.iter().all(|link| link.starts_with("https://")));
        let again = start(&shop.path, &options).unwrap();
        assert_eq!(server.fingerprint, again.fingerprint);
        assert_eq!(server.fingerprint.as_ref().unwrap().len(), 95);
        drop((server, again));
        shop.server = None;
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn base64_is_read() {
        assert_eq!(from_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(from_base64("aGVs\r\nbG8h").unwrap(), b"hello!");
        assert!(from_base64("aGV*").is_none());
    }
}
