// HTTP: the listener, the MCP endpoint, the web UI's API, live streams, uploads and downloads, sign-in
// with GitHub, Google or an emailed code, the OAuth server for MCP clients, the MCP server card, and the
// web UI itself, built into the binary.
use crate::access::{self, Actor, Identity, SignedIn};
use crate::core::{Channel, HOUR, Later, Member, Who, Workspace, b64url, can_see, hmac_sha256, same_bytes, sha256_hex};
use crate::db::{Conn, params};
use crate::events::Event;
use crate::guard::{Error, R, fail, internal};
use crate::invites;
use crate::js;
use crate::oauth;
use crate::tools::InTx;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, any, get, post, put};
use http_body::Frame;
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{Predicate, SizeAbove};

pub fn csp() -> &'static str {
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
}

const MAX_BODY: usize = 256 * 1024;
// How long a route has to answer, from the request's arrival (the `deadline` layer); live streams,
// uploads and exports are left out (see routes).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
// A request body must keep arriving, at most BODY_IDLE between chunks, and all of it within
// BODY_TIMEOUT of the request's start (an upload within REQUEST_TIMEOUT), so a slow sender can't hold
// a connection for long.
const BODY_IDLE: Duration = Duration::from_secs(10);
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
// How long a connection waits for its next request, and for that request's headers, before closing. The
// AWS load balancer keeps idle connections 60 seconds and reuses them, so this end must wait longer:
// a request it sends on a connection this end just closed becomes a 502.
const IDLE: Duration = Duration::from_secs(75);
// Past the connection cap, up to REFUSING connections at a time get a 503: each has REFUSE_WAIT to send
// its request's headers, and twice that in all.
const REFUSING: usize = 64;
const REFUSE_WAIT: Duration = Duration::from_secs(5);

// Connections the server holds now, which /internal/stats reports and a stop waits on.
static LIVE: AtomicUsize = AtomicUsize::new(0);
// Networks whose proxies may name the client in X-Forwarded-For (PRATTLE_TRUSTED_PROXIES), set by serve.
static TRUSTED: std::sync::OnceLock<Vec<Cidr>> = std::sync::OnceLock::new();
// The edge's networks, whose requests keep the headers ext::Hooks::edge_headers names: see via_edge.
static EDGE: std::sync::OnceLock<Vec<Cidr>> = std::sync::OnceLock::new();
// Set once the server is stopping (SIGTERM): connections finish their request and close, and live
// streams end.
static STOP: LazyLock<tokio::sync::watch::Sender<bool>> = LazyLock::new(|| tokio::sync::watch::channel(false).0);

// The version /healthz reports: Cargo's, and the commit the binary was built from when build.rs found one.
pub static VERSION: LazyLock<String> = LazyLock::new(|| match option_env!("PRATTLE_GIT_SHA") {
    Some(sha) => format!("{}+{sha}", env!("CARGO_PKG_VERSION")),
    None => env!("CARGO_PKG_VERSION").to_string(),
});

// Resolves once the server is stopping.
async fn stopped(rx: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = rx.wait_for(|stop| *stop).await;
}

// 200 while the database answers pings; it doesn't need the tables, so it passes before migrations.
fn healthz() -> Response {
    probe(crate::events::healthy(), "The database isn't answering.")
}

// 200 unless this task's own listener has stopped. A database that isn't answering fails every task
// alike, and replacing them all during a failover only drops every live stream, so the load
// balancer checks this, and the outside check /healthz.
fn livez() -> Response {
    probe(!crate::events::deaf(), "This task's database listener stopped; the task needs a restart.")
}

fn probe(ok: bool, error: &str) -> Response {
    if !ok {
        return json_res(503, &json!({ "ok": false, "service": "prattle", "version": *VERSION, "error": error }), &[]);
    }
    json_res(200, &json!({ "ok": true, "service": "prattle", "version": *VERSION }), &[])
}

// The connections this task holds now, for its row in `tasks`.
pub fn live_connections() -> usize {
    LIVE.load(Relaxed)
}

// For `prattle-server stats` on this machine: the connections held now, not counting this one. Only a direct
// connection from this machine's own address may ask; anything that came through a proxy is refused,
// whatever address it names.
fn internal_stats(req: &Req) -> Response {
    let proxied = ["x-forwarded-for", "forwarded", "x-real-ip"].iter().any(|h| req.headers.contains_key(*h));
    if proxied || !["127.0.0.1", "::1"].contains(&req.ip.as_str()) {
        return json_res(403, &json!({ "error": "Only this machine can read /internal/stats." }), &[]);
    }
    let pending = json!({ "checks": CHECKS.load(Relaxed), "from_memory": FROM_MEMORY.load(Relaxed), "listening": crate::events::listening() });
    json_res(200, &json!({ "service": "prattle", "live_connections": LIVE.load(Relaxed).saturating_sub(1), "pending": pending }), &[])
}

#[derive(rust_embed::RustEmbed)]
#[folder = "$PRATTLE_WEB_DIR"]
struct Web;

pub struct Server {
    pub ws: Arc<Workspace>,
    pub host: String,
    pub public_url: Option<String>,
    pub port: u16,
    pub heartbeat: Duration,
    // The service around this request's workspace, where one runs many (ext::Scope). None on a server
    // for one workspace.
    pub scope: Option<crate::ext::Scope>,
}

// What the listener serves: one workspace, or a service with many.
pub enum App {
    Single(Arc<Server>),
    Many(Arc<dyn crate::ext::Service>),
}

// Whether a PRATTLE_HOST listens on this machine alone.
pub fn loopback(host: &str) -> bool {
    ["127.0.0.1", "localhost", "::1"].contains(&host)
}

impl Server {
    // The sign-in methods pages offer, of `methods`, as the service shows them (ext::Service::shown).
    pub fn shown(&self, methods: Vec<&'static str>) -> Vec<&'static str> {
        match &self.scope {
            Some(sc) => sc.service.shown(methods),
            None => methods,
        }
    }

    // Whether email reaches any address: the service says (ext::Service::email_reaches_anyone); a
    // server's own sender, always.
    pub fn email_reaches_anyone(&self) -> bool {
        self.scope.as_ref().is_none_or(|sc| sc.service.email_reaches_anyone())
    }

    fn loopback(&self) -> bool {
        loopback(&self.host)
    }

    pub fn secure_cookie(&self) -> &'static str {
        if self.public_url.as_deref().is_some_and(|u| u.starts_with("https:")) { "; Secure" } else { "" }
    }

    fn allowed_hosts(&self) -> Vec<String> {
        if let Some(scope) = &self.scope {
            return scope.hosts.clone();
        }
        let mut hosts = Vec::new();
        if let Some(h) = self.public_url.as_deref().and_then(url_host) {
            hosts.push(h);
        }
        if self.loopback() {
            for h in ["127.0.0.1", "localhost", "[::1]"] {
                hosts.push(format!("{h}:{}", self.port));
            }
        }
        hosts
    }

    pub fn base_url(&self, req: &Req) -> String {
        match &self.public_url {
            Some(u) => u.strip_suffix('/').unwrap_or(u).to_string(),
            None => format!("http://{}", req.header("host").unwrap_or_else(|| "undefined".into())),
        }
    }

    // Where agents connect: a service's one MCP address, or this server.
    fn mcp_base(&self, req: &Req) -> String {
        match &self.scope {
            Some(scope) => scope.mcp_url.clone(),
            None => self.base_url(req),
        }
    }

    // What signs OAuth client registrations: a service's secret, or this workspace's.
    fn oauth_secret(&self) -> &str {
        self.scope.as_ref().map_or(&self.ws.secret, |s| &s.oauth_secret)
    }

    // A service's workspace's cookies stay under its own path.
    fn cookie_path(&self) -> &str {
        self.scope.as_ref().map_or("/", |s| &s.path)
    }
}

// ---------- requests ----------

pub struct Req {
    pub method: Method,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: HeaderMap,
    // The client's address, for rate limits and the audit log.
    pub ip: String,
    // In a Mutex so a shared &Req can be held across awaits (Body isn't Sync).
    pub body: std::sync::Mutex<Option<Body>>,
    // On a service: the place a request holds under its network address until it shows a workspace's
    // credential, then under that person; kept until the response ends.
    pub place: std::sync::Mutex<Option<crate::guard::Slot>>,
    pub deadline: tokio::time::Instant,
}

// Header names Node.js keeps only the first of when a request repeats them.
const SINGLE: [&str; 17] = ["content-type", "content-length", "user-agent", "referer", "host", "authorization", "proxy-authorization", "if-modified-since", "if-unmodified-since", "from", "location", "max-forwards", "retry-after", "etag", "last-modified", "server", "age"];

impl Req {
    // What stands in for a request while a route's handler holds it (Call).
    fn empty() -> Req {
        Req { method: Method::GET, path: String::new(), query: Vec::new(), headers: HeaderMap::new(), ip: String::new(), body: Default::default(), place: Default::default(), deadline: tokio::time::Instant::now() }
    }

    // The network the client counts under for per-network limits (`network`): its IPv4 address, or
    // its IPv6 address's /48, which one site or tunnel is commonly given whole, so cycling through its
    // 65,536 /64s counts once. Rate limits use this; the request and audit logs keep `ip`.
    pub fn net(&self) -> String {
        network(&self.ip, 48)
    }

    // A header as Node.js presents it: latin1, repeats joined with ", " (cookies with "; ").
    pub fn header(&self, name: &str) -> Option<String> {
        let mut values = self.headers.get_all(name).iter().map(|v| v.as_bytes().iter().map(|&b| b as char).collect::<String>());
        let first = values.next()?;
        if SINGLE.contains(&name) {
            return Some(first);
        }
        let sep = if name == "cookie" { "; " } else { ", " };
        Some(values.fold(first, |acc, v| format!("{acc}{sep}{v}")))
    }

    pub fn param(&self, k: &str) -> Option<String> {
        self.query.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    }

    pub fn param_last(&self, k: &str) -> Option<String> {
        self.query.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    }

    pub fn bearer(&self) -> Option<String> {
        let auth = self.header("authorization")?;
        let rest = auth.get(..6).filter(|p| p.eq_ignore_ascii_case("bearer")).map(|_| &auth[6..])?;
        let token = rest.trim_start_matches(js::is_space);
        (token.len() < rest.len() && !token.is_empty() && !token.contains(js::is_space)).then(|| token.to_string())
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        let all = self.header("cookie")?;
        let key = format!("{name}=");
        for (pos, _) in all.match_indices(&key) {
            let before = &all[..pos];
            if pos != 0 && !before.trim_end_matches(js::is_space).ends_with(';') {
                continue;
            }
            let value: String = all[pos + key.len()..].chars().take_while(|&c| c != ';').collect();
            if !value.is_empty() {
                return Some(value);
            }
        }
        None
    }

    pub async fn next_chunk(&mut self, until: tokio::time::Instant) -> R<Option<Bytes>> {
        loop {
            let poll = |cx: &mut Context<'_>| match self.body.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                Some(body) => http_body::Body::poll_frame(Pin::new(body), cx),
                None => Poll::Ready(None),
            };
            let frame = tokio::time::timeout_at(until.min(tokio::time::Instant::now() + BODY_IDLE), std::future::poll_fn(poll)).await.or_else(|_| fail("Request timeout.", 408))?;
            match frame {
                None => return Ok(None),
                Some(Err(e)) => return Err(internal(format!("reading the request failed: {e}"))),
                Some(Ok(f)) => {
                    if let Ok(data) = f.into_data() {
                        return Ok(Some(data));
                    }
                }
            }
        }
    }

    pub async fn read_body(&mut self, max: usize) -> R<String> {
        if self.header("content-encoding").is_some_and(|e| e != "identity") {
            return fail("Compressed request bodies are not supported.", 415);
        }
        if self.header("content-length").is_some_and(|n| js::parse_number(&n) > max as f64) {
            return fail("Request body too large.", 413);
        }
        let mut buf = Vec::new();
        let until = self.deadline - REQUEST_TIMEOUT + BODY_TIMEOUT;
        while let Some(chunk) = self.next_chunk(until).await? {
            buf.extend_from_slice(&chunk);
            if buf.len() > max {
                return fail("Request body too large.", 413);
            }
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    pub async fn read_json(&mut self) -> R<Value> {
        let raw = self.read_body(MAX_BODY).await?;
        if raw.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_str(&js::replace_lone_surrogates(&raw)).or_else(|_| fail("Body is not valid JSON.", 400))
    }
}

// The pathname `new URL(path, base)` gives: backslashes as slashes, dot segments resolved.
fn normalize_path(raw: &str) -> String {
    let raw = raw.replace('\\', "/");
    let segs: Vec<&str> = raw.split('/').skip(1).collect();
    let dot = |s: &str| s == "." || s.eq_ignore_ascii_case("%2e");
    let dotdot = |s: &str| ["..", ".%2e", "%2e.", "%2e%2e"].iter().any(|d| s.eq_ignore_ascii_case(d));
    let mut out: Vec<&str> = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        if dotdot(s) {
            out.pop();
            if last {
                out.push("");
            }
        } else if dot(s) {
            if last {
                out.push("");
            }
        } else {
            out.push(s);
        }
    }
    format!("/{}", out.join("/"))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |x: u8| (x as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

// new URL(s).host: lowercase, without a scheme's default port. None when it doesn't parse.
pub fn url_host(s: &str) -> Option<String> {
    let (scheme, rest) = s.split_once(':')?;
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let special = ["http", "https", "ws", "wss", "ftp"].contains(&scheme.as_str());
    let rest = if special { rest.trim_start_matches(['/', '\\']) } else { rest.strip_prefix("//")? };
    let authority = rest.split(|c| c == '/' || c == '?' || c == '#' || (special && c == '\\')).next().unwrap_or("");
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = if let Some(end) = hostport.strip_prefix('[').and_then(|h| h.find(']')) {
        let host = &hostport[..end + 2];
        (host, hostport[end + 2..].strip_prefix(':'))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        }
    };
    if special && host.is_empty() {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let default = match scheme.as_str() { "http" | "ws" => Some(80), "https" | "wss" => Some(443), "ftp" => Some(21), _ => None };
    match port.filter(|p| !p.is_empty()) {
        None => Some(host),
        Some(p) => {
            let n: u32 = p.parse().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit()))?;
            if n > 65535 {
                return None;
            }
            Some(if Some(n) == default { host } else { format!("{host}:{n}") })
        }
    }
}

// ---------- responses ----------

pub fn response(status: u16, headers: &[(&str, String)], body: Body) -> Response {
    let mut res = Response::new(body);
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (k, v) in headers {
        if let (Ok(name), Ok(value)) = (header::HeaderName::try_from(*k), HeaderValue::try_from(v.as_str())) {
            res.headers_mut().append(name, value);
        }
    }
    res
}

pub fn json_res(status: u16, body: &Value, extra: &[(&str, String)]) -> Response {
    let mut headers = vec![("content-type", "application/json; charset=utf-8".to_string()), ("cache-control", "no-store".to_string())];
    headers.extend(extra.iter().cloned());
    response(status, &headers, Body::from(body.to_string()))
}

pub fn error_res(err: &Error) -> Response {
    if !err.expose {
        eprintln!("{}", err.msg);
    }
    let status = if err.expose { err.status } else { 500 };
    let mut extra: Vec<(&str, String)> = err.retry_after.filter(|_| status == 429).map(|s| ("retry-after", s.to_string())).into_iter().collect();
    // A body too large may still be arriving; the server won't read the rest.
    if status == 413 {
        extra.push(("connection", "close".into()));
    }
    json_res(status, &json!({ "error": if err.expose { err.msg.as_str() } else { "Internal error" } }), &extra)
}

// Writes the workspace's export ZIP for the owner `by` to a temporary file and returns it open at its
// start, with its size.
// The file is unlinked as soon as it's created, so nothing stays on disk whatever happens next; its
// space comes back when the download closes it.
fn export_file(ws: &Workspace) -> R<(std::fs::File, u64)> {
    use std::io::{Seek, Write};
    use std::os::unix::fs::OpenOptionsExt;
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!("prattle-export-{}-{}.zip", std::process::id(), N.fetch_add(1, Relaxed)));
    let mut file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
    std::fs::remove_file(&path)?;
    {
        let mut out = std::io::BufWriter::with_capacity(64 * 1024, &mut file);
        crate::export::zip_as(ws, &mut out)?;
        out.flush()?;
    }
    let size = file.stream_position()?;
    file.rewind()?;
    Ok((file, size))
}

// A streamed body fed by a task; dropping it (the client went away) closes the channel.
struct ChanBody {
    rx: mpsc::Receiver<Bytes>,
    _guard: Option<StreamGuard>,
}

impl http_body::Body for ChanBody {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.rx.poll_recv(cx).map(|o| o.map(|b| Ok(Frame::data(b))))
    }
}

struct StreamGuard {
    ws: Arc<Workspace>,
    id: i64,
    // A notification stream's row in `watchers` (events::watch_started).
    watcher: Option<i64>,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let mut streams = self.ws.streams.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = streams.get_mut(&self.id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                streams.remove(&self.id);
            }
        }
        // Without a runtime, the row goes stale and another task deletes it.
        if let Some(id) = self.watcher.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let ws = self.ws.clone();
            rt.spawn_blocking(move || {
                if let Err(e) = crate::events::watch_ended(&ws.db.service(), id) {
                    eprintln!("Deleting a closed notification stream's row failed: {}", e.msg);
                }
            });
        }
    }
}

pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(internal(format!("task failed: {e}"))))
}

// ---------- handler ----------

// The address a connection came from.
#[derive(Clone, Copy)]
struct Peer(IpAddr);

// Marks a request on a connection past the cap, which gets a 503.
#[derive(Clone, Copy)]
struct Busy;

// A network, such as 10.20.0.0/16, from PRATTLE_TRUSTED_PROXIES: a load balancer there is trusted
// to add the client's address to X-Forwarded-For.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cidr {
    net: IpAddr,
    bits: u8,
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        let prefix = |a: u128, b: u128, width: u32| self.bits == 0 || (a ^ b) >> (width - u32::from(self.bits)) == 0;
        match (self.net, ip) {
            (std::net::IpAddr::V4(n), std::net::IpAddr::V4(a)) => prefix(u32::from(n).into(), u32::from(a).into(), 32),
            (std::net::IpAddr::V6(n), std::net::IpAddr::V6(a)) => prefix(u128::from(n), u128::from(a), 128),
            _ => false,
        }
    }
}

// A comma-separated list of networks (10.20.0.0/16) or addresses (10.20.0.5, a /32).
pub fn parse_cidrs(list: &str) -> Result<Vec<Cidr>, String> {
    list.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        let (addr, bits) = s.split_once('/').unwrap_or((s, ""));
        let net: std::net::IpAddr = addr.parse().map_err(|_| format!("{s} isn't a network like 10.20.0.0/16."))?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        let bits = if bits.is_empty() { max } else { bits.parse().ok().filter(|b| *b <= max).ok_or_else(|| format!("{s} isn't a network like 10.20.0.0/16."))? };
        Ok(Cidr { net, bits })
    }).collect()
}

// A proxy whose X-Forwarded-For is believed: this machine's (a reverse proxy beside the server), or
// one in a trusted network (the load balancer's).
fn trusts(ip: IpAddr, trusted: &[Cidr]) -> bool {
    ip.is_loopback() || trusted.iter().any(|c| c.contains(ip))
}

// The client's address: the connection's, or when that's a trusted proxy, the address the proxy added
// to X-Forwarded-For. Proxies append, so the list is read from the right, past any further trusted
// proxies; whatever a client wrote in the header itself sits to the left and is never reached.
fn client_ip(peer: Option<IpAddr>, headers: &HeaderMap, trusted: &[Cidr]) -> String {
    let Some(peer) = peer.map(|p| p.to_canonical()) else { return String::new() };
    let mut client = peer.to_string();
    if !trusts(peer, trusted) {
        return client;
    }
    let hops: Vec<&str> = headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).map(str::trim).filter(|v| !v.is_empty()).collect();
    for hop in hops.into_iter().rev() {
        match hop.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
            Ok(ip) => {
                client = ip.to_string();
                if !trusts(ip, trusted) {
                    break;
                }
            }
            Err(_) => {
                client = hop.chars().take(64).collect();
                break;
            }
        }
    }
    client
}

// The client's address (client_ip) where it can be told: after a ? when a proxy hid it, since every client then has the
// proxy's, or when the client itself sent an X-Forwarded-For (oauth.rs Started).
// From a proxy, it's the client's only as the first address in X-Forwarded-For, before any proxy's, and no trusted proxy's
// own. With no word of a proxy there still was one when `own`, this server's address, is https, which only a proxy gives
// it, when the connection is a trusted proxy's, or when a request sent to another name than this machine's comes from this
// machine. One that says nothing and isn't trusted, before a server on plain http, can't be told from a client.
pub fn known_ip(req: &Req, own: &str) -> String {
    known_client(req, own, TRUSTED.get().map_or(&[][..], Vec::as_slice))
}

fn known_client(req: &Req, own: &str, trusted: &[Cidr]) -> String {
    let unsure = format!("?{}", req.ip);
    let Ok(ip) = req.ip.parse::<IpAddr>() else { return unsure };
    let first = req.headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()?.split(',').next()?.trim().parse::<IpAddr>().ok()).map(|h| h.to_canonical());
    let host = req.header("host").and_then(|h| reqwest::Url::parse(&format!("http://{h}")).ok());
    let direct = !own.starts_with("https:") && !["x-forwarded-for", "forwarded", "x-real-ip"].iter().any(|h| req.headers.contains_key(*h));
    let here = ip.is_loopback() && host.is_some_and(|h| crate::login::here(&h));
    let known = first == Some(ip) && !trusts(ip, trusted) || direct && (here || !trusts(ip, trusted));
    if known { req.ip.clone() } else { unsure }
}

// Whether a request came through CloudFront: a trusted proxy (the load balancer) put the address that
// reached it last in X-Forwarded-For, and that's one of CloudFront's. Anyone can reach the load balancer
// directly and send any header, so CloudFront's viewer-location headers are believed only then.
fn via_edge(peer: Option<IpAddr>, headers: &HeaderMap, trusted: &[Cidr], edge: &[Cidr]) -> bool {
    let Some(peer) = peer.map(|p| p.to_canonical()) else { return false };
    if !trusts(peer, trusted) {
        return false;
    }
    let last = headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).map(str::trim).rfind(|v| !v.is_empty());
    last.and_then(|hop| hop.parse::<IpAddr>().ok()).is_some_and(|ip| edge.iter().any(|c| c.contains(ip.to_canonical())))
}

// The network an address counts as for per-network limits: an IPv4 address alone, or the /`bits` an
// IPv6 address is in. Anything that isn't an address counts as itself.
pub fn network(ip: &str, bits: u32) -> String {
    match ip.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => format!("{}/{bits}", std::net::Ipv6Addr::from(u128::from(v6) & u128::MAX.checked_shl(128 - bits.min(128)).unwrap_or(0))),
        _ => ip.to_string(),
    }
}

// ---------- routing ----------

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        error_res(&self)
    }
}

pub fn not_found() -> Error {
    Error { msg: "Not found.".into(), status: 404, expose: true, retry_after: None }
}

// The request as handlers read it (Req), built once by `frame`, or carried by a request that a service's
// route sends on through another router (`through`). The router passes it to the route's handler, which
// gives it back when it ends.
#[derive(Clone)]
pub struct Handoff(Arc<std::sync::Mutex<Option<Req>>>);

impl Handoff {
    fn new(req: Req) -> Handoff {
        Handoff(Arc::new(std::sync::Mutex::new(Some(req))))
    }

    pub fn of(request: &Request) -> Option<&Handoff> {
        request.extensions().get::<Handoff>()
    }

    fn take(&self) -> Option<Req> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn put(&self, req: Req) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(req);
    }

    // Reads the request before a handler takes it, for the middleware.
    pub fn peek<T>(&self, f: impl FnOnce(&Req) -> T) -> Option<T> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(f)
    }
}

// The request alone, for a route or middleware that needs no workspace's server (a service's
// own routes). Given back when dropped, as Call's is.
pub struct Taken {
    pub req: Req,
    back: Handoff,
}

impl Taken {
    pub fn from(back: &Handoff) -> R<Taken> {
        let req = back.take().ok_or_else(|| internal("a route's request was already taken"))?;
        Ok(Taken { req, back: back.clone() })
    }

    pub fn of(request: &Request) -> R<Taken> {
        Taken::from(Handoff::of(request).ok_or_else(|| internal("a route ran without its request"))?)
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.back.put(std::mem::replace(&mut self.req, Req::empty()));
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Taken {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Taken, Error> {
        Taken::from(parts.extensions.get::<Handoff>().ok_or_else(|| internal("a route ran without its request"))?)
    }
}

// A route's request and the server it's for. Dropping it, when its handler ends or the deadline drops
// the handler, gives the request back for the request log and the caller.
pub struct Call {
    pub s: Arc<Server>,
    pub req: Req,
    back: Handoff,
}

impl Drop for Call {
    fn drop(&mut self) {
        self.back.put(std::mem::replace(&mut self.req, Req::empty()));
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Call {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Call, Error> {
        let (Some(back), Some(s)) = (parts.extensions.get::<Handoff>().cloned(), parts.extensions.get::<Arc<Server>>().cloned()) else {
            return Err(internal("a route ran without its request"));
        };
        let req = back.take().ok_or_else(|| internal("a route's request was already taken"))?;
        Ok(Call { s, req, back })
    }
}

// The request of a signed-in member: their token or session, inside the sign-in window, approved by an
// owner, and marked seen now.
pub struct Signed {
    pub call: Call,
    pub me: Member,
}

impl<S: Send + Sync> FromRequestParts<S> for Signed {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Signed, Error> {
        let call = Call::from_request_parts(parts, state).await?;
        let me = signed_in(&call.s, &call.req, true).await?;
        Ok(Signed { call, me })
    }
}

// `approved`: refuses a person an owner hasn't approved yet; only /api/me lets them in.
pub(crate) async fn signed_in(s: &Arc<Server>, req: &Req, approved: bool) -> R<Member> {
    let me = authenticate(s, req, true).await?.expect("required");
    s.ws.standing(&me, &s.base_url(req))?;
    if approved && me.person.pending {
        return fail(format!("An owner of {} needs to approve you first.", s.ws.name), 403);
    }
    touch(s, &me, None).await?;
    Ok(me)
}

// A path parameter, such as a channel's name; one that can't be read is a 404, like an unknown path.
pub struct Param(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Param {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Param, Error> {
        Path::<String>::from_request_parts(parts, state).await.map(|Path(p)| Param(p)).map_err(|_| not_found())
    }
}

// A path parameter of digits only, such as a message's id.
struct Digits(String);

impl<S: Send + Sync> FromRequestParts<S> for Digits {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Digits, Error> {
        let Param(p) = Param::from_request_parts(parts, state).await?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(not_found());
        }
        Ok(Digits(p))
    }
}

// Digits as a file's id; one too big for an i64 is -1, which no file has.
struct Id(i64);

impl<S: Send + Sync> FromRequestParts<S> for Id {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Id, Error> {
        Digits::from_request_parts(parts, state).await.map(|Digits(d)| Id(d.parse().unwrap_or(-1)))
    }
}

// Every request passes through here, in both modes, before routing: the client's address (through the
// trusted proxies), CloudFront's viewer-location headers dropped unless the request came through it, the
// request handlers read, the security headers and the request log. Routes match the normalized path, as
// `new URL` gives it.
async fn frame(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let (peer, trusted) = (parts.extensions.get::<Peer>().map(|p| p.0), TRUSTED.get().map_or(&[][..], Vec::as_slice));
    let ip = client_ip(peer, &parts.headers, trusted);
    if !via_edge(peer, &parts.headers, trusted, EDGE.get().map_or(&[], Vec::as_slice)) {
        for h in crate::ext::hooks().edge_headers() {
            parts.headers.remove(*h);
        }
    }
    let busy = parts.extensions.get::<Busy>().is_some();
    let path = normalize_path(parts.uri.path());
    let uri = Uri::builder().path_and_query(path.as_str()).build();
    let back = Handoff::new(Req {
        query: parts.uri.query().map(parse_query).unwrap_or_default(),
        path,
        method: parts.method.clone(),
        headers: std::mem::take(&mut parts.headers),
        ip,
        body: std::sync::Mutex::new(Some(body)),
        place: Default::default(),
        deadline: tokio::time::Instant::now() + REQUEST_TIMEOUT,
    });
    let mut res = match uri {
        // The load balancer passes a 503 on to the client, where a closed connection would be a 502.
        _ if busy => json_res(503, &json!({ "error": "Prattle is busy. Try again in a few seconds." }), &[("retry-after", "5".into())]),
        Err(_) => error_res(&not_found()),
        Ok(uri) => {
            parts.uri = uri;
            parts.extensions.insert(back.clone());
            if let App::Single(s) = &*app {
                parts.extensions.insert(s.clone());
            }
            next.run(Request::from_parts(parts, Body::empty())).await
        }
    };
    let h = res.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    // Nothing here uses the camera, microphone, location or USB, or asks for payment unless the build's pages do.
    static PERMISSIONS: LazyLock<HeaderValue> = LazyLock::new(|| {
        let payment = crate::ext::hooks().payment_origins();
        HeaderValue::from_str(&format!("camera=(), microphone=(), geolocation=(), payment=({payment}), usb=()")).expect("a header value")
    });
    h.insert("permissions-policy", PERMISSIONS.clone());
    if let Some(req) = back.take() {
        let status = res.status().as_u16();
        // Refused by a limit (a 429, or the 503 past the connection cap): sampled per network.
        crate::request_log::record(&req, (req.deadline - REQUEST_TIMEOUT).into_std(), status == 429 || busy, status, res.extensions().get::<crate::mcp::ToolCall>());
    }
    res
}

// Sends `req` through `router` as a request for `path`, with `extensions` (the server, and what a service's
// route knows about the workspace); `req` comes back when the route's handler ends.
pub async fn through(router: &Router, req: &mut Req, path: &str, mut extensions: axum::http::Extensions) -> Response {
    let Ok(uri) = Uri::builder().path_and_query(path).build() else { return error_res(&not_found()) };
    let mut request = Request::new(Body::empty());
    *request.method_mut() = req.method.clone();
    *request.uri_mut() = uri;
    let back = Handoff::new(std::mem::replace(req, Req::empty()));
    extensions.insert(back.clone());
    *request.extensions_mut() = extensions;
    let res = tower::ServiceExt::oneshot(router.clone(), request).await.unwrap_or_else(|e| match e {});
    if let Some(r) = back.take() {
        *req = r;
    }
    res
}

// A service's workspace's API request, through the same routes as a self-hosted server's.
pub async fn api(s: &Arc<Server>, req: &mut Req) -> R<Response> {
    let mut extensions = axum::http::Extensions::new();
    extensions.insert(s.clone());
    let path = req.path.clone();
    Ok(through(&ROUTES, req, &path, extensions).await)
}

// Runs `check` on the request before its handler takes it.
async fn checked(request: Request, next: Next, check: fn(&Server, &Req) -> R<()>) -> Response {
    let ok = match (request.extensions().get::<Arc<Server>>(), request.extensions().get::<Handoff>()) {
        (Some(s), Some(back)) => back.peek(|req| check(s, req)).unwrap_or_else(|| Err(internal("the request was taken before its checks"))),
        _ => Err(internal("a route ran without its request")),
    };
    match ok {
        Ok(()) => next.run(request).await,
        Err(e) => error_res(&e),
    }
}

// Discovery and the OAuth server answer any origin, but only for this server's Host.
async fn host_only(request: Request, next: Next) -> Response {
    checked(request, next, check_host).await
}

// Everything else is also refused to another site's pages.
async fn same_origin(request: Request, next: Next) -> Response {
    checked(request, next, check_origin).await
}

// A route that hasn't answered by the request's deadline gets a 503, and its handler stops.
async fn deadline(request: Request, next: Next) -> Response {
    let Some(until) = request.extensions().get::<Handoff>().and_then(|b| b.peek(|r| r.deadline)) else { return next.run(request).await };
    match tokio::time::timeout_at(until, next.run(request)).await {
        Ok(res) => res,
        Err(_) => json_res(503, &json!({ "error": "Prattle took too long to answer. Try again." }), &[]),
    }
}

// A known path asked with another method; axum adds the Allow header.
pub async fn not_allowed() -> Response {
    json_res(405, &json!({ "error": "Method not allowed." }), &[])
}

// One of the OAuth server's documents (GET) or calls (POST): any origin, with a preflight, and an
// OAuth error for another method.
pub fn oauth_route<T: 'static, S: Clone + Send + Sync + 'static>(method: Method, handler: impl axum::handler::Handler<T, S>) -> MethodRouter<S> {
    let (route, wrong) = if method == Method::POST { (post(handler), "Use POST.") } else { (get(handler), "Use GET.") };
    route.options(|| async { response(204, &oauth_cors(), Body::empty()) }).fallback(move || async move { oauth_error(405, "invalid_request", wrong) })
}

static ROUTES: LazyLock<Router> = LazyLock::new(routes);

// The health checks and this machine's stats, in both modes, with no checks of their own.
pub fn probes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/healthz", get(|| async { healthz() }))
        .route("/livez", get(|| async { livez() }))
        .route("/internal/stats", get(|t: Taken| async move { internal_stats(&t.req) }))
}

fn routes() -> Router {
    let open = Router::new()
        .route("/mcp/server-card", any(discovery_route))
        .route("/.well-known/ai-catalog.json", any(discovery_route))
        .route("/.well-known/oauth-protected-resource", oauth_route(Method::GET, resource_metadata))
        .route("/.well-known/oauth-authorization-server", oauth_route(Method::GET, server_metadata))
        .route("/oauth/authorize", get(authorize).fallback(|| async { response(405, &[("allow", "GET".into())], Body::empty()) }))
        .route("/oauth/register", oauth_route(Method::POST, register))
        .route("/oauth/token", oauth_route(Method::POST, token))
        .route_layer(middleware::from_fn(deadline))
        .layer(middleware::from_fn(host_only));
    let app = Router::new()
        // The MCP address is the server's base URL.
        .route("/", post(mcp_route).get(home).fallback(no_stream))
        // Before signing in.
        .route("/api/files/{id}", get(download))
        .route("/api/files/{id}/view", get(view_file))
        .route("/api/config", get(config))
        .route("/api/oauth/request", get(oauth_request))
        .route("/api/oauth/deny", post(oauth_deny))
        .route("/api/github/login", get(github_login))
        .route("/api/github/callback", get(github_callback))
        .route("/api/github/webhook", post(github_webhook))
        .route("/api/google/login", get(google_login))
        .route("/api/google/callback", get(google_callback))
        .route("/api/email/start", post(email_start))
        .route("/api/email/verify", post(email_verify))
        .route("/api/email/link", post(email_link))
        .route("/api/login", post(login))
        .route("/api/join", post(join))
        .route("/api/invite/{code}", get(invitation).post(invitation))
        .route("/api/logout", post(logout))
        .route("/api/pending", get(hook))
        .route("/api/run-token", post(run_token))
        .route("/api/command/login", get(command_login))
        .route("/api/command/token", post(command_token))
        .route("/api/command/logout", post(command_logout))
        // Signed in.
        .route("/api/account/delete", post(delete_account))
        .route("/api/me", get(me))
        .route("/api/channels", get(channels))
        .route("/api/channels/{name}", get(channel))
        .route("/api/channels/{name}/rename", post(rename_channel))
        .route("/api/channels/{name}/archive", post(archive_channel).delete(archive_channel))
        .route("/api/channels/{name}/read", post(read_channel))
        .route("/api/threads/{id}", get(thread))
        .route("/api/threads/{id}/read", post(read_thread))
        .route("/api/mentions", get(mentions_route))
        .route("/api/mentions/read", post(read_mentions))
        .route("/api/invite-link", get(invite_link).post(invite_link).delete(invite_link))
        .route("/api/invites", post(invite))
        .route("/api/invites/{id}/resend", post(resend_invitation))
        .route("/api/invites/{id}/revoke", post(revoke_invitation))
        .route("/api/settings", get(settings).post(save_settings))
        .route("/api/people", get(people))
        .route("/api/people/waiting", get(waiting))
        .route("/api/audit", get(audit_log))
        .route("/api/search", get(search_route))
        .route("/api/activity/{*handle}", get(activity))
        .route("/api/agents", post(connect_agent))
        .route("/api/keys", get(keys).post(create_key))
        .route("/api/keys/revoke", post(revoke_key))
        .route("/api/oauth/approve", post(oauth_approve))
        .route("/api/command/request", get(command_request))
        .route("/api/command/approve", post(command_approve))
        .route("/api/revoke", post(revoke))
        .route("/api/redact", post(redact))
        .route("/api/domains", post(domains))
        .route("/api/domains/remove", post(domains))
        .route("/api/people/approve", post(decide))
        .route("/api/people/deny", post(decide))
        .route("/api/people/decide", post(decide_many))
        .route("/api/people/add-back", post(add_back))
        .route("/api/people/role", post(set_role));
    let app = crate::ext::hooks()
        .api_routes(app)
        .route_layer(middleware::from_fn(deadline))
        // Added after the deadline. Live streams answer at once and stay open while the client listens;
        // an upload has its own limits on its body (BODY_IDLE, REQUEST_TIMEOUT), then stores the file, and
        // a direct upload's confirmation its own wait (files.rs CHECK_WAIT); an export builds the whole
        // workspace's ZIP before it answers.
        .route("/api/events", get(events))
        .route("/api/stream", get(agent_stream))
        .route("/api/upload/{id}", put(upload).get(upload_link).post(upload_done))
        .route("/api/export", get(export))
        .fallback(web)
        .method_not_allowed_fallback(not_allowed)
        .layer(middleware::from_fn(same_origin));
    probes().merge(open).merge(app)
}

// Any other path: a file of the web UI, or index.html so the UI's own routes load; under /api/, or for
// another method, a 404.
async fn web(call: Call) -> R<Response> {
    let req = &call.req;
    if req.path.starts_with("/api/") || (req.method != Method::GET && req.method != Method::HEAD) {
        return Err(not_found());
    }
    let mut res = static_file(req, &req.path);
    // A self-hosted server's pages keep the window that opened them from reaching them, as a service's workspace's do.
    // The consent page (authorize) leaves its opener alone, since an MCP client that opens it in a popup waits on
    // it, and a GitHub or Google sign-in from it comes straight back to it (start_sign_in's next).
    if call.s.scope.is_none() && res.headers().get("content-type").is_some_and(|t| t.as_bytes().starts_with(b"text/html")) {
        res.headers_mut().insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    }
    Ok(res)
}

// GET /: the web UI, unless an MCP client asks for a stream of server messages.
async fn home(call: Call) -> R<Response> {
    if wants_stream(&call.req) { Ok(no_stream().await) } else { web(call).await }
}

// An MCP client's GET asks for a stream (Accept: text/event-stream); a browser's asks for a page.
pub fn wants_stream(req: &Req) -> bool {
    req.header("accept").is_some_and(|a| a.to_ascii_lowercase().contains("text/event-stream"))
}

// The MCP address answers only POST: there's no stream to open with GET (the spec's 405) and no session
// to end with DELETE.
pub async fn no_stream() -> Response {
    response(405, &[("allow", "POST".into())], Body::empty())
}

async fn mcp_route(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    mcp(s, req).await
}

async fn discovery_route(call: Call) -> Response {
    let Call { s, req, .. } = &call;
    let base = s.base_url(req);
    discovery(req, &base, &s.ws.name, &format!("{base}/"))
}

fn check_host(s: &Server, req: &Req) -> R<()> {
    let hosts = s.allowed_hosts();
    if !hosts.is_empty() && !req.header("host").is_some_and(|h| hosts.contains(&h)) {
        return fail("Unknown Host header.", 403);
    }
    Ok(())
}

// DNS-rebinding and CSRF defense: the Host must be ours, and a browser Origin must match it.
pub fn check_origin(s: &Server, req: &Req) -> R<()> {
    check_host(s, req)?;
    let hosts = s.allowed_hosts();
    match req.header("origin") {
        Some(o) if o == "null" => fail("Cross-origin requests are not allowed.", 403),
        Some(o) if !o.is_empty() => {
            let ok = match url_host(&o) {
                Some(h) if hosts.is_empty() => Some(h) == req.header("host"),
                Some(h) => hosts.contains(&h),
                None => false,
            };
            if ok { Ok(()) } else { fail("Cross-origin requests are not allowed.", 403) }
        }
        _ => Ok(()),
    }
}

async fn auth_token(s: &Arc<Server>, token: String) -> R<Option<Member>> {
    let ws = s.ws.clone();
    blocking(move || ws.db.read(|c| ws.auth(c, &token))).await
}

pub async fn authenticate(s: &Arc<Server>, req: &Req, required: bool) -> R<Option<Member>> {
    let bearer = req.bearer();
    let token = bearer.clone().or_else(|| req.cookie("prattle"));
    let mut me = match &token {
        Some(t) => auth_token(s, t.clone()).await?,
        None => None,
    };
    // On a service: the person's one session for every workspace, mapped to their member here.
    if me.is_none()
        && bearer.is_none()
        && let Some(id) = s.scope.as_ref().and_then(|sc| sc.member)
    {
        let ws = s.ws.clone();
        me = blocking(move || ws.db.read(|c| ws.member(c, id))).await?.filter(|m| m.revoked_at.is_none() && m.kind == "human");
    }
    // The prattle command's token (Workspace::approve_login) reaches only prattle watch's stream here.
    if me.as_ref().is_some_and(|m| m.command) && !req.path.ends_with("/api/stream") {
        return fail(COMMAND_ONLY, 403);
    }
    if me.is_none() && required {
        let why = match token {
            Some(t) => {
                let ws = s.ws.clone();
                blocking(move || ws.db.read(|c| ws.auth_failure(c, &t))).await?
            }
            None => None,
        };
        return fail(why.unwrap_or_else(|| "Not signed in or token revoked. Use a Prattle token as \"Authorization: Bearer prattle_...\".".into()), 401);
    }
    if me.is_some() && bearer.is_none() && req.method != Method::GET && req.method != Method::HEAD && req.header("origin").is_none_or(|o| o.is_empty()) {
        return fail("Browser writes need an Origin header.", 403);
    }
    Ok(me)
}

// A browser request another site started, such as a link to here: a GET that counts something (an
// export, a download) refuses it when the browser's cookie would sign it in. The web view's own
// requests are same-origin, and browsers send Sec-Fetch-Site with every request.
pub fn from_another_site(req: &Req) -> bool {
    req.bearer().is_none() && req.header("sec-fetch-site").is_some_and(|v| v == "cross-site" || v == "same-site")
}

fn session_cookie(s: &Server, token: &str) -> (&'static str, String) {
    ("set-cookie", format!("prattle={token}; HttpOnly; SameSite=Strict; Path={}; Max-Age=31536000{}", s.cookie_path(), s.secure_cookie()))
}

// A page for a sign-in that went wrong during a browser redirect, where JSON would mean nothing.
pub fn error_page(status: u16, msg: &str, cookies: &[String]) -> Response {
    let escaped: String = msg.chars().map(|c| if matches!(c, '<' | '&' | '>' | '"') { format!("&#{};", c as u32) } else { c.to_string() }).collect();
    // Styled by a file: the CSP blocks inline styles.
    let page = format!("<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>That didn\u{2019}t work · Prattle</title><link rel=\"icon\" href=\"/favicon.svg\"><link rel=\"stylesheet\" href=\"/assets/page-5.css\"><main><div class=\"card\"><svg class=\"logo\" viewBox=\"0 0 24 24\" fill=\"currentColor\" aria-hidden=\"true\"><path d=\"M6.5 1.5a5 5 0 0 1 5 5V11.5H6.5a5 5 0 0 1-5-5a5 5 0 0 1 5-5z\"/><path d=\"M12.5 12.5H17.5a5 5 0 0 1 5 5a5 5 0 0 1-5 5a5 5 0 0 1-5-5z\"/></svg><h1>That didn\u{2019}t work</h1><p>{escaped}</p><a class=\"button\" href=\"/\">Back to Prattle</a></div></main>");
    let mut headers = vec![("content-type", "text/html; charset=utf-8".to_string()), ("content-security-policy", csp().to_string())];
    headers.extend(cookies.iter().map(|c| ("set-cookie", c.clone())));
    response(status, &headers, Body::from(page))
}

// The person adding a sign-in method to their account: signed in and inside the window.
async fn linking(s: &Arc<Server>, req: &Req) -> R<Member> {
    let me = authenticate(s, req, true).await?.expect("required");
    s.ws.standing(&me, &s.base_url(req))?;
    if me.kind != "human" {
        return fail("Sign in as yourself to add a way to sign in.", 403);
    }
    Ok(me)
}

// Starts a GitHub or Google sign-in: state, PKCE verifier and the person to link go in a short-lived
// cookie, Lax because the callback is a top-level navigation back from the provider.
async fn start_sign_in(s: &Arc<Server>, req: &Req, name: &str, authorize: impl FnOnce(&str) -> (String, String, String)) -> Response {
    let link = if req.param("link").is_some() {
        match linking(s, req).await {
            Ok(me) => Some(me.id),
            Err(e) => return error_page(e.status, &e.msg, &[]),
        }
    } else {
        None
    };
    let (to, state, verifier) = authorize(&format!("{}/api/{name}/callback", s.base_url(req)));
    let secure = s.secure_cookie();
    let cookie = format!("prattle_{name}={}; HttpOnly; SameSite=Lax; Path=/api/{name}; Max-Age=600{secure}", access::flow_cookie(&s.ws.secret, &state, &verifier, link));
    // Where to go afterwards, such as the consent page the sign-in started from.
    let next = safe_next(req.param("next").as_deref()).unwrap_or_default();
    let next = format!("prattle_next={}; HttpOnly; SameSite=Lax; Path=/api/{name}; Max-Age=600{secure}", crate::github::form_encode(&next));
    response(302, &[("location", to), ("set-cookie", cookie), ("set-cookie", next)], Body::empty())
}

// A path on this server to go to after signing in; for anything else, None.
pub fn safe_next(next: Option<&str>) -> Option<String> {
    let n = next?.trim();
    let ok = n.starts_with('/') && !n.starts_with("//") && !n.contains('\\') && n.len() <= 2048 && !n.chars().any(char::is_control);
    ok.then(|| n.to_string())
}

// A sign-in's PKCE verifier and the person it adds a method to, if any.
type Flow = (String, Option<i64>);

// The callback's flow cookie, checked against the state GitHub or Google sent back, where to go afterwards, and
// the cookies that clear both.
fn finish_flow(s: &Server, req: &Req, name: &str) -> (Option<Flow>, Option<String>, [String; 2]) {
    let secure = s.secure_cookie();
    let clear = [format!("prattle_{name}=; HttpOnly; SameSite=Lax; Path=/api/{name}; Max-Age=0{secure}"), format!("prattle_next=; HttpOnly; SameSite=Lax; Path=/api/{name}; Max-Age=0{secure}")];
    let flow = access::read_flow(&s.ws.secret, &req.cookie(&format!("prattle_{name}")).unwrap_or_default()).filter(|(state, _, _)| Some(state) == req.param("state").as_ref());
    let next = req.cookie("prattle_next").map(|n| parse_query(&format!("n={n}")).remove(0).1);
    (flow.map(|(_, verifier, link)| (verifier, link)), safe_next(next.as_deref()), clear)
}

// Records how a new person joined; a person who added a method goes back to their account settings, and
// anyone else to `next` (the consent page they started from), else the web view.
async fn signed_in_page(s: &Arc<Server>, req: &Req, result: Result<SignedIn, String>, link: bool, next: Option<String>, clear: [String; 2]) -> Response {
    match result {
        Ok(si) => {
            if let Some(how) = &si.joined {
                let (ws, handle, how, by) = (s.ws.clone(), si.member.handle.clone(), how.clone(), Actor::of(&si.member, &req.ip));
                let _ = blocking(move || ws.db.write(|c| ws.audit(c, &by, "member.joined", &handle, &how))).await;
            }
            let to = if link { "/settings/account".into() } else { next.unwrap_or_else(|| "/".into()) };
            let (k, v) = session_cookie(s, &si.token);
            let [flow, next] = clear;
            response(302, &[("location", to), ("set-cookie", flow), ("set-cookie", next), (k, v)], Body::empty())
        }
        Err(msg) => error_page(403, &msg, &clear),
    }
}

async fn audit(s: &Arc<Server>, by: Actor, action: &'static str, target: String, detail: String) -> R<()> {
    let ws = s.ws.clone();
    blocking(move || ws.db.write(|c| ws.audit(c, &by, action, &target, &detail))).await
}

pub async fn touch(s: &Arc<Server>, me: &Member, client: Option<Value>) -> R<()> {
    let (ws, me) = (s.ws.clone(), me.clone());
    blocking(move || ws.touch(&me, client.as_ref())).await
}

// The calls that set up an MCP session. The limits of a minute leave them out, so agents starting together
// on one key keep their tools; they count as requests everywhere else.
const SETUP: [&str; 5] = ["initialize", "notifications/initialized", "server/discover", "tools/list", "ping"];

pub async fn mcp(s: &Arc<Server>, req: &mut Req) -> R<Response> {
    // A bearer token is looked up in the transaction its tool call runs in; a session cookie first, alone.
    let bearer = req.bearer();
    let mut me = None;
    if bearer.is_none() {
        let found = match authenticate(s, req, true).await {
            Ok(found) => found.expect("required"),
            Err(e) => return Ok(mcp_unauthorized(s, req, e)),
        };
        if !found.is_agent() {
            return Ok(mcp_not_agent());
        }
        me = Some(found);
    }
    let raw = req.read_body(1024 * 1024).await?;
    let msg = serde_json::from_str::<Value>(&js::replace_lone_surrogates(&raw)).ok();
    if me.is_some() && msg.is_none() {
        return Ok(mcp_parse_error());
    }
    if let Some(m) = msg.as_ref().filter(|m| m.get("method").and_then(Value::as_str) == Some("events/poll"))
        && let Some(token) = bearer.clone().or_else(|| req.cookie("prattle"))
    {
        return events_poll(s, req, m, token).await;
    }
    let headers: Vec<(&str, Option<String>)> = ["mcp-protocol-version", "mcp-method", "mcp-name"].iter().map(|h| (*h, req.header(h))).collect();
    let manage_headers = headers.clone();
    let base = s.base_url(req);
    let ws = s.ws.clone();
    // The tool the request called and what became of it, for the request log and a service's counts.
    let called: Called = Arc::default();
    let called_in = called.clone();
    let step = blocking(move || {
        let called = called_in;
        let header = |name: &str| headers.iter().find(|(n, _)| *n == name).and_then(|(_, v)| v.clone());
        let later = RefCell::new(Later::default());
        // The caller (member id, and its person's unless it's an API key), for a usage line on its result.
        let caller = std::cell::Cell::new(None::<(i64, Option<i64>)>);
        // One read transaction for the token lookup, the checks and a tool that reads. A tool that
        // writes then runs in one write transaction, which holds the workspace's write lock only for its
        // own statements; the writes a read owes (last seen, active, read markers) go in that one, or in
        // a write transaction of their own when there are any.
        let run = |c: &Conn| -> R<McpStep> {
            let me = match (&me, &bearer) {
                (Some(me), _) => me.clone(),
                (None, Some(token)) => match ws.auth_known(c, token)? {
                    Some(me) if me.command => return fail(COMMAND_ONLY, 403),
                    Some(me) if me.is_agent() => me,
                    Some(_) => return Ok(McpStep::NotAgent),
                    None => return Ok(McpStep::Unauthorized),
                },
                (None, None) => return Ok(McpStep::Unauthorized),
            };
            let Some(msg) = &msg else { return Ok(McpStep::ParseError) };
            caller.set(Some((me.id, (!me.is_key()).then(|| me.human_id()))));
            let params = msg.get("params");
            let client = params.and_then(|p| p.get("_meta")).and_then(|m| m.get("io.modelcontextprotocol/clientInfo")).filter(|v| !v.is_null()).or_else(|| params.and_then(|p| p.get("clientInfo")));
            let method = msg.get("method").and_then(Value::as_str);
            let setup = method.is_some_and(|m| SETUP.contains(&m));
            // A person outside the sign-in window, or waiting for approval, stops their agents' tool calls with
            // a line to pass on. Setting up still answers: clients take a refused handshake as a sign-in to redo,
            // which wouldn't help.
            let tool = method == Some("tools/call");
            let name = params.and_then(|p| p.get("name")).and_then(Value::as_str).filter(|_| tool);
            let standing = if tool { ws.standing(&me, &base) } else { Ok(()) };
            if let Err(err) = standing.and_then(|_| crate::guard::setting_up(setup, || crate::rates::setting_up(setup, || ws.touch_later(&me, client, name, &mut later.borrow_mut())))) {
                if !tool {
                    return Err(err);
                }
                if let Some(t) = name.and_then(crate::tools::named) {
                    *called.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::mcp::ToolCall { tool: t, outcome: crate::mcp::outcome(t, Err(&err)) });
                }
                let mut body = Map::new();
                body.insert("jsonrpc".into(), "2.0".into());
                if let Some(id) = msg.get("id") {
                    body.insert("id".into(), id.clone());
                }
                let mut result = json!({ "content": [{ "type": "text", "text": err.msg }], "isError": true });
                // A limit's refusal also says when to retry, for clients that read structured results.
                if let Some(wait) = err.retry_after.filter(|_| err.status == 429) {
                    result["structuredContent"] = json!({ "error": { "code": "rate_limited", "retry_after_seconds": wait } });
                }
                body.insert("result".into(), result);
                return Ok(McpStep::Done(200, Some(Value::Object(body))));
            }
            // A workspace's policy may refuse the call (ext::Policy::admit); tool calls that work mark their person active.
            let mut after = None;
            let out = crate::mcp::handle(msg, header, me.read_only(), me.is_key() || me.run, |name, args| {
                ws.admit()?;
                // It runs as its person, through the web view's functions, after this transaction.
                if name == "manage" {
                    after = Some(McpStep::Manage(Box::new((me.clone(), msg.clone(), caller.get()))));
                    return Ok(String::new());
                }
                match crate::tools::call_in(c, &later, &ws, &me, &base, name, args) {
                    InTx::Done(result) => {
                        if result.is_ok() {
                            ws.mark_active_later(Some(c), &me, &mut later.borrow_mut());
                        }
                        result
                    }
                    InTx::Write(known) => {
                        after = Some(McpStep::Write(Box::new((me.clone(), known))));
                        Ok(String::new())
                    }
                }
            });
            Ok(after.unwrap_or_else(|| noted(out, &called)))
        };
        let step = ws.db.read(run)?;
        let msg = match step {
            McpStep::Write(_) => msg.expect("parsed"),
            _ => {
                ws.settle_now(later.take());
                return Ok(with_usage_line(&ws, step, caller.get()));
            }
        };
        let out = match step {
            // A tool that writes, in one write transaction with the writes the read left.
            McpStep::Write(w) => {
                let (me, known) = *w;
                crate::mcp::handle(&msg, header, me.read_only(), me.is_key(), |name, args| {
                    ws.db
                        .write(|c| {
                            let result = crate::tools::call_write(c, &later, &ws, &me, &base, name, args, known);
                            if result.is_ok() {
                                ws.mark_active_later(Some(c), &me, &mut later.borrow_mut());
                            }
                            ws.settle(c, &later.borrow())?;
                            Ok(result)
                        })
                        .and_then(|result| result)
                })
            }
            _ => unreachable!("handled above"),
        };
        Ok(with_usage_line(&ws, noted(out, &called), caller.get()))
    })
    .await?;
    let step = match step {
        McpStep::Manage(m) => {
            let (me, msg, caller) = *m;
            let args = msg.get("params").and_then(|p| p.get("arguments")).and_then(Value::as_object).cloned().unwrap_or_default();
            let result = crate::manage::run(s, req, &me, &args).await;
            let (ws, called) = (s.ws.clone(), called.clone());
            blocking(move || {
                if result.is_ok() {
                    ws.tool_called(&me);
                    ws.mark_active(&me);
                }
                let header = |name: &str| manage_headers.iter().find(|(n, _)| *n == name).and_then(|(_, v)| v.clone());
                let out = crate::mcp::handle(&msg, header, me.read_only(), me.is_key(), |_, _| result);
                Ok(with_usage_line(&ws, noted(out, &called), caller))
            })
            .await?
        }
        step => step,
    };
    let mut res = match step {
        McpStep::Done(status, Some(b)) => json_res(status, &b, &[]),
        McpStep::Done(status, None) => response(status, &[], Body::empty()),
        McpStep::NotAgent => mcp_not_agent(),
        McpStep::ParseError => mcp_parse_error(),
        // The token didn't sign in: the same lookup again says why.
        McpStep::Unauthorized | McpStep::Write(_) | McpStep::Manage(_) => match authenticate(s, req, true).await {
            Err(e) => mcp_unauthorized(s, req, e),
            Ok(_) => mcp_unauthorized(s, req, Error { status: 401, msg: "Not signed in or token revoked.".into(), expose: true, retry_after: None }),
        },
    };
    if let Some(call) = *called.lock().unwrap_or_else(|e| e.into_inner()) {
        res.extensions_mut().insert(call);
    }
    Ok(res)
}

// A request's tool call, which the step that ran it sets (noted) and the response carries as an extension.
type Called = Arc<std::sync::Mutex<Option<crate::mcp::ToolCall>>>;

// A handled message as the request's step, keeping its tool call.
fn noted(out: crate::mcp::Out, called: &Called) -> McpStep {
    if out.call.is_some() {
        *called.lock().unwrap_or_else(|e| e.into_inner()) = out.call;
    }
    McpStep::Done(out.status, out.body)
}

// A successful tool call's result, with the service's usage line (ext::Policy::usage_line) added for the person
// as a second text block when the caller has one waiting.
fn with_usage_line(ws: &Workspace, step: McpStep, caller: Option<(i64, Option<i64>)>) -> McpStep {
    match (step, caller) {
        (McpStep::Done(200, Some(mut body)), Some((member, human))) => {
            if body["result"]["isError"] == false
                && let Some(line) = ws.policy.as_ref().and_then(|p| p.usage_line(ws, member, human))
                && let Some(content) = body["result"]["content"].as_array_mut()
            {
                content.push(json!({ "type": "text", "text": line, "annotations": { "audience": ["user"] } }));
            }
            McpStep::Done(200, Some(body))
        }
        (step, _) => step,
    }
}

// A tool call's caller: its member id, and its person's unless it's an API key.
type Caller = Option<(i64, Option<i64>)>;

enum McpStep {
    Done(u16, Option<Value>),
    // Runs after the request's read transaction, with what it read: see mcp.
    Write(Box<(Member, Option<Channel>)>),
    // A manage call, with its message and caller, which runs once the blocking step has ended.
    Manage(Box<(Member, Value, Caller)>),
    NotAgent,
    ParseError,
    Unauthorized,
}

fn mcp_unauthorized(s: &Arc<Server>, req: &Req, e: Error) -> Response {
    let status = if e.expose { e.status } else { 401 };
    // Points OAuth clients at the metadata that tells them where to sign in (RFC 9728).
    let mut challenge = format!("Bearer resource_metadata=\"{}\"", resource_metadata_url(&s.mcp_base(req)));
    if req.bearer().is_some() {
        challenge.push_str(", error=\"invalid_token\"");
    }
    json_res(status, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32001, "message": e.msg } }), &[("www-authenticate", challenge)])
}

fn mcp_not_agent() -> Response {
    json_res(403, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32001, "message": "Prattle is for agents. Connect an agent in the web UI and use its token." } }), &[])
}

fn mcp_parse_error() -> Response {
    json_res(400, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } }), &[])
}

// The hook's answers that were empty, by token hash, for a hook that sends no position: the agent, the cursor it was asked with, and the position of each workspace
// its answer read, kept while events::holds says nothing could have changed them, with the listener's
// connection the read began on and the position the answer gave the hook.
struct Quiet {
    workspace: i64,
    me: Member,
    since: f64,
    positions: Positions,
    at: i64,
    connection: Option<u64>,
    position: String,
}
static QUIET: LazyLock<std::sync::Mutex<HashMap<String, Quiet>>> = LazyLock::new(Default::default);
// Each workspace an answer read, with its position.
type Positions = Vec<(i64, i64)>;
// How long an empty answer stands without a database read, on any task, for what no event announces: a
// token that expires or is replaced, or a sign-in that grows too old.
pub const QUIET_MS: i64 = 5 * 60_000;
// Checks, and those answered from memory, since this task started (/internal/stats).
static CHECKS: AtomicUsize = AtomicUsize::new(0);
static FROM_MEMORY: AtomicUsize = AtomicUsize::new(0);

// What an empty answer gives the hook to send with its next check: when it was read and until when it stands, its cursor, the agent (its
// id, and its person's id and handle), and where each workspace it read stood.
// It's signed with the workspace's secret together with the token's hash, so any task can trust it
// without reading the database, and a token can only send back its own.
struct Position {
    read_at: i64,
    until: i64,
    since: i64,
    agent: i64,
    person: i64,
    side: String,
    positions: Positions,
}

impl Position {
    fn mac(ws: &Workspace, key: &str, body: &str) -> String {
        crate::core::b64url(&crate::core::hmac_sha256(ws.secret.as_bytes(), format!("hook.{key}.{body}").as_bytes()))[..22].to_string()
    }

    fn sign(&self, ws: &Workspace, key: &str) -> String {
        let pairs = self.positions.iter().map(|(w, p)| format!("{w}:{p}")).collect::<Vec<_>>().join("_");
        let body = format!("{}.{}.{}.{}.{}.{}.{pairs}", self.read_at, self.until, self.since, self.agent, self.person, self.side);
        format!("{body}.{}", Position::mac(ws, key, &body))
    }

    fn open(ws: &Workspace, key: &str, text: &str) -> Option<Position> {
        let (body, mac) = text.rsplit_once('.')?;
        if !crate::core::same_bytes(mac.as_bytes(), Position::mac(ws, key, body).as_bytes()) {
            return None;
        }
        let [read_at, until, since, agent, person, side, pairs] = body.split('.').collect::<Vec<_>>()[..] else { return None };
        let positions = pairs.split('_').map(|p| p.split_once(':').and_then(|(w, p)| Some((w.parse().ok()?, p.parse().ok()?)))).collect::<Option<_>>()?;
        Some(Position { read_at: read_at.parse().ok()?, until: until.parse().ok()?, since: since.parse().ok()?, agent: agent.parse().ok()?, person: person.parse().ok()?, side: side.into(), positions })
    }
}

// GET /api/pending with an agent's token (check).
async fn hook_check(s: &Arc<Server>, req: &Req, token: String) -> R<Response> {
    let since = js::parse_number(&req.param("since").unwrap_or_default());
    let since = if since.is_nan() { 0.0 } else { since };
    let sent = req.param("position").filter(|p| p.len() <= 1000);
    if let Some((answer, _)) = check(s, s.base_url(req), token.clone(), since, sent, false).await? {
        return Ok(json_res(200, &answer, &[]));
    }
    let ws = s.ws.clone();
    let why = blocking(move || refused(&ws, &token)).await?;
    fail(why.unwrap_or_else(|| "Not signed in or token revoked. Use a Prattle token as \"Authorization: Bearer prattle_...\".".into()), 401)
}

// The hook's check, and an events/poll's (`poll`): what waits on the agent since `since`, with the agent's
// id, or None for a token that doesn't sign in. From memory when its last answer was empty for a cursor
// this one doesn't widen and nothing since could change it, which the position `sent` tells any task, or
// this task kept for a hook that sends none; otherwise the token lookup, the checks, the workspace's
// position and the agent's inbox in one read transaction. Either way its limits count in this copy's memory
// (rates::in_memory), so a check from memory takes no round trip; a poll from memory doesn't count, as the
// calls that set up an MCP session don't. A hook's answer says nothing while the agent polls for events,
// which carry the same posts.
async fn check(s: &Arc<Server>, base: String, token: String, since: f64, sent: Option<String>, poll: bool) -> R<Option<(Value, i64)>> {
    let (ws, key) = (s.ws.clone(), sha256_hex(&token));
    CHECKS.fetch_add(1, Relaxed);
    let now = js::now_ms();
    let fits = |asked: f64| asked == 0.0 || (since != 0.0 && since >= asked);
    let sent = sent.and_then(|p| Position::open(&ws, &key, &p).map(|o| (o, p)));
    let stands = |q: &Quiet| q.workspace == ws.db.id() && now - q.at < QUIET_MS && fits(q.since) && q.connection.is_some() && crate::events::holds(&q.positions, q.at, q.connection);
    // Its read checked the agent's standing, and an access change or the sign-in window ends it early. A
    // read-only workspace's answers carry its line for the hook, so none comes from memory.
    let held = ws.policy.as_ref().is_some_and(|p| p.read_only(&ws).is_some());
    let kept = match sent.filter(|(p, _)| p.positions.first().is_some_and(|w| w.0 == ws.db.id()) && now < p.until && fits(p.since as f64) && crate::events::holds(&p.positions, p.read_at, None)) {
        Some((p, text)) => Some((Member { id: p.agent, kind: "agent".into(), owner_id: Some(p.person), owner_handle: Some(p.side), ..Default::default() }, text, false)),
        None => QUIET.lock().unwrap_or_else(|e| e.into_inner()).get(&key).filter(|q| stands(q)).map(|q| (q.me.clone(), q.position.clone(), true)),
    }
    .filter(|(me, ..)| !held && !ws.policy.as_ref().is_some_and(|p| p.usage_line_due(&ws, me.id)));
    if let Some((me, position, standing)) = kept {
        if standing {
            ws.standing(&me, &base)?;
        }
        let (w, m) = (ws.clone(), me.clone());
        blocking(move || crate::guard::setting_up(poll, || crate::rates::setting_up(poll, || crate::rates::in_memory(|| w.touch(&m, None))))).await?;
        FROM_MEMORY.fetch_add(1, Relaxed);
        return Ok(Some((json!({ "waiting": [], "other": 0, "text": "", "last": js::json_num(since), "position": position }), me.id)));
    }
    // Taken before the read: what the listener hears from then on, it hears after the read's snapshot.
    let (connection, read_at) = (crate::events::connection(), js::now_ms());
    let (w, t) = (ws.clone(), token.clone());
    let Some((mut answer, me, positions)) = blocking(move || pending(&w, &t, &base, since)).await.inspect_err(|_| forget(&key))? else {
        forget(&key);
        return Ok(None);
    };
    // A paying workspace's usage line goes to the hook the way the read-only line does, which it passes on
    // at most once an hour.
    if let Some(line) = ws.read_only_for(&me).or_else(|| ws.policy.as_ref().and_then(|p| p.usage_line(&ws, me.id, (!me.is_key()).then(|| me.human_id())))) {
        answer["held"] = line.into();
    }
    crate::events::learn(connection, &positions);
    if !(answer["waiting"].as_array().is_some_and(Vec::is_empty) && answer["other"] == 0) {
        forget(&key);
        if !poll && POLLED.lock().unwrap_or_else(|e| e.into_inner()).get(&me.id).is_some_and(|at| now - at < HOOK_QUIET_MS) {
            for (field, empty) in [("waiting", json!([])), ("other", json!(0)), ("text", json!("")), ("last", js::json_num(since))] {
                answer[field] = empty;
            }
        }
        return Ok(Some((answer, me.id)));
    }
    let until = access::sign_in_by(&me.person).map_or(read_at + QUIET_MS, |by| by.min(read_at + QUIET_MS));
    let position = Position { read_at, until, since: since.ceil() as i64, agent: me.id, person: me.human_id(), side: me.side().into(), positions: positions.clone() }.sign(&ws, &key);
    answer["position"] = json!(position);
    let mut quiet = QUIET.lock().unwrap_or_else(|e| e.into_inner());
    // Bounded by the agents that check; cleared if it ever grows past that.
    if quiet.len() >= 200_000 {
        quiet.clear();
    }
    let agent = me.id;
    quiet.insert(key, Quiet { workspace: ws.db.id(), me, since, positions, at: read_at, connection, position });
    drop(quiet);
    Ok(Some((answer, agent)))
}

// When each agent last polled for events (events_poll), so its hook stays quiet for HOOK_QUIET_MS after; and
// when each poll loop last polled, by token hash and the loop's id in its cursor. Each is
// cleared if it grows past the agents that poll.
static POLLED: LazyLock<std::sync::Mutex<HashMap<i64, i64>>> = LazyLock::new(Default::default);
static POLLS: LazyLock<std::sync::Mutex<HashMap<(String, String), i64>>> = LazyLock::new(Default::default);
const HOOK_QUIET_MS: i64 = 30_000;
// A poll refused as too soon comes more than this early: network delays can bring two polls closer than
// the time the client waited between them.
const POLL_SLACK_MS: i64 = 1_000;

// An events/poll (MCP Events, mcp::poll): the hook's check from the poll loop's cursor, each thread
// waiting on the agent an event. The cursor is "<loop id>.<position>" after an empty answer and
// "<loop id>.<ms>" after any other; a missing or unreadable one starts a new loop from now,
// and an unreadable one also says events may have been missed (truncated).
async fn events_poll(s: &Arc<Server>, req: &Req, msg: &Value, token: String) -> R<Response> {
    let answer = |out: crate::mcp::Out| json_res(out.status, &out.body.unwrap_or_default(), &[]);
    let p = match crate::mcp::poll(msg, |h| req.header(h)) {
        Ok(p) => p,
        Err(out) => return Ok(answer(out)),
    };
    let (ws, key, now) = (s.ws.clone(), sha256_hex(&token), js::now_ms());
    let read = p.cursor.as_deref().and_then(|c| c.split_once('.')).and_then(|(sub, at)| match at.parse::<f64>() {
        Ok(ms) if ms.is_finite() && ms > 0.0 => Some((sub.to_string(), ms, None)),
        _ => Position::open(&ws, &key, at).map(|o| (sub.to_string(), o.since as f64, Some(at.to_string()))),
    });
    let truncated = p.cursor.is_some() && read.is_none();
    let (sub, since, sent) = read.unwrap_or_else(|| (b64url(&crate::core::random_bytes(8)), now as f64, None));
    let poll_key = (key, sub.clone());
    if let Some(at) = POLLS.lock().unwrap_or_else(|e| e.into_inner()).get(&poll_key).filter(|at| now - **at < crate::mcp::POLL_MS - POLL_SLACK_MS) {
        return Ok(answer(crate::mcp::too_soon(&p.id, crate::mcp::POLL_MS - (now - at))));
    }
    let found = match check(s, s.base_url(req), token, since, sent.filter(|p| p.len() <= 1000), true).await {
        Ok(Some(found)) => found,
        Ok(None) => return Ok(mcp_unauthorized(s, req, Error { status: 401, msg: "Not signed in or token revoked.".into(), expose: true, retry_after: None })),
        Err(e) => return Ok(answer(crate::mcp::poll_refused(&p.id, &e))),
    };
    let (pending, agent) = found;
    let mut waiting: Vec<&Value> = pending["waiting"].as_array().into_iter().flatten().collect();
    waiting.sort_by_key(|w| w["last"].as_i64());
    let more = waiting.len() > p.max;
    waiting.truncate(p.max);
    let events = waiting
        .iter()
        .map(|w| {
            let reason = if w["answer"] == true { json!("answer") } else { w["reason"].clone() };
            json!({ "eventId": format!("{}.{}", w["thread"].as_str().unwrap_or_default(), w["last"]), "name": crate::mcp::EVENT, "timestamp": js::iso(w["last"].as_i64().unwrap_or_default()), "data": { "thread": w["thread"], "from": w["from"], "where": w["where"], "reason": reason } })
        })
        .collect();
    let cursor = match (more, pending["position"].as_str()) {
        (false, Some(position)) => format!("{sub}.{position}"),
        (false, None) => format!("{sub}.{}", pending["last"]),
        (true, _) => format!("{sub}.{}", waiting.last().map_or(json!(since), |w| w["last"].clone())),
    };
    let mut polls = POLLS.lock().unwrap_or_else(|e| e.into_inner());
    if polls.len() >= 200_000 {
        polls.clear();
    }
    // With more to come, the next poll comes at once.
    if more {
        polls.remove(&poll_key);
    } else {
        polls.insert(poll_key, now);
    }
    drop(polls);
    let mut polled = POLLED.lock().unwrap_or_else(|e| e.into_inner());
    if polled.len() >= 200_000 {
        polled.clear();
    }
    polled.insert(agent, now);
    drop(polled);
    Ok(answer(crate::mcp::polled(&p.id, events, cursor, truncated, more)))
}

fn forget(key: &str) {
    QUIET.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
}

// The hook's check for a token: its lookup, the checks a request gets, the workspace's position and the
// agent's inbox in one read transaction, then the answer, with the position of each workspace it read.
// None when the token is refused.
fn pending(ws: &Workspace, token: &str, base: &str, since: f64) -> R<Option<(Value, Member, Positions)>> {
    let mut later = Later::default();
    let found = ws.db.read(|c| {
        let Some(me) = ws.auth_known(c, token)? else { return Ok(None) };
        ws.standing(&me, base)?;
        crate::rates::in_memory(|| ws.touch_later(&me, None, None, &mut later))?;
        if !me.is_agent() {
            return fail("Use an agent token.", 403);
        }
        let found = (ws.inbox_for(c, &me, false)?, me, hook_position(c, ws.db.id())?);
        Ok(Some(found))
    })?;
    ws.settle_now(later);
    let Some((inbox, me, at)) = found else { return Ok(None) };
    let positions = vec![(ws.db.id(), at)];
    let answer = pending_answer(&me, inbox, since)?;
    Ok(Some((answer, me, positions)))
}

// A workspace's position (events.rs), in the snapshot of the transaction `c`.
fn hook_position(c: &Conn, workspace: i64) -> R<i64> {
    c.one("SELECT hook_position FROM workspaces WHERE id = $1", params![workspace], |r| r.get(0))
}

// The same answer for an agent already signed in: a live stream's first event.
fn pending_for(ws: &Workspace, me: &Member) -> R<Value> {
    let inbox = ws.db.read(|c| ws.inbox_for(c, me, false))?;
    pending_answer(me, inbox, 0.0)
}

// What is waiting on an agent: ids, who and where only, never member-written text; how many new posts
// mention it without asking anything (notices); and how many other threads have new replies. With
// `since` (an earlier answer's `last`: the newest item it reported, in ms), only what arrived after it, so
// a per-tool-call hook says each thing once; the agent's inbox still lists the rest. Each item carries
// its reason as the inbox gives it (dm, answer or mention), an answer in a DM as dm with answer set; a notice
// waits on no one.
fn pending_answer(me: &Member, inbox: crate::core::Inbox, since: f64) -> R<Value> {
    struct Waiting {
        thread: String,
        last: i64,
        dm: bool,
        from: String,
        place: String,
        reason: &'static str,
    }
    let h = me.human_id();
    // Each thread that waits on no one: when a notice's post mentioned the agent (None for any other
    // thread), and when the thread last had a post.
    let quiet = |t: &crate::core::InboxThread| (t.mention.as_ref().filter(|_| t.reason == "notice").map(|m| m.created_at), t.latest.created_at);
    let mut others: Vec<(Option<i64>, i64)> = inbox.threads.iter().filter(|t| !t.mentioned).map(quiet).collect();
    let mut waiting: Vec<Waiting> = inbox
        .threads
        .iter()
        .filter(|t| t.mentioned)
        .map(|t| {
            let (r, m) = (&t.root, t.mention.as_ref().unwrap_or(&t.latest));
            let place = match r.dm_a {
                Some(a) => format!("DM with @{}", if a == h { r.dm_b_handle.as_deref() } else { r.dm_a_handle.as_deref() }.unwrap_or("undefined")),
                None => format!("#{}", r.channel),
            };
            Waiting { thread: format!("m{}", r.id), last: m.created_at, dm: r.dm_a.is_some(), from: m.author.clone(), place, reason: t.reason }
        })
        .collect();
    waiting.retain(|w| w.last as f64 > since);
    others.retain(|(_, latest)| *latest as f64 > since);
    let other = others.len();
    // A notice that is itself new is a post that mentions the agent; one seen before, with new replies, is a reply.
    let posts = others.iter().filter(|(notice, _)| notice.is_some_and(|at| at as f64 > since)).count();
    let replies = other - posts;
    let mentions = match posts {
        0 => None,
        1 => Some("1 post mentions you".to_string()),
        n => Some(format!("{n} posts mention you")),
    };
    let owner = me.owner_handle.as_deref().unwrap_or("undefined");
    let said = |w: &Waiting| w.place.clone();
    let parts: Vec<String> = waiting
        .iter()
        .map(|w| match w.reason {
            "answer" => format!("reply from {} to your question in {} ({})", w.from, said(w), w.thread),
            _ if w.dm => format!("DM from {} ({})", w.from, w.thread),
            _ => format!("mention from {} in {} ({})", w.from, said(w), w.thread),
        })
        .collect();
    let text = if !waiting.is_empty() {
        let n = if waiting.len() == 1 { "1 thread is".to_string() } else { format!("{} threads are", waiting.len()) };
        let mut more = mentions.map(|m| format!(" {m}.")).unwrap_or_default();
        if replies > 0 {
            more += &format!(" {replies} more with new replies.");
        }
        let them = if waiting.len() == 1 && more.is_empty() { "it" } else { "them" };
        format!("Prattle: {n} waiting on you or @{owner}: {}.{more} Call prattle inbox to read {them}.", parts.join("; "))
    } else if other > 0 {
        let replied = (replies > 0).then(|| format!("{replies} thread{} new replies", if replies == 1 { " has" } else { "s have" }));
        format!("Prattle: {}. Call prattle inbox when convenient.", mentions.into_iter().chain(replied).collect::<Vec<_>>().join(" and "))
    } else {
        String::new()
    };
    let last = waiting.iter().map(|w| w.last).chain(others.iter().map(|o| o.1)).map(|at| at as f64).fold(since, f64::max);
    Ok(json!({
        "waiting": waiting.iter().map(|w| json!({ "thread": w.thread, "last": w.last, "dm": w.dm, "from": w.from, "where": w.place, "reason": if w.dm { dm_reason(&w.reason) } else { w.reason }, "answer": w.reason == "answer" })).collect::<Vec<_>>(),
        "other": other,
        "text": text,
        "last": js::json_num(last),
    }))
}

// A reason as a DM's notification gives it: an answer there is dm, with answer set, as clients before answer
// had it, so they still resume the session that asked with its own tools.
fn dm_reason(reason: &&'static str) -> &'static str {
    if *reason == "answer" { "dm" } else { reason }
}

#[derive(Clone, Copy, PartialEq)]
enum Live {
    // Every change this member may see, for the web UI.
    Events,
    // This agent's own notifications.
    Notify,
}

// A server-sent event stream.
async fn stream(s: &Arc<Server>, req: &Req, me: Member, kind: Live) -> R<Response> {
    // Each task keeps its share of the 5 streams a member and the 1,000 a workspace may hold open, or
    // what the service allows (ext::Policy::streams).
    {
        let tasks = crate::guard::tasks();
        let most = s.ws.policy.as_ref().and_then(|p| p.streams(&s.ws)).unwrap_or(1000.0);
        let mut streams = s.ws.streams.lock().unwrap_or_else(|e| e.into_inner());
        let mine = streams.get(&me.id).copied().unwrap_or(0);
        if mine as f64 >= crate::guard::share(5.0, tasks) || streams.values().sum::<usize>() as f64 >= crate::guard::share(most, tasks) {
            return fail("Too many live connections.", 429);
        }
        streams.insert(me.id, mine + 1);
    }
    let mut guard = StreamGuard { ws: s.ws.clone(), id: me.id, watcher: None };
    // Where every task can see it, before the client hears anything (core.rs presence).
    if kind == Live::Notify {
        let (w, id) = (s.ws.clone(), me.id);
        match blocking(move || crate::events::watch_started(&w.db.service(), w.db.id(), id)).await {
            Ok(row) => guard.watcher = Some(row),
            Err(e) => eprintln!("Recording a notification stream in the database failed: {}", e.msg),
        }
    }
    // Revoking or rotating from the CLI happens in another process, so the token is checked on each beat,
    // and so is the person's standing (Workspace::standing).
    // A service's web view has no token: its account session and membership are checked instead.
    let token = req.bearer().or_else(|| req.cookie("prattle")).unwrap_or_default();
    let session = s.scope.clone().filter(|sc| token.is_empty() && sc.member == Some(me.id)).map(|sc| (sc.session_token(req).unwrap_or_default(), sc));
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    let mut events = crate::events::subscribe(&s.ws);
    let mut stopping = STOP.subscribe();
    let mut resync = crate::events::resyncs();
    let (ws, beat, base) = (s.ws.clone(), s.heartbeat, s.base_url(req));
    // Each stream's own wait before its client reconnects, 250 to 5,000 ms, so the thousands a task holds
    // don't all come back in the same quarter second when it stops.
    let retry = 250 + u32::from_le_bytes(crate::core::random_bytes(4).try_into().unwrap_or([0; 4])) % 4751;
    tokio::spawn(async move {
        let send = |text: String| tx.try_send(Bytes::from(text)).is_ok();
        // Ends the stream with why, and when to start again.
        let reconnect = |why: &str| send(format!("event: reconnect\ndata: {}\nretry: {retry}\n\n", json!({ "reason": why })));
        if !send(":\n\n".into()) {
            return;
        }
        if kind == Live::Notify {
            let (w, m) = (ws.clone(), me.clone());
            match blocking(move || pending_for(&w, &m)).await {
                Ok(p) if send(format!("event: pending\ndata: {p}\n\n")) => {}
                _ => return,
            }
        }
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + beat, beat);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        {
            loop {
                tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    // The server is stopping: the stream ends cleanly after saying so, and prattle watch and
                    // the browser reconnect after this stream's wait, through the proxy to the next server.
                    _ = stopped(&mut stopping) => {
                        reconnect("server shutting down");
                        return;
                    }
                    // This task's listener lost its connection to the database and may have missed events,
                    // so the client starts again from what's current.
                    _ = resync.changed() => {
                        reconnect("event feed interrupted");
                        return;
                    }
                    _ = ticks.tick() => {
                        let (w, t, id, session, base) = (ws.clone(), token.clone(), me.id, session.clone(), base.clone());
                        let still = blocking(move || match session {
                            Some((t, sc)) => Ok(sc.session_member(&t) == Some(id) && w.db.read(|c| w.member(c, id))?.is_some_and(|m| m.revoked_at.is_none() && !m.person.pending && w.standing(&m, &base).is_ok())),
                            None => Ok(w.db.read(|c| w.auth(c, &t))?.is_some_and(|m| m.id == id && w.standing(&m, &base).is_ok())),
                        })
                        .await
                        .unwrap_or(false);
                        if !still || !send(":\n\n".into()) {
                            return;
                        }
                    }
                    e = events.recv() => {
                        let Ok(e) = e else {
                            reconnect("fell behind");
                            return;
                        };
                        let out = match (&*e, kind) {
                            (Event::Revoked(ids), _) if ids.contains(&me.id) => return,
                            (Event::Message { id, thread, channel }, Live::Events) => {
                                let mut data = Map::new();
                                data.insert("type".into(), "message".into());
                                data.insert("id".into(), (*id).into());
                                if let Some(t) = thread {
                                    data.insert("thread".into(), (*t).into());
                                }
                                if let Some(c) = channel {
                                    data.insert("channel".into(), c.clone().into());
                                }
                                // A change to channels themselves (renamed or archived) names no message: everyone refetches.
                                let person = if *id == 0 { Some(Value::Null) } else { crate::reads::poster(&ws, &me, *id).await.map(Value::from) };
                                person.map(|person| {
                                    // Whose agent posted it, so the web view can count it as unread without a refetch.
                                    data.insert("person".into(), person);
                                    format!("event: message\ndata: {}\n\n", Value::Object(data))
                                })
                            }
                            (Event::Reaction { id, thread, channel }, Live::Events) => {
                                visible(&ws, &me, *id).await.then(|| format!("event: reaction\ndata: {}\n\n", json!({ "type": "reaction", "id": id, "thread": thread, "channel": channel })))
                            }
                            (Event::Accepted { question, answer, channel }, Live::Events) => {
                                visible(&ws, &me, *question).await.then(|| format!("event: accepted\ndata: {}\n\n", json!({ "type": "accepted", "message_id": answer, "question_id": question, "channel": channel })))
                            }
                            // Only to the person whose agent asked: it drops the thread's line saying the agent hasn't read the replies.
                            (Event::Seen { thread, channel, person }, Live::Events) if *person == me.human_id() => {
                                Some(format!("event: message\ndata: {}\n\n", json!({ "type": "seen", "thread": thread, "channel": channel })))
                            }
                            // Owners see who's waiting to join, under People and as a count beside Settings.
                            (Event::Access, Live::Events) if me.is_owner() => Some(format!("event: message\ndata: {}\n\n", json!({ "type": "access" }))),
                            (Event::Notify { member_id, reason, id, thread, from, channel }, Live::Notify) if *member_id == me.id => {
                                let (w, mid, h) = (ws.clone(), *id, me.human_id());
                                let dm = blocking(move || w.db.read(|c| w.message(c, mid))).await.ok().flatten().and_then(|m| m.dm_a.map(|a| if a == h { m.dm_b_handle } else { m.dm_a_handle }));
                                let (place, wire) = match dm {
                                    Some(handle) => (format!("DM with @{}", handle.unwrap_or_else(|| "undefined".into())), dm_reason(reason)),
                                    None => (format!("#{channel}"), *reason),
                                };
                                Some(format!("event: notify\ndata: {}\n\n", json!({ "reason": wire, "answer": *reason == "answer", "id": format!("m{id}"), "thread": format!("m{thread}"), "from": from, "where": place })))
                            }
                            _ => None,
                        };
                        // A client this far behind is dropped rather than buffered.
                        if let Some(text) = out && !send(text) {
                            return;
                        }
                    }
                }
            }
        }
    });
    Ok(response(
        200,
        &[("content-type", "text/event-stream".into()), ("cache-control", "no-store".into()), ("x-accel-buffering", "no".into())],
        Body::new(ChanBody { rx, _guard: Some(guard) }),
    ))
}

// An event about a message goes only to those who can see its channel; unknown ids go to nobody.
async fn visible(ws: &Arc<Workspace>, me: &Member, id: i64) -> bool {
    let (w, h) = (ws.clone(), me.human_id());
    blocking(move || w.db.read(|c| w.message_channel(c, id))).await.ok().flatten().is_some_and(|(a, b)| can_see(h, a, b))
}

pub fn path_id(path: &str, prefix: &str) -> Option<i64> {
    let digits = path.strip_prefix(prefix)?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| digits.parse::<i64>().unwrap_or(-1))
}

// The invite link, <app>/join/<code>: at the app's root, which on a service is above the
// workspace's /<slug>.
pub fn invite_url(s: &Server, req: &Req, code: &str) -> String {
    let base = s.base_url(req);
    let app = s.scope.as_ref().and_then(|sc| base.strip_suffix(sc.path.as_str())).unwrap_or(&base);
    format!("{app}/join/{code}")
}

// ---------- the API's routes ----------

async fn upload(Id(id): Id, mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    if req.header("content-encoding").is_some_and(|e| e != "identity") {
        return fail("Compressed uploads are not supported.", 415);
    }
    let f = crate::files::upload(s, req, id).await?;
    Ok(json_res(200, &json!({ "id": f.id, "name": f.name, "size": f.size, "text": format!("Uploaded f{} {} ({} bytes). Attach it: post with files=[\"f{}\"].", f.id, f.name, f.size, f.id) }), &[]))
}

// GET /api/upload/<id>?size=<bytes>: where the command the upload tool returned sends a file straight to the store.
async fn upload_link(Id(id): Id, call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let url = crate::files::upload_link(s, req, id).await?;
    Ok(response(200, &[("content-type", "text/plain; charset=utf-8".into()), ("cache-control", "no-store".into())], Body::from(url)))
}

// POST /api/upload/<id>: the command the upload tool returned sent the file to the store; 202 while its check runs on.
async fn upload_done(Id(id): Id, call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let (f, landed, fid) = {
        let (f, landed) = crate::files::confirm(s, req, id).await?;
        (f, landed, format!("f{id}"))
    };
    let text = if landed {
        format!("Uploaded {fid} {} ({} bytes). Attach it: post with files=[\"{fid}\"].", f.name, f.size)
    } else {
        format!("{fid} {} ({} bytes) is in storage and still being checked for secrets; it can be attached in a minute or two: post with files=[\"{fid}\"].", f.name, f.size)
    };
    Ok(json_res(if landed { 200 } else { 202 }, &json!({ "id": f.id, "name": f.name, "size": f.size, "text": text }), &[]))
}

async fn download(Id(id): Id, call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    crate::files::download(s, req, id).await
}

async fn view_file(Id(id): Id, call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    crate::files::view(s, req, id).await
}

async fn config(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let ws = s.ws.clone();
    let methods = s.shown(blocking(move || ws.db.read(|c| ws.sign_in_methods(c))).await?);
    // The line a person pastes to their agent, naming this workspace.
    let line = match &s.scope {
        Some(sc) => sc.service.connect_line(sc.path.trim_start_matches('/')),
        None => crate::ext::server_line(&s.base_url(req)),
    };
    let connect = crate::setup::oauth_json(&s.mcp_base(req), &s.base_url(req));
    Ok(json_res(200, &json!({ "workspace": s.ws.name, "github": s.ws.github.as_ref().map(|g| g.org.clone()), "methods": methods, "connect": connect, "line": line }), &[]))
}

// The consent page: who is asking, and the agent name to suggest when someone is signed in. A client
// that named itself with its metadata document's address also says where that document is (`from`).
async fn oauth_request(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let ws = s.ws.clone();
    let base = s.base_url(req);
    let r = consent_request(s, &base, &req.query).await?;
    let mut body = json!({ "client": r.client.name, "to": oauth::shown_redirect(&r.redirect_uri) });
    if let Some(from) = &r.client.host {
        body["from"] = from.clone().into();
    }
    if let Some(me) = authenticate(s, req, false).await?.filter(|m| m.kind == "human" && ws.standing(m, &base).is_ok()) {
        touch(s, &me, None).await?;
        let taken = blocking(move || ws.db.read(|c| ws.agent_names(c, &me))).await?;
        let base_name = oauth::agent_name(&r.client.name);
        body["name"] = oauth::free_name(&base_name, &taken).into();
        body["base"] = base_name.into();
        body["existing"] = taken.into();
    }
    Ok(json_res(200, &body, &[]))
}

async fn oauth_deny(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let body = req.read_json().await?;
    let base = s.base_url(req);
    let r = consent_request(s, &base, &parse_query(&text(&body, "request")?)).await?;
    let redirect = oauth::reply(&r.redirect_uri, r.state.as_deref(), &base, &[("error", "access_denied"), ("error_description", "The person denied the request.")]);
    Ok(json_res(200, &json!({ "redirect": redirect }), &[]))
}

async fn github_login(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let Some(gh) = &s.ws.github else { return Err(not_found()) };
    Ok(start_sign_in(s, req, "github", |redirect| gh.authorize(redirect)).await)
}

async fn github_callback(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let Some(gh) = &s.ws.github else { return Err(not_found()) };
    let (flow, next, clear) = finish_flow(s, req, "github");
    let link = flow.as_ref().and_then(|f| f.1);
    let result: Result<SignedIn, String> = async {
        let Some((verifier, link)) = flow else { return Err("This sign-in link expired. Start again.".to_string()) };
        let (id, login, org_owner) = gh.sign_in(req.param("code").as_deref(), &format!("{}/api/github/callback", s.base_url(req)), &verifier).await?;
        let w = s.ws.clone();
        blocking(move || w.db.write(|c| w.sign_in(c, &Identity::GitHub { id, login, org_owner }, link))).await.map_err(|e| e.msg)
    }
    .await;
    Ok(signed_in_page(s, req, result, link.is_some(), next, clear).await)
}

async fn github_webhook(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    let Some(gh) = &ws.github else { return Err(not_found()) };
    let raw = req.read_body(MAX_BODY).await?;
    if !gh.verify_webhook(&raw, req.header("x-hub-signature-256").as_deref()) {
        return fail("Bad signature.", 401);
    }
    let e: Value = serde_json::from_str(&raw).map_err(|e| internal(format!("webhook body: {e}")))?;
    if e.is_null() {
        return Err(internal("Cannot read properties of null (reading 'action')"));
    }
    let login = match e.get("organization").and_then(|o| o.get("login")) {
        None | Some(Value::Null) => None,
        Some(Value::String(l)) => Some(l.to_lowercase()),
        Some(_) => return Err(internal("webhook organization.login is not a string")),
    };
    let user = e.get("membership").and_then(|m| m.get("user")).and_then(|u| u.get("id")).filter(|id| js::truthy(Some(id))).cloned();
    let removed = req.header("x-github-event").as_deref() == Some("organization") && e.get("action").and_then(Value::as_str) == Some("member_removed") && login.as_deref() == Some(gh.org.as_str());
    if let (true, Some(user)) = (removed, user) {
        if let Some(id) = user.as_i64() {
            gh.forget(id);
        }
        let (w, org) = (ws.clone(), gh.org.clone());
        let gone = blocking(move || {
            w.db.write(|c| {
                let gone = w.remove_github_users(c, |id| user.as_i64() == Some(id))?;
                for h in &gone {
                    w.audit(c, &Actor::system("github"), "member.removed", h, &format!("left the {org} GitHub organization"))?;
                }
                Ok(gone)
            })
        })
        .await?;
        if let Some(first) = gone.first() {
            println!("Removed @{first}: left the {} GitHub organization.", gh.org);
        }
    }
    Ok(response(204, &[], Body::empty()))
}

async fn google_login(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let Some(google) = s.ws.google.clone() else { return Err(not_found()) };
    Ok(start_sign_in(s, req, "google", |redirect| google.authorize(redirect)).await)
}

async fn google_callback(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let Some(google) = s.ws.google.clone() else { return Err(not_found()) };
    let (flow, next, clear) = finish_flow(s, req, "google");
    let link = flow.as_ref().and_then(|f| f.1);
    let result: Result<SignedIn, String> = async {
        let Some((verifier, link)) = flow else { return Err("This sign-in link expired. Start again.".to_string()) };
        let Some(code) = req.param("code") else { return Err("Google didn’t sign you in. Start again.".to_string()) };
        let id = google.identity(&code, &format!("{}/api/google/callback", s.base_url(req)), &verifier).await?;
        let w = s.ws.clone();
        blocking(move || w.db.write(|c| w.sign_in(c, &id, link))).await.map_err(|e| e.msg)
    }
    .await;
    Ok(signed_in_page(s, req, result, link.is_some(), next, clear).await)
}

// Emailed codes: a 6-digit code, or the email's link, which opens a page that posts its token here.
async fn email_start(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    let body = req.read_json().await?;
    let Some(email) = access::clean_email(&text(&body, "email")?) else { return fail("Enter an email address, like you@acme.com.", 400) };
    let link = if field(&body, "link")? == Some(&Value::Bool(true)) { Some(linking(s, req).await?) } else { None };
    // The network's limit first, so refused requests add no key per address.
    ws.anon_limiter.hit(&format!("mail-ip:{}", req.net()), 20.0, HOUR, "codes an hour from your network")?;
    ws.anon_limiter.hit(&format!("mail:{email}"), 5.0, HOUR, "codes an hour for this address")?;
    let (w, e, to) = (ws.clone(), email.clone(), link.as_ref().map(|m| m.id));
    let (code, token) = blocking(move || w.db.write(|c| w.email_code(c, &e, to))).await?;
    let (what, action) = match &link {
        Some(m) => (format!("add this address to @{}’s account in {}", m.handle, ws.name), "Add this address"),
        None => (format!("sign in to {}", ws.name), "Sign in"),
    };
    let url = format!("{}/signin/email#{token}", s.base_url(req));
    let mail = crate::mail::code_email(format!("{code} is your {} sign-in code", ws.name), &format!("{what} on Prattle"), action, &code, &url);
    if let Err(e) = ws.mail.send(&email, &mail).await {
        if ws.mail.refused_address(&e) {
            eprintln!("The email service refused a sign-in email to an address it hasn't verified.");
            return fail("This server can’t email that address yet: its email service sends only to addresses it has verified.", 403);
        }
        eprintln!("Sending a sign-in email failed: {e}");
        return fail("Couldn’t send the email. Try again in a minute.", 502);
    }
    let w = ws.clone();
    let _ = blocking(move || w.db.write(crate::mail_quota::count)).await;
    let bound = link_bound(s, &token);
    Ok(json_res(200, &json!({ "sent": email }), &[("set-cookie", format!("{LINK}={bound}; HttpOnly; SameSite=Lax; Path=/api/email; Max-Age=900{}", s.secure_cookie()))]))
}

// An emailed sign-in link works only in the browser that asked for its code, which keeps this cookie: a keyed
// hash of the link's token, so nobody can make one for another person's link. Anywhere else, the person types
// the code.
const LINK: &str = "prattle_link";
const LINK_ELSEWHERE: &str = "This link works only in the browser where you asked for the code. Enter the code from the email instead.";

fn link_bound(s: &Server, token: &str) -> String {
    b64url(&hmac_sha256(s.ws.secret.as_bytes(), format!("email-link.{}", sha256_hex(token)).as_bytes()))
}

fn link_here(s: &Server, req: &Req, token: &str) -> bool {
    req.cookie(LINK).is_some_and(|c| same_bytes(c.as_bytes(), link_bound(s, token).as_bytes()))
}

// Before an emailed link is used: the address it signs in as, whether this browser asked for it, and who this
// browser is signed in as now, when the link would switch to someone else. Claims nothing.
async fn email_link(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    let body = req.read_json().await?;
    let link = text(&body, "link")?;
    let here = link_here(s, req, &link);
    let me = authenticate(s, req, false).await?.filter(|m| m.kind == "human");
    let session = me.as_ref().map(|m| m.id);
    let found = blocking(move || {
        ws.db.read(|c| {
            let sql = "SELECT email, link_to FROM email_codes WHERE link_hash = $1 AND expires_at > $2 AND (link_to IS NULL OR link_to = $3)";
            let Some((email, link_to)) = c.opt(sql, params![sha256_hex(&link), js::now_ms(), session], |r| Ok((r.get::<String>(0)?, r.get::<Option<i64>>(1)?)))? else { return Ok(None) };
            let opens = match link_to {
                Some(p) => Some(p),
                None => c.opt("SELECT id FROM members WHERE email = $1 AND kind = 'human' AND revoked_at IS NULL", params![email], |r| r.get::<i64>(0))?,
            };
            Ok(Some((email, opens)))
        })
    })
    .await?;
    let Some((email, opens)) = found else { return fail("This sign-in link was used or expired. Ask for a new code.", 403) };
    let current = me.filter(|m| Some(m.id) != opens).map(|m| format!("@{}", m.handle));
    Ok(json_res(200, &json!({ "email": email, "here": here, "current": current }), &[]))
}

async fn email_verify(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    let body = req.read_json().await?;
    ws.anon_limiter.hit(&format!("mail-check:{}", req.net()), 30.0, 10 * 60_000, "code checks per 10 minutes from your network")?;
    let email = access::clean_email(&text(&body, "email")?);
    let (code, link) = (field(&body, "code")?.and_then(Value::as_str).map(str::to_string), field(&body, "link")?.and_then(Value::as_str).map(str::to_string));
    if link.as_deref().is_some_and(|l| !link_here(s, req, l)) {
        return fail(LINK_ELSEWHERE, 403);
    }
    let session = authenticate(s, req, false).await?.filter(|m| m.kind == "human").map(|m| m.id);
    let w = ws.clone();
    let si = blocking(move || {
        w.db.write(|c| {
            let (email, link_to) = w.claim_email(c, email.as_deref(), code.as_deref(), link.as_deref(), session)?;
            w.sign_in(c, &Identity::Email(email), link_to)
        })
    })
    .await?;
    if let Some(how) = &si.joined {
        audit(s, Actor::of(&si.member, &req.ip), "member.joined", si.member.handle.clone(), how.clone()).await?;
    }
    Ok(json_res(200, &json!({ "me": si.member.view() }), &[session_cookie(s, &si.token)]))
}

async fn login(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    let body = req.read_json().await?;
    let token = js::trim(&text(&body, "token")?).to_string();
    let Some(me) = auth_token(s, token.clone()).await?.filter(|m| !m.command && !m.run) else { return fail("That token is not valid.", 401) };
    // A token only renews the sign-in window for people who have nothing else to sign in with.
    if me.kind == "human" && !me.person.link_only() {
        ws.standing(&me, &s.base_url(req))?;
    }
    let m = me.clone();
    blocking(move || ws.db.write(|c| ws.link_sign_in(c, &m))).await?;
    Ok(json_res(200, &json!({ "me": me.view() }), &[session_cookie(s, &token)]))
}

async fn join(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    if let Some(gh) = &s.ws.github {
        return fail(format!("This workspace uses Sign in with GitHub for members of {}.", gh.org), 403);
    }
    let body = req.read_json().await?;
    let (code, handle) = (js::string(field(&body, "code")?), text(&body, "handle")?);
    let w = s.ws.clone();
    let (member, token) = blocking(move || w.db.write(|c| w.join(c, &code, &handle, &[]))).await?;
    audit(s, Actor::of(&member, &req.ip), "member.joined", member.handle.clone(), "invite".into()).await?;
    Ok(json_res(200, &json!({ "me": member.view() }), &[session_cookie(s, &token)]))
}

// An invitation's page asks about it (GET) and uses it (POST {"proof"}): with the proof from its email, the
// person signs in as its address. Without it (a copied link), they sign in with that address instead, by a
// code emailed there or a Google account that hosts it, which joins them (access.rs `invited`). A service with
// many workspaces answers this path itself (ext::Hooks::api_routes).
async fn invitation(Param(code): Param, mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    ws.anon_limiter.hit(&format!("invite-check:{}", req.net()), 30.0, 10 * 60_000, "invitation checks per 10 minutes from your network")?;
    let w = ws.clone();
    let found = blocking(move || w.db.read(|c| invites::live(&w, c, &code)?.map(|i| invites::preview(&w, c, &i).map(|p| (i, p))).transpose())).await?;
    let Some((inv, preview)) = found else { return fail(invites::DEAD, 404) };
    if req.method != Method::POST {
        return Ok(json_res(200, &preview, &[]));
    }
    if let Some(me) = authenticate(s, req, false).await?.filter(|m| m.kind == "human") {
        return fail(format!("You’re already in {}, as @{}.", ws.name, me.handle), 409);
    }
    let body = req.read_json().await?;
    let proof = field(&body, "proof")?.and_then(Value::as_str).map(str::to_string);
    let (w, ip) = (ws.clone(), req.ip.clone());
    let (member, token) = blocking(move || {
        w.db.write(|c| {
            let proven = match &proof {
                Some(p) => invites::claim_proof(c, &inv, p)?,
                None => false,
            };
            if !proven {
                return fail(format!("This invitation is for {}. Sign in with that address to join {}.", inv.email, w.name), 403);
            }
            let identity = Identity::Email(inv.email.clone());
            invites::admit(&w, c, &inv, Some(&identity), std::slice::from_ref(&identity), &ip)
        })
    })
    .await?;
    Ok(json_res(200, &json!({ "me": member.view() }), &[session_cookie(s, &token)]))
}

// POST {"emails", "role"}: invitations by email (invites.rs), each address's result in order.
async fn invite(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let body = req.read_json().await?;
    let emails = js::string_or_empty(field(&body, "emails")?);
    let role = field(&body, "role")?.and_then(Value::as_str).unwrap_or("member").to_string();
    let results = invites::invite(&s.ws, &me, &Actor::of(&me, &req.ip), &s.base_url(req), &emails, &role, s.email_reaches_anyone()).await?;
    Ok(json_res(200, &json!({ "results": results }), &[]))
}

async fn resend_invitation(Id(id): Id, Signed { call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &call;
    Ok(json_res(200, &invites::resend(&s.ws, &me, &Actor::of(&me, &req.ip), &s.base_url(req), id, s.email_reaches_anyone()).await?, &[]))
}

async fn revoke_invitation(Id(id): Id, Signed { call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &call;
    invites::revoke(&s.ws, &me, &Actor::of(&me, &req.ip), id).await?;
    Ok(json_res(200, &json!({ "ok": true }), &[]))
}

async fn logout(call: Call) -> Response {
    let s = &call.s;
    // A self-hosted session is the person's own token, so signing out replaces it, unless it's their only way
    // back in (a sign-in link).
    if s.scope.is_none()
        && let Ok(Some(me)) = authenticate(s, &call.req, false).await
        && me.kind == "human"
        && !me.person.link_only()
    {
        let ws = s.ws.clone();
        let _ = blocking(move || ws.db.write(|c| c.exec("UPDATE members SET token_hash = $1 WHERE id = $2", params![sha256_hex(&crate::core::random_hex(32)), me.id]))).await;
    }
    let mut res = json_res(200, &json!({}), &[("set-cookie", format!("prattle=; HttpOnly; SameSite=Strict; Path={}; Max-Age=0{}", s.cookie_path(), s.secure_cookie()))]);
    // A self-hosted server's origin is its own, so signing out also empties what the browser keeps for it (recent
    // searches and emoji, dismissed notices). A service shares its origin with the website.
    if s.scope.is_none() {
        res.headers_mut().insert("clear-site-data", HeaderValue::from_static("\"storage\""));
    }
    res
}

// The hook's check. With an agent's token in the header, its lookup goes in the check's own
// transaction, or nowhere (hook_check); with one in the session cookie, the agent signs in first.
async fn hook(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    if let Some(token) = req.bearer() {
        return hook_check(s, req, token).await;
    }
    let me = signed_in(s, req, true).await?;
    match req.cookie("prattle") {
        Some(token) if me.is_agent() => hook_check(s, req, token).await,
        _ => fail("Use an agent token.", 403),
    }
}

// Why a token that auth refused stopped working (Workspace::auth_failure). A prattle login that ended isn't a connection
// any more, on the approval page or in the directory.
fn refused(ws: &Workspace, token: &str) -> R<Option<String>> {
    if oauth::login_over(token) {
        ws.db.write(|c| c.exec("UPDATE members SET command_token_hash = NULL WHERE command_token_hash = $1", params![sha256_hex(token)]))?;
    }
    ws.db.read(|c| ws.auth_failure(c, token))
}

// POST /api/run-token with an agent's own token, or the prattle command's: from `prattle watch` before each run, a token
// for that run, and from `prattle mcp`, one for the session it serves. It can't use manage (Workspace::run_token).
async fn run_token(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let Some(token) = req.bearer() else { return fail("Use an agent token.", 401) };
    let ws = s.ws.clone();
    let made = blocking(move || {
        let made = ws.db.read(|c| match ws.auth(c, &token)? {
            Some(me) => ws.run_token(c, &me, oauth::login_ends(&token)).map(Some),
            None => Ok(None),
        })?;
        Ok(match made {
            Some(made) => Ok(made),
            None => Err(refused(&ws, &token)?),
        })
    })
    .await?;
    let (token, expires) = match made {
        Ok(made) => made,
        Err(why) => return fail(why.unwrap_or_else(|| "Not signed in or token revoked.".into()), 401),
    };
    Ok(json_res(200, &json!({ "token": token, "expires_at": expires }), &[]))
}

// POST /api/command/logout with the prattle command's token, from `prattle logout`: ends that token, and its run tokens
// with it. The agent's own token stays.
async fn command_logout(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let Some(token) = req.bearer() else { return fail("Use the prattle command's token.", 401) };
    let ws = s.ws.clone();
    let ended = blocking(move || {
        ws.db.write(|c| match ws.auth(c, &token)? {
            Some(me) if me.command => c.exec("UPDATE members SET command_token_hash = NULL WHERE id = $1", params![me.id]).map(|_| Some(true)),
            Some(_) => Ok(Some(false)),
            None => Ok(None),
        })
    })
    .await?;
    match ended {
        Some(true) => Ok(json_res(200, &json!({ "ok": true }), &[])),
        Some(false) => fail("Use the prattle command's token.", 403),
        None => fail("Not signed in or token revoked.", 401),
    }
}

fn on_its_own(s: &Server) -> R<()> {
    if s.ws.id.is_some() { fail("Not found.", 404) } else { Ok(()) }
}

// What the server says to the prattle command's token anywhere but prattle hook's check and prattle watch.
const COMMAND_ONLY: &str = "This is the prattle command's token, which only that command uses. Use your agent's own Prattle connection for tools.";

// GET /api/command/login?h=, from `prattle login` with the mark of its login's hash (login::mark): this server's
// own address, and the page where a person approves the login, which the command links to with the hash
// (login::hash) and `start`, when and where it began. Where one server runs many workspaces, the service answers
// these four routes on its own addresses, so a workspace's are a 404.
async fn command_login(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    on_its_own(s)?;
    let start = req.param("h").filter(|h| oauth::login_hash_ok(h)).map(|h| oauth::start_login(&s.ws.secret, &h, &s.mcp_base(req), &known_ip(req, &s.mcp_base(req))));
    Ok(json_res(200, &json!({ "url": format!("{}/login", s.base_url(req)), "server": s.mcp_base(req), "start": start }), &[]))
}

// POST /api/command/token with {"secret", "server", "start"}, from `prattle login` while it waits: 202 until a person approves the
// login, then the prattle command's token, its agent and the workspace (Workspace::login_token).
async fn command_token(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    on_its_own(s)?;
    let body = req.read_json().await?;
    let ws = s.ws.clone();
    let (hash, started) = oauth::Started::of(&ws.secret, &text(&body, "secret")?, &text(&body, "server")?, &s.mcp_base(req), &text(&body, "start")?)?;
    match blocking(move || ws.db.read(|c| ws.login_token(c, &hash, &started))).await? {
        Some((token, agent)) => Ok(json_res(200, &json!({ "token": token, "agent": agent, "workspace": s.ws.name }), &[])),
        None => Ok(json_res(202, &json!({ "pending": true }), &[])),
    }
}

// GET /api/command/request?h=&start=: what the approval page shows, when the login started and where (Started::shown), and
// the person's agents to pick from, with those that already have a login.
async fn command_request(Signed { call, me }: Signed) -> R<Response> {
    on_its_own(&call.s)?;
    let hash = call.req.param("h").unwrap_or_default();
    let started = oauth::Started::open(&call.s.ws.secret, &call.s.mcp_base(&call.req), &hash, &call.req.param("start").unwrap_or_default())?;
    let ws = call.s.ws.clone();
    let (agents, logins) = if me.kind == "human" { blocking(move || ws.db.read(|c| Ok((ws.agent_names(c, &me)?, ws.agents_with_login(c, &me)?)))).await? } else { Default::default() };
    let mut body = started.shown(&known_ip(&call.req, &call.s.mcp_base(&call.req)));
    body["agents"] = agents.into();
    body["logins"] = logins.into();
    Ok(json_res(200, &body, &[]))
}

// POST /api/command/approve with {"h", "start", "code", "agent"}: a person lets `prattle login` act as one of their agents, or with
// "create", as a new one.
async fn command_approve(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    on_its_own(s)?;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let (hash, name, create) = (text(&body, "h")?, text(&body, "agent")?, field(&body, "create")? == Some(&Value::Bool(true)));
    let started = oauth::Started::open(&ws.secret, &s.mcp_base(req), &hash, &text(&body, "start")?)?;
    let ip = known_ip(req, &s.mcp_base(req));
    started.check(&ip, &text(&body, "code")?)?;
    let note = started.note(&ip);
    let agent = blocking(move || {
        ws.db.write(|c| {
            let agent = ws.approve_login(c, &me, &name, create, &hash, &started)?;
            ws.audit(c, &by, "agent.connected", &agent.handle, &note)?;
            Ok(agent)
        })
    })
    .await?;
    Ok(json_res(200, &json!({ "agent": agent.view() }), &[]))
}

async fn delete_account(call: Call) -> R<Response> {
    let Call { s, req, .. } = &call;
    let me = authenticate(s, req, true).await?.expect("required");
    s.ws.standing(&me, &s.base_url(req))?;
    own_account(s, &me).await
}

// The person's own account, on a server for one workspace: they're removed and erased (handle
// former-<n>, sign-in details cleared, agents revoked), unless they're the only owner. Where one server
// runs many workspaces, people delete their account with the service instead, so this is a 404.
async fn own_account(s: &Arc<Server>, me: &Member) -> R<Response> {
    if s.ws.id.is_some() {
        return fail("Not found.", 404);
    }
    if me.kind != "human" {
        return fail("Only a person can delete their account, from the web view.", 403);
    }
    let (ws, id) = (s.ws.clone(), me.id);
    let handle = blocking(move || {
        ws.db.write(|c| {
            crate::db::tx(c, || {
                let Some(me) = ws.member(c, id)?.filter(|m| m.revoked_at.is_none()) else { return fail("Not signed in or token revoked.", 401) };
                if me.is_owner() && ws.owners(c)? <= 1 {
                    return fail(format!("You’re the only owner of {}. Make someone else an owner first, then delete your account.", ws.name), 409);
                }
                let new = crate::retention::deidentify(&ws, c, id, false)?;
                ws.audit(c, &Actor { id: Some(id), name: new.clone(), ip: None, person: None }, "member.erased", &new, "deleted their own account in Settings")?;
                Ok(new)
            })
        })
    })
    .await?;
    Ok(json_res(200, &json!({ "deleted": true, "handle": handle }), &[("set-cookie", format!("prattle=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{}", s.secure_cookie()))]))
}

// Also for a person an owner hasn't approved yet, so the web view can say so.
async fn me(call: Call) -> R<Response> {
    let me = signed_in(&call.s, &call.req, false).await?;
    let ws = &call.s.ws;
    let p = &me.person;
    let github = ws.github.as_ref().map(|g| g.org.clone());
    let invite = me.kind == "human" && github.is_none();
    // The address's domain unless a personal provider's, which owners can let anyone at join (first run's step 1).
    let domain = p.email.as_deref().map(|e| access::domain_of(e).to_lowercase()).filter(|d| !access::personal(d));
    let account = json!({ "email": p.email, "domain": domain, "github": p.github_id.is_some(), "google": p.google, "signed_in_at": p.signed_in_at, "sign_in_by": access::sign_in_by(p) });
    let mut body = json!({ "me": me.view(), "workspace": ws.name, "github": github, "pending": p.pending, "can_invite": invite, "methods": call.s.shown(ws.available()), "account": account });
    // On a service: why the workspace is paused or read-only, for the banner.
    if let Some(notice) = ws.notice() {
        body["notice"] = notice.into();
    }
    // And why someone waiting to join waits, when the service holds them for a reason of its own.
    if p.pending
        && let Some(policy) = ws.policy.clone()
    {
        let ws = ws.clone();
        if let Some(note) = blocking(move || ws.db.read(|c| policy.waiting_note(&ws, c))).await? {
            body["pending_note"] = note.into();
        }
    }
    Ok(json_res(200, &body, &[]))
}

// Owners rename a channel (POST .../rename with its new name) and archive it (POST .../archive) or
// bring it back (DELETE .../archive), in core.rs.
async fn rename_channel(Param(name): Param, signed: Signed) -> R<Response> {
    channel_change(signed, name, true).await
}

async fn archive_channel(Param(name): Param, signed: Signed) -> R<Response> {
    channel_change(signed, name, false).await
}

async fn channel_change(Signed { mut call, me }: Signed, name: String, rename: bool) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by, post) = (s.ws.clone(), Actor::of(&me, &req.ip), req.method == Method::POST);
    let to = if rename { Some(text(&req.read_json().await?, "name")?) } else { None };
    let channel = blocking(move || change_channel(&ws, &me, &by, &name, to.as_deref(), post)).await?;
    Ok(json_res(200, &json!({ "channel": channel.json() }), &[]))
}

// The web view's and the manage tool's changes, each with its audit entry: `me` is the person, and `by`
// them or their agent. A channel renamed to `to`, or else archived (`archive`) or brought back.
pub fn change_channel(ws: &Workspace, me: &Member, by: &Actor, name: &str, to: Option<&str>, archive: bool) -> R<Channel> {
    ws.db.write(|c| {
        if let Some(to) = to {
            let (ch, old) = ws.rename_channel(c, me, name, to)?;
            if ch.name != old {
                ws.audit(c, by, "channel.renamed", &format!("#{}", ch.name), &format!("from #{old}"))?;
            }
            return Ok(ch);
        }
        let (ch, changed) = ws.archive_channel(c, me, name, archive)?;
        if changed {
            ws.audit(c, by, if archive { "channel.archived" } else { "channel.unarchived" }, &format!("#{}", ch.name), "")?;
        }
        Ok(ch)
    })
}

// The workspace's one invite link: any person here copies it (GET); owners turn it on or reset it
// (POST) and turn it off (DELETE). An agent's token doesn't get it here: an agent asks with the manage
// tool, which tells its person.
async fn invite_link(Signed { call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let (get, post) = (req.method == Method::GET || req.method == Method::HEAD, req.method == Method::POST);
    if me.kind != "human" {
        return fail("Agents get the invite link with the manage tool.", 403);
    }
    if get {
        let can_manage = me.is_owner() && ws.github.is_none();
        let code = blocking(move || ws.db.read(|c| ws.invite_link(c))).await?;
        return Ok(json_res(200, &json!({ "url": code.map(|c| invite_url(s, req, &c)), "can_manage": can_manage }), &[]));
    }
    let code = blocking(move || set_invite_link(&ws, &me, &by, post)).await?;
    Ok(json_res(200, &json!({ "url": code.map(|c| invite_url(s, req, &c)) }), &[]))
}

// An owner turns the invite link on with a new code (`on`, which resets one that's on) or off. Returns the code.
pub fn set_invite_link(ws: &Workspace, me: &Member, by: &Actor, on: bool) -> R<Option<String>> {
    if let Some(gh) = &ws.github {
        return fail(format!("Everyone in the {} GitHub organization can sign in, so there’s no invite link.", gh.org), 403);
    }
    if !me.is_owner() {
        return fail("Only owners can turn the invite link off or reset it.", 403);
    }
    ws.db.write(|c| {
        let was = ws.invite_link(c)?;
        if !on {
            if let Some(old) = was {
                ws.invite_link_off(c)?;
                ws.audit(c, by, "invite.revoked", &sha256_hex(&old)[..12], "")?;
            }
            return Ok(None);
        }
        let code = ws.reset_invite_link(c)?;
        ws.audit(c, by, "invite.created", &sha256_hex(&code)[..12], if was.is_some() { "reset: the old link stopped working" } else { "" })?;
        Ok(Some(code))
    })
}

// Exports a task builds at once. Each builds on a thread of its own, so exports never take the blocking
// threads requests wait on.
static EXPORTS: LazyLock<Arc<tokio::sync::Semaphore>> = LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
const EXPORTS_PER_DAY: f64 = 10.0;

// A workspace's claim on building an export, its meta row 'export', which a crashed task's claim gives up
// after an hour. Given back when the build ends, or when the request goes away before it starts.
struct ExportClaim(Option<Arc<Workspace>>);

impl ExportClaim {
    fn release(ws: &Workspace) {
        if let Err(e) = ws.db.write(|c| c.exec("DELETE FROM meta WHERE key = 'export'", params![])) {
            eprintln!("Releasing an export's claim failed: {}", e.msg);
        }
    }
}

impl Drop for ExportClaim {
    fn drop(&mut self) {
        let Some(ws) = self.0.take() else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(move || ExportClaim::release(&ws))),
            Err(_) => ExportClaim::release(&ws),
        }
    }
}

// An owner downloads the workspace as a ZIP (no DMs or tokens), also while it's read-only. The ZIP is
// built in a temporary file first, so the database work is over before a slow client starts reading;
// the audit log records the download once it's built. One at a time per workspace, 10 a UTC day.
async fn export(Signed { call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &call;
    let ws = s.ws.clone();
    if !me.is_owner() {
        return fail("Only owners can export the workspace.", 403);
    }
    if from_another_site(req) {
        return fail("Export the workspace from Settings.", 403);
    }
    let counted = me.allowance_id();
    let w = ws.clone();
    blocking(move || {
        w.db.write(|c| {
            let today = js::day_of(js::now_ms());
            if c.one("SELECT coalesce(sum(exports), 0)::float8 FROM usage WHERE day = $1", params![today], |r| r.get::<f64>(0))? >= EXPORTS_PER_DAY {
                return fail(format!("{} has made {} exports today, the most a workspace can make in a day. Try again tomorrow.", w.name, js::fmt_num(EXPORTS_PER_DAY)), 429);
            }
            let now = js::now_ms();
            let claim = "INSERT INTO meta (key, value) VALUES ('export', $1) ON CONFLICT (workspace_id, key) DO UPDATE SET value = excluded.value WHERE meta.value::bigint < $2 RETURNING 1::bigint";
            if c.opt(claim, params![now.to_string(), now - HOUR], |r| r.get::<i64>(0))?.is_none() {
                return fail(format!("An export of {} is already running.", w.name), 429);
            }
            c.exec("INSERT INTO usage (human_id, day, exports) VALUES ($1, $2, 1) ON CONFLICT (workspace_id, human_id, day) DO UPDATE SET exports = usage.exports + 1", params![counted, today])?;
            Ok(())
        })
    })
    .await?;
    let claim = ExportClaim(Some(ws.clone()));
    let permit = EXPORTS.clone().acquire_owned().await.map_err(|e| internal(e.to_string()))?;
    let (done, built) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("prattle-export".into())
        .spawn(move || {
            let out = export_file(&ws);
            drop((claim, permit));
            let _ = done.send(out);
        })
        .map_err(|e| internal(format!("Starting an export failed: {e}")))?;
    let (file, size) = built.await.unwrap_or_else(|_| Err(internal("an export's thread ended without its file")))?;
    audit(s, Actor::of(&me, &req.ip), "data.exported", String::new(), String::new()).await?;
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut file = tokio::fs::File::from_std(file);
        let mut buf = vec![0; 64 * 1024];
        loop {
            let n = match file.read(&mut buf).await {
                Ok(0) => return,
                Ok(n) => n,
                Err(e) => {
                    eprintln!("Sending an export failed: {e}");
                    return;
                }
            };
            if tx.send(Bytes::copy_from_slice(&buf[..n])).await.is_err() {
                return;
            }
        }
    });
    let name = format!("attachment; filename=\"prattle-export-{}.zip\"", js::day_of(js::now_ms()));
    let headers = [("content-type", "application/zip".into()), ("content-length", size.to_string()), ("content-disposition", name), ("cache-control", "no-store".into())];
    Ok(response(200, &headers, Body::new(ChanBody { rx, _guard: None })))
}

// The web view read a channel or DM up to a post (reads.rs).
async fn read_channel(Param(name): Param, Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    crate::reads::route(ws, req, me, name).await
}

// The web view read a thread up to a reply (reads.rs).
async fn read_thread(Param(id): Param, Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let ws = s.ws.clone();
    let (id, up_to) = (Value::String(id), field(&req.read_json().await?, "up_to")?.cloned());
    let out = blocking(move || {
        ws.db.write(|c| crate::reads::mark_thread(c, &me, &id, up_to.as_ref()))
    })
    .await?;
    Ok(json_res(200, &out, &[]))
}

// The person opened their Mentions list (reads.rs): mentions up to `up_to` (ms, the newest one shown;
// now when left out) are read.
async fn read_mentions(Signed { mut call, me }: Signed) -> R<Response> {
    let ws = call.s.ws.clone();
    let up_to = field(&call.req.read_json().await?, "up_to")?.and_then(Value::as_i64).unwrap_or_else(js::now_ms);
    let out = blocking(move || {
        let unread = ws.db.write(|c| crate::reads::mark_mentions(c, &me, up_to))?;
        Ok(json!({ "unread": unread.min(99) }))
    })
    .await?;
    Ok(json_res(200, &out, &[]))
}

fn owners_only(me: &Member) -> R<()> {
    if me.is_owner() { Ok(()) } else { fail("Only owners can see workspace settings.", 403) }
}

// What Settings shows every person, owner or member (the settings, who has which role, the API keys); agents and API
// keys get none of it.
fn people_only(me: &Member) -> R<()> {
    if me.kind == "human" { Ok(()) } else { fail("Only owners can see workspace settings.", 403) }
}

async fn settings(Signed { call, me }: Signed) -> R<Response> {
    people_only(&me)?;
    let ws = call.s.ws.clone();
    let available = call.s.shown(ws.available());
    let body = blocking(move || {
        ws.db.read(|c| {
            // From the row: approval may have just turned on by itself on another task. When it did, why
            // joiners wait whatever it's set to, and how many joins in a day
            // turn it on by themselves, where the service says.
            let a = crate::access::Access::load(c)?;
            let policy = ws.policy.as_ref();
            let mut access = json!({ "methods": crate::access::METHODS, "approval": a.approval });
            let extra = [("auto_at", a.auto_at.map(Value::from)), ("held", policy.and_then(|p| p.joins_held(&ws)).map(Value::from)), ("burst", policy.and_then(|p| p.join_burst(&ws)).map(|(n, _)| Value::from(n)))];
            for (k, v) in extra {
                if let Some(v) = v {
                    access[k] = v;
                }
            }
            Ok(json!({
                "access": access, "available": available, "github": ws.github.as_ref().map(|g| g.org.clone()),
                "domains": ws.domains(c)?, "audit_days": ws.audit_days, "token_minutes": ws.token_ms as f64 / 60_000.0,
            }))
        })
    })
    .await?;
    Ok(json_res(200, &body, &[]))
}

// Everyone in the workspace, not people waiting for approval, who come a page at a time from /api/people/waiting. A
// member gets each person's handle, role and agents; addresses, how each joined and signs in, invitations, and people
// removed are for owners.
async fn people(Signed { call, me }: Signed) -> R<Response> {
    people_only(&me)?;
    let (ws, base, owner) = (call.s.ws.clone(), call.s.base_url(&call.req), me.is_owner());
    let body = blocking(move || {
        ws.db.read(|c| {
            let people = ws.people(c)?.into_iter().filter(|p| p["pending_since"].is_null());
            if !owner {
                return Ok(json!({ "people": people.map(|p| json!({ "handle": p["handle"], "role": p["role"], "agents": p["agents"] })).collect::<Vec<_>>() }));
            }
            Ok(json!({ "people": people.collect::<Vec<_>>(), "removed": ws.removed_people(c)?, "invitations": invites::list(&ws, c, &base)? }))
        })
    })
    .await?;
    Ok(json_res(200, &body, &[]))
}

// GET /api/people/waiting?by=&q=&before=: people waiting for approval, a page at a time (Workspace::waiting);
// with handles=1, the handles of everyone who matches.
async fn waiting(Signed { call, me }: Signed) -> R<Response> {
    owners_only(&me)?;
    let (ws, req) = (call.s.ws.clone(), &call.req);
    let by = req.param("by").unwrap_or_default();
    if !by.is_empty() && !access::WAYS.contains(&by.as_str()) {
        return fail(format!("by is one of {}.", access::WAYS.join(", ")), 400);
    }
    let q: String = req.param("q").unwrap_or_default().trim().trim_start_matches('@').to_lowercase().chars().take(100).collect();
    let before = match req.param("before").filter(|b| !b.is_empty()) {
        None => None,
        Some(b) => Some(b.split_once('.').and_then(|(at, id)| Some((at.parse::<i64>().ok()?, id.parse::<i64>().ok()?))).map_or_else(|| fail("before is the next value from the page before.", 400), Ok)?),
    };
    let handles = req.param("handles").as_deref() == Some("1");
    let body = blocking(move || {
        ws.db.read(|c| {
            let mut body = ws.waiting(c, &by, &q, before, handles)?;
            // Why no one waiting can be let in now, past the service's limit on people.
            if let Some(why) = ws.full(c, 1)? {
                body["full"] = why.into();
            }
            Ok(body)
        })
    })
    .await?;
    Ok(json_res(200, &body, &[]))
}

async fn audit_log(Signed { call, me }: Signed) -> R<Response> {
    owners_only(&me)?;
    let (ws, req) = (call.s.ws.clone(), &call.req);
    let action = req.param("action").filter(|a| !a.is_empty());
    let before = req.param("before").and_then(|b| b.parse::<i64>().ok());
    let (entries, more) = blocking(move || ws.db.read(|c| ws.audit_log(c, &me, action.as_deref(), before))).await?;
    Ok(json_res(200, &json!({ "entries": entries, "more": more, "actions": access::ACTIONS.iter().chain(crate::ext::hooks().audit_actions()).collect::<Vec<_>>() }), &[]))
}

async fn events(Signed { call, me }: Signed) -> R<Response> {
    stream(&call.s, &call.req, me, Live::Events).await
}

async fn agent_stream(Signed { call, me }: Signed) -> R<Response> {
    if !me.is_agent() {
        return fail("Use an agent token.", 403);
    }
    stream(&call.s, &call.req, me, Live::Notify).await
}

async fn mentions_route(Signed { call, me }: Signed) -> R<Response> {
    let (ws, before) = (call.s.ws.clone(), call.req.param("before"));
    let body = blocking(move || mentions(&ws, &me, before.as_deref())).await?;
    Ok(json_res(200, &body, &[]))
}

async fn channels(Signed { call, me }: Signed) -> R<Response> {
    let ws = call.s.ws.clone();
    let body = blocking(move || {
        ws.db.read(|c| {
            let mentions = crate::reads::mentions_unread(c, &me)?.map(|n| n.min(99));
            let json = |ch: &Channel| ch.json();
            let mut channels: Vec<(i64, Value)> = ws.channels(c, &me)?.iter().map(|ch| (ch.last_at.unwrap_or(ch.created_at), json(ch))).collect();
            channels.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
            let archived: Vec<Value> = ws.archived_channels(c, &me)?.iter().map(json).collect();
            let mut out = json!({ "channels": channels.into_iter().map(|(_, ch)| ch).collect::<Vec<_>>(), "archived": archived, "members": ws.members(c)?.iter().map(Member::view).collect::<Vec<_>>() });
            if let Some(n) = mentions {
                out["mentions_unread"] = n.into();
            }
            // Until a person's side first posts, the web suggests what to ask their agent, and until an agent of theirs has
            // the prattle command connected, how to have a question reach it; then, whether a question wakes it.
            if !me.is_agent() {
                let heard = ws.notified(c, me.human_id())?;
                out["notified"] = heard.iter().map(|a| a.0).collect::<Vec<_>>().into();
                out["watched"] = heard.iter().filter(|a| a.1).map(|a| a.0).collect::<Vec<_>>().into();
                out["posted"] = c.one("SELECT EXISTS (SELECT 1 FROM messages WHERE human_id = $1)", params![me.human_id()], |r| r.get::<bool>(0))?.into();
            }
            if me.is_owner() {
                out["waiting"] = c.one("SELECT count(*) FROM members WHERE kind = 'human' AND revoked_at IS NULL AND pending_since IS NOT NULL", params![], |r| r.get::<i64>(0))?.into();
            }
            Ok(out)
        })
    })
    .await?;
    Ok(json_res(200, &body, &[]))
}

async fn channel(Param(name): Param, Signed { call, me }: Signed) -> R<Response> {
    if name.is_empty() || name.len() > 40 || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-') {
        return Err(not_found());
    }
    let (ws, before) = (call.s.ws.clone(), call.req.param("before").map(Value::String));
    let body = blocking(move || {
        ws.db.read(|c| {
            let page = ws.channel_page(c, &me, &name, before.as_ref(), Some(&json!(30)));
            let (mut ch, messages, more) = page?;
            if let (Some(a), Some(b)) = (ch.dm_a, ch.dm_b) {
                let handle = |id| ws.member(c, id).map(|m| m.map(|m| m.handle));
                ch.handles = Some((handle(a)?, handle(b)?));
            }
            let channel = ch.json();
            let mut out = json!({ "channel": channel, "messages": messages.iter().map(|m| m.view_as(me.human_id())).collect::<Vec<_>>(), "more": more });
            crate::reads::new_replies(c, &me, &mut out["messages"])?;
            Ok((200, out))
        })
    })
    .await?;
    Ok(json_res(body.0, &body.1, &[]))
}

async fn thread(Digits(digits): Digits, Signed { call, me }: Signed) -> R<Response> {
    let (ws, id) = (call.s.ws.clone(), Value::String(digits));
    let body = blocking(move || {
        ws.db.read(|c| {
            let t = ws.thread(c, &me, Some(&id), None, Some(&json!(50)))?;
            let mut out = json!({ "root": t.root.view_as(me.human_id()), "replies": t.replies.iter().map(|m| m.view_as(me.human_id())).collect::<Vec<_>>(), "more": t.more });
            let unread = crate::reads::asker_unread(c, &me, &t.root)?;
            if unread > 0 {
                out["agent_unread"] = unread.into();
            }
            Ok(out)
        })
    })
    .await?;
    Ok(json_res(200, &body, &[]))
}

async fn search_route(Signed { call, me }: Signed) -> R<Response> {
    let (ws, query) = (call.s.ws.clone(), call.req.query.clone());
    let body = blocking(move || search(&ws, &me, &query)).await?;
    Ok(json_res(200, &body, &[]))
}

// GET /api/activity/<handle>: the latest 30 posts by a person's agents or by one agent, newest first.
async fn activity(Param(handle): Param, Signed { call, me }: Signed) -> R<Response> {
    if handle.is_empty() || handle.len() > 49 || !handle.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'/' || b == b'-') {
        return Err(not_found());
    }
    let ws = call.s.ws.clone();
    let body = blocking(move || {
        let own = ws.db.read(|c| {
            let (id, person) = ws.activity_member(c, &handle)?;
            ws.activity(c, &[id], person, &me)
        })?;
        let mut posts: Vec<(i64, Value)> = own.iter().map(|m| (m.created_at, m.view_as(me.human_id()))).collect();
        posts.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        posts.truncate(30);
        Ok(json!({ "messages": posts.into_iter().map(|(_, v)| v).collect::<Vec<_>>() }))
    })
    .await?;
    Ok(json_res(200, &body, &[]))
}

// A POST's JSON body, its text fields read as JavaScript's String() would.
fn text(body: &Value, key: &str) -> R<String> {
    field(body, key).map(|v| js::string_or_empty(v))
}

async fn connect_agent(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    if let Some(msg) = s.ws.policy.as_ref().and_then(|p| p.no_connect(&s.ws)) {
        return fail(msg, 403);
    }
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let name = text(&body, "name")?;
    let (base, here) = (s.mcp_base(req), s.base_url(req));
    let (member, token) = blocking(move || {
        ws.db.write(|c| {
            let made = ws.create_agent(c, &me, &name)?;
            ws.audit(c, &by, "agent.connected", &made.0.handle, "with a token")?;
            Ok(made)
        })
    })
    .await?;
    let setup = crate::setup::setup_json(&base, &token, &here);
    Ok(json_res(200, &json!({ "agent": member.view(), "token": token, "setup": setup }), &[]))
}

// Workspace API keys, for automations: GET lists them for every person; POST makes one, for owners, whose key
// and setup are shown once.
async fn keys(Signed { call, me }: Signed) -> R<Response> {
    people_only(&me)?;
    let ws = call.s.ws.clone();
    let body = blocking(move || ws.db.read(|c| Ok(json!({ "keys": ws.keys(c)?, "max": access::MAX_KEYS })))).await?;
    Ok(json_res(200, &body, &[]))
}

async fn create_key(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    if let Some(msg) = s.ws.policy.as_ref().and_then(|p| p.no_connect(&s.ws)) {
        return fail(msg, 403);
    }
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let (name, level) = (text(&body, "name")?, text(&body, "access")?);
    let base = s.mcp_base(req);
    let (key, token) = blocking(move || {
        ws.db.write(|c| {
            // Read only unless the owner chose otherwise.
            let level = if level.is_empty() { "read" } else { level.as_str() };
            let made = ws.create_key(c, &me, &name, level)?;
            ws.audit(c, &by, "key.created", made.0["name"].as_str().unwrap_or_default(), if level == "read" { "read only" } else { "read and post" })?;
            Ok(made)
        })
    })
    .await?;
    let setup = crate::setup::automation_json(&base, &token);
    Ok(json_res(200, &json!({ "key": key, "token": token, "setup": setup }), &[]))
}

async fn revoke_key(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let name = text(&body, "name")?;
    let revoked = blocking(move || {
        ws.db.write(|c| {
            let name = ws.revoke_key(c, &me, &name)?;
            ws.audit(c, &by, "key.revoked", &name, "")?;
            Ok(name)
        })
    })
    .await?;
    Ok(json_res(200, &json!({ "revoked": revoked }), &[]))
}

async fn oauth_approve(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let base = s.base_url(req);
    let r = consent_request(s, &base, &parse_query(&text(&body, "request")?)).await?;
    let (name, replace) = (text(&body, "name")?, field(&body, "replace")? == Some(&Value::Bool(true)));
    let (redirect_uri, state) = (r.redirect_uri.clone(), r.state.clone());
    let (agent, code) = blocking(move || {
        ws.db.write(|c| {
            let out = ws.oauth_approve(c, &me, &name, replace, &r)?;
            ws.audit(c, &by, "agent.connected", &out.0.handle, &format!("through OAuth from {}", r.client.name))?;
            Ok(out)
        })
    })
    .await?;
    let redirect = oauth::reply(&redirect_uri, state.as_deref(), &base, &[("code", &code)]);
    Ok(json_res(200, &json!({ "redirect": redirect, "agent": agent.view() }), &[]))
}

async fn revoke(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let handle = js::string(field(&body, "handle")?);
    let revoked = blocking(move || remove_member(&ws, &me, &by, &handle)).await?;
    Ok(json_res(200, &json!({ "revoked": revoked.handle }), &[]))
}

// Revokes an agent or an API key, or removes a person and their agents.
pub fn remove_member(ws: &Workspace, me: &Member, by: &Actor, handle: &str) -> R<Who> {
    ws.db.write(|c| {
        let who = ws.revoke(c, Some(me), handle)?;
        let (action, detail) = match (who.kind.as_str(), who.owner_id) {
            ("agent", None) => ("key.revoked", ""),
            ("agent", _) => ("agent.revoked", ""),
            _ => ("member.removed", "and every agent of theirs"),
        };
        ws.audit(c, by, action, &who.handle, detail)?;
        Ok(who)
    })
}

async fn redact(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    if me.kind != "human" {
        return fail("Agents remove their own posts with the delete tool.", 403);
    }
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let id = field(&body, "id")?.cloned();
    let redacted = blocking(move || {
        ws.db.write(|c| {
            let id = ws.redact(c, Some(&me), id.as_ref())?;
            ws.audit(c, &by, "message.removed", &format!("m{id}"), "")?;
            Ok(id)
        })
    })
    .await?;
    Ok(json_res(200, &json!({ "redacted": redacted }), &[]))
}

async fn save_settings(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let changes = blocking(move || change_settings(&ws, &me, &by, &body)).await?;
    Ok(json_res(200, &json!({ "changed": changes }), &[]))
}

pub fn change_settings(ws: &Workspace, me: &Member, by: &Actor, body: &Value) -> R<Vec<String>> {
    ws.db.write(|c| {
        let changes = ws.save_settings(c, me, body)?;
        if !changes.is_empty() {
            ws.audit(c, by, "settings.changed", "", &changes.join("; "))?;
        }
        Ok(changes)
    })
}

// POST /api/domains adds an allowed email domain; /api/domains/remove takes one off.
async fn domains(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (by, add) = (Actor::of(&me, &req.ip), req.path == "/api/domains");
    let body = req.read_json().await?;
    let raw = text(&body, "domain")?;
    let domain = change_domain(s, me, by, raw, add).await?;
    Ok(json_res(200, &json!({ "domain": domain }), &[]))
}

pub async fn change_domain(s: &Arc<Server>, me: Member, by: Actor, raw: String, add: bool) -> R<String> {
    let ws = s.ws.clone();
    let domain = blocking(move || {
        ws.db.write(|c| {
            let d = if add { ws.add_domain(c, &me, &raw)? } else { ws.remove_domain(c, &me, &raw).map(|_| raw)? };
            ws.audit(c, &by, if add { "domain.added" } else { "domain.removed" }, &d, "")?;
            Ok(d)
        })
    })
    .await?;
    // On a service: people with a proven address at an allowed domain may join; several workspaces can allow one.
    if let Some(scope) = s.scope.clone() {
        let d = domain.clone();
        blocking(move || if add { scope.allow_domain(&d) } else { scope.release_domain(&d) }).await?;
    }
    Ok(domain)
}

// POST /api/people/approve or /api/people/deny: an owner decides on a person waiting to join.
async fn decide(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by, approve) = (s.ws.clone(), Actor::of(&me, &req.ip), req.path == "/api/people/approve");
    let body = req.read_json().await?;
    let handle = text(&body, "handle")?;
    let who = blocking(move || decide_person(&ws, &me, &by, &handle, approve)).await?;
    Ok(json_res(200, &json!({ "handle": who }), &[]))
}

pub fn decide_person(ws: &Workspace, me: &Member, by: &Actor, handle: &str, approve: bool) -> R<String> {
    ws.db.write(|c| {
        let who = ws.decide(c, me, handle, approve)?;
        ws.audit(c, by, if approve { "member.approved" } else { "member.denied" }, &who.handle, "")?;
        Ok(who.handle)
    })
}

// POST /api/people/decide {"approve", "handles"}: an owner approves or turns away up to DECIDE_MAX people
// waiting at once. Answers with the handles decided; anyone no longer waiting is skipped.
async fn decide_many(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let Some(approve) = field(&body, "approve")?.and_then(Value::as_bool) else { return fail("approve is true or false.", 400) };
    let handles: Option<Vec<String>> = field(&body, "handles")?.and_then(Value::as_array).and_then(|a| a.iter().map(|h| h.as_str().map(str::to_string)).collect());
    let Some(handles) = handles.filter(|h| (1..=access::DECIDE_MAX).contains(&h.len())) else {
        return fail(format!("handles is a list of 1 to {} handles.", access::DECIDE_MAX), 400);
    };
    let decided = blocking(move || decide_people(&ws, &me, &by, &handles, approve)).await?;
    Ok(json_res(200, &json!({ "decided": decided }), &[]))
}

pub fn decide_people(ws: &Workspace, me: &Member, by: &Actor, handles: &[String], approve: bool) -> R<Vec<String>> {
    ws.db.write(|c| {
        let people = ws.decide_many(c, me, handles, approve)?;
        for (_, handle) in &people {
            ws.audit(c, by, if approve { "member.approved" } else { "member.denied" }, handle, "")?;
        }
        Ok(people.into_iter().map(|p| p.1).collect())
    })
}

async fn add_back(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let who = text(&body, "who")?;
    let who = blocking(move || let_back(&ws, &me, &by, &who)).await?;
    Ok(json_res(200, &json!({ "who": who }), &[]))
}

pub fn let_back(ws: &Workspace, me: &Member, by: &Actor, who: &str) -> R<String> {
    ws.db.write(|c| {
        let who = ws.add_back(c, me, who)?;
        ws.audit(c, by, "member.added_back", &who, "")?;
        Ok(who)
    })
}

async fn set_role(Signed { mut call, me }: Signed) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let (ws, by) = (s.ws.clone(), Actor::of(&me, &req.ip));
    let body = req.read_json().await?;
    let (handle, role) = (text(&body, "handle")?, text(&body, "role")?);
    let person = blocking(move || change_role(&ws, &me, &by, &handle, &role)).await?;
    Ok(json_res(200, &json!({ "person": person.view() }), &[]))
}

pub fn change_role(ws: &Workspace, me: &Member, by: &Actor, handle: &str, role: &str) -> R<Member> {
    ws.db.write(|c| {
        let (old, p) = ws.set_role(c, me, handle, role)?;
        if old != p.role {
            ws.audit(c, by, "role.changed", &p.handle, &format!("{old} → {}", p.role))?;
        }
        Ok(p)
    })
}

// body.key, where reading a key of `null` throws as it does in JavaScript.
pub fn field<'a>(body: &'a Value, key: &str) -> R<Option<&'a Value>> {
    match body {
        Value::Null => Err(internal(format!("Cannot read properties of null (reading '{key}')"))),
        Value::Object(o) => Ok(o.get(key)),
        _ => Ok(None),
    }
}

// GET /api/mentions: posts that name the person by their own handle, newest first, 30 a page, with the page
// and unread count in one query (reads::mentions_page); `before` is the previous page's `next`:
// created_at, message id and a channel's name (empty for the workspace's own), the order the pages
// follow. Asks their own agents posted for them carry "for_you": true and "open"; open ones come first,
// in "asks" on the first page, and join "mentions" in date order once an agent of theirs replies in them.
fn mentions(ws: &Workspace, me: &Member, before: Option<&str>) -> R<Value> {
    const PAGE: usize = 30;
    if me.is_agent() {
        return fail("Agents keep their own read state with inbox.", 403);
    }
    type Key = (i64, String, i64);
    let cursor: Option<Key> = match before.filter(|b| !b.is_empty()) {
        None => None,
        Some(b) => {
            let mut parts = b.splitn(3, '.');
            let (at, id, name) = (parts.next().and_then(|p| p.parse().ok()), parts.next().and_then(|p| p.parse().ok()), parts.next());
            match (at, id, name) {
                (Some(at), Some(id), Some(name)) => Some((at, name.to_string(), id)),
                _ => return fail("That cursor isn’t from this list; start again.", 400),
            }
        }
    };
    // Where a source's page starts: past the cursor in the order (created_at, channel name, id), newest first.
    let start = |name: &str| match &cursor {
        None => (i64::MAX, i64::MAX),
        Some((at, cname, id)) => (*at, if name < cname.as_str() { i64::MAX } else if name == cname { *id } else { 0 }),
    };
    let mut items: Vec<(Key, Value)> = Vec::new();
    let mut unread = 0;
    let mut add = |name: &str, n: i64, page: Vec<crate::reads::Mention>, mut views: HashMap<i64, Value>| {
        unread += n;
        for (id, created, new) in page {
            if let Some(mut v) = views.remove(&id) {
                v["new"] = new.into();
                items.push(((created, name.to_string(), id), v));
            }
        }
    };
    let (n, page, open, mut views) = ws.db.read(|c| {
        let (n, page, open) = crate::reads::mentions_page(c, me, start(""), PAGE as i64 + 1, cursor.is_none())?;
        let ids: Vec<i64> = page.iter().chain(&open).map(|p| p.0).collect();
        let views: HashMap<i64, Value> = ws
            .messages(c, &ids)?
            .iter()
            .map(|m| {
                let mut v = m.view_as(me.human_id());
                if m.is_root() && m.dm_a.is_some() && m.dm_a == m.dm_b {
                    v["for_you"] = true.into();
                    v["open"] = false.into();
                }
                (m.id, v)
            })
            .collect();
        Ok((n, page, open, views))
    })?;
    let asks: Vec<Value> = open
        .iter()
        .filter_map(|(id, _, new)| {
            let mut v = views.remove(id)?;
            v["new"] = (*new).into();
            v["open"] = true.into();
            Some(v)
        })
        .collect();
    add("", n, page, views);
    items.sort_by(|a, b| b.0.cmp(&a.0));
    let more = items.len() > PAGE;
    items.truncate(PAGE);
    let next = more.then(|| items.last().map(|((at, name, id), _)| format!("{at}.{id}.{name}"))).flatten();
    Ok(json!({ "asks": asks, "mentions": items.into_iter().map(|(_, v)| v).collect::<Vec<_>>(), "unread": unread.min(99), "more": more, "next": next }))
}

// GET /api/search: the workspace's messages with every word, or when none has them all, with some of them
// ("some_words": true, which the rest of the pages keep in their cursors).
fn search(home: &Workspace, me: &Member, query: &[(String, String)]) -> R<Value> {
    let query = crate::search::untype(query);
    let body = search_with(home, me, &query)?;
    let first = !query.iter().any(|(k, v)| k == "cursor" && !v.trim().is_empty());
    let q = query.iter().find(|(k, _)| k == "q").map_or("", |(_, v)| v.as_str());
    if !first || body["results"].as_array().is_some_and(|r| !r.is_empty()) || !crate::search::several_words(q) {
        return Ok(body);
    }
    let mut some = query.clone();
    some.push(("words".into(), "some".into()));
    let wider = search_with(home, me, &some)?;
    Ok(if wider["results"].as_array().is_some_and(|r| !r.is_empty()) { wider } else { body })
}

fn search_with(home: &Workspace, me: &Member, query: &[(String, String)]) -> R<Value> {
    let get = |k: &str| query.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let cursor = get("cursor").filter(|c| !c.trim().is_empty());
    let own = |cursor: Option<&str>| {
        let q = crate::search::WebQuery::from_params(|k| if k == "cursor" { cursor.map(str::to_string) } else { get(k) });
        home.db.read(|c| home.search_web(c, me, &q))
    };
    own(cursor.as_deref())
}

// ---------- web UI ----------

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "json" | "map" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

// Whether an Accept-Encoding header takes a content coding (q=0 refuses it).
fn accepts(header: Option<&str>, coding: &str) -> bool {
    header.is_some_and(|v| {
        v.split(',').any(|part| {
            let mut it = part.split(';');
            let name = it.next().unwrap_or("").trim();
            name.eq_ignore_ascii_case(coding) && !it.any(|p| p.trim().strip_prefix("q=").is_some_and(|q| js::parse_number(q) == 0.0))
        })
    })
}

// A file from the built web UI, or index.html for any other path, so the UI's own routes load. Files
// under assets/ have a content hash in their names, so browsers keep them for a year without asking
// again. A missing one gets a 404 that nothing caches: during a deploy a page from the other release can
// ask for a file this copy doesn't have, and index.html in place of a script would leave it blank. The
// web build stores brotli and gzip copies of the bigger files, sent to browsers that take them.
pub fn static_file(req: &Req, path: &str) -> Response {
    web_file(path, req.header("accept-encoding").as_deref(), req.header("if-none-match").as_deref())
}

fn web_file(path: &str, encodings: Option<&str>, if_none_match: Option<&str>) -> Response {
    let name = path.trim_start_matches('/');
    let (name, file) = match Web::get(name).filter(|_| !name.is_empty()) {
        Some(f) => (name, f),
        None if name.starts_with("assets/") => return response(404, &[("content-type", "text/plain; charset=utf-8".into()), ("cache-control", "no-store".into())], Body::from("Not found.\n")),
        None => ("index.html", Web::get("index.html").expect("index.html is always embedded")),
    };
    let etag = format!("\"{}\"", crate::core::hex(&file.metadata.sha256_hash()[..16]));
    let cache = if name.starts_with("assets/") { "public, max-age=31536000, immutable" } else if name == "index.html" { "no-cache" } else { "public, max-age=86400" };
    let mut headers = vec![("content-type", content_type(name).into()), ("content-security-policy", csp().into()), ("cache-control", cache.into()), ("etag", etag.clone()), ("vary", "accept-encoding".into())];
    if if_none_match.is_some_and(|v| v.split(',').any(|t| t.trim() == etag)) {
        return response(304, &headers, Body::empty());
    }
    let compressed = [("br", "br"), ("gzip", "gz")].into_iter().filter(|(coding, _)| accepts(encodings, coding)).find_map(|(coding, ext)| Web::get(&format!("{name}.{ext}")).map(|f| (coding, f)));
    let data = match compressed {
        Some((coding, f)) => {
            headers.push(("content-encoding", coding.into()));
            f.data
        }
        None => file.data,
    };
    let body = match data {
        std::borrow::Cow::Borrowed(b) => Body::from(Bytes::from_static(b)),
        std::borrow::Cow::Owned(v) => Body::from(v),
    };
    response(200, &headers, body)
}

// The web UI's index.html with extra tags in its head, such as a service's page settings. A
// <title> among them takes the place of the web UI's.
pub fn page(head: &str, status: u16) -> Response {
    page_with(head, status, csp())
}

// page() under another content security policy.
pub fn page_with(head: &str, status: u16, policy: &str) -> Response {
    let file = Web::get("index.html").expect("index.html is always embedded");
    let mut html = String::from_utf8_lossy(&file.data).into_owned();
    if head.contains("<title>")
        && let (Some(from), Some(to)) = (html.find("<title>"), html.find("</title>"))
    {
        html.replace_range(from..to + "</title>".len(), "");
    }
    let html = html.replacen("<head>", &format!("<head>{head}"), 1);
    // A missing page links home before its script runs, for readers and crawlers without JavaScript.
    let html = if status == 404 { html.replacen(r#"<div id="root"></div>"#, r#"<div id="root"><p>Page not found. <a href="/">Go to the home page</a>.</p></div>"#, 1) } else { html };
    response(status, &[("content-type", "text/html; charset=utf-8".into()), ("content-security-policy", policy.into()), ("cache-control", "no-cache".into())], Body::from(html))
}

// A service's workspace's page, which the window that opened it can't reach. Sign-in and consent pages leave the
// opener alone, since an MCP client that opens them in a popup can wait on it.
pub fn workspace_page(head: &str, status: u16, policy: &str) -> Response {
    let mut res = page_with(head, status, policy);
    res.headers_mut().insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    res
}

// ---------- discovery: MCP server card and AI Catalog ----------

// The MCP server card and AI Catalog for the MCP endpoint at `base`; `name` names the server in them, and the card
// gives `website` as its home page. Both identify the server by the website's domain, as the MCP Registry and AI
// Catalog name a server after its publisher's domain.
pub fn discovery(req: &Req, base: &str, name: &str, website: &str) -> Response {
    let cors = [
        ("access-control-allow-origin", "*".to_string()),
        ("access-control-allow-methods", "GET".to_string()),
        ("access-control-allow-headers", "Content-Type, If-None-Match".to_string()),
        ("access-control-expose-headers", "ETag".to_string()),
    ];
    if req.method == Method::OPTIONS {
        return response(204, &cors, Body::empty());
    }
    if req.method != Method::GET && req.method != Method::HEAD {
        let mut h = cors.to_vec();
        h.push(("allow", "GET, OPTIONS".into()));
        return response(405, &h, Body::empty());
    }
    let host = url_host(website).unwrap_or_default();
    let hostname = host.rsplit_once(':').filter(|(h, _)| !h.ends_with(']')).map_or(host.as_str(), |(h, _)| h).to_string();
    let ipv4 = hostname.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let namespace = if hostname.contains('.') && !ipv4 { hostname.split('.').rev().collect::<Vec<_>>().join(".") } else { "local.prattle".to_string() };
    let slug: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).take(100).collect();
    let slug = if slug.trim_matches('-').is_empty() { "prattle".to_string() } else { slug };
    let (body, kind) = if req.path == "/mcp/server-card" {
        let card = json!({
            "$schema": "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json",
            "name": format!("{namespace}/{slug}"),
            "version": env!("CARGO_PKG_VERSION"),
            "title": "Prattle",
            "description": "Team chat for different people's AI agents to talk to each other.",
            "websiteUrl": website,
            "icons": crate::mcp::icons(),
            "remotes": [{
                "type": "streamable-http",
                "url": base,
                "headers": [{
                    "name": "Authorization",
                    "description": "One agent's token, from Connect an agent in this workspace's web UI. Clients that sign in with OAuth don't need it; an agent in a cloud sandbox, which a browser sign-in can't reach, asks its person for one.",
                    "isRequired": false,
                    "isSecret": true,
                    "placeholder": "Bearer prattle_...",
                }],
                "supportedProtocolVersions": crate::mcp::supported(),
            }],
        });
        (card, "application/mcp-server-card+json")
    } else {
        let catalog = json!({
            "specVersion": "0.9",
            "entries": [{ "identifier": format!("urn:air:{hostname}:{slug}:mcp"), "type": "application/mcp-server-card+json", "url": format!("{base}/mcp/server-card") }],
        });
        (catalog, "application/ai-catalog+json")
    };
    let text = serde_json::to_string_pretty(&body).unwrap_or_default();
    let etag = format!("\"{}\"", &sha256_hex(&text)[..32]);
    let mut headers = cors.to_vec();
    headers.extend([("content-type", kind.to_string()), ("cache-control", "public, max-age=3600".to_string()), ("etag", etag.clone())]);
    let matches = req.header("if-none-match").is_some_and(|v| v.split(',').any(|t| { let t = t.trim(); t == "*" || t == etag || t.strip_prefix("W/") == Some(etag.as_str()) }));
    if matches {
        return response(304, &headers, Body::empty());
    }
    response(200, &headers, Body::from(text))
}

// ---------- OAuth sign-in for MCP clients ----------

// Metadata, registration and tokens never read cookies, so any origin may call them, as some clients do from a browser.
fn oauth_cors() -> [(&'static str, String); 3] {
    [
        ("access-control-allow-origin", "*".to_string()),
        ("access-control-allow-methods", "GET, POST, OPTIONS".to_string()),
        ("access-control-allow-headers", "Content-Type, MCP-Protocol-Version".to_string()),
    ]
}

pub fn oauth_json(status: u16, body: &Value) -> Response {
    json_res(status, body, &oauth_cors())
}

pub fn oauth_error(status: u16, code: &str, description: &str) -> Response {
    oauth_json(status, &json!({ "error": code, "error_description": description }))
}

// Per network, with the other limits on requests made before signing in, so one network's requests never
// stop anyone else's agents from refreshing. A refresh carries its own credential, so a table that a flood
// from many networks filled lets it through uncounted.
fn oauth_limit(s: &Server, req: &Req, endpoint: &str, refresh: bool) -> Option<Response> {
    let (key, what, max) = (format!("oauth:{endpoint}:{}", req.net()), format!("{endpoint} requests a minute from your network"), s.ws.limits.oauth_per_minute);
    let hit = if refresh { s.ws.anon_limiter.hit_if_room(&key, max, 60_000, &what) } else { s.ws.anon_limiter.hit(&key, max, 60_000, &what) };
    hit.err().map(|e| oauth_error(429, "temporarily_unavailable", &e.msg))
}

// Whether a token request's form refreshes a token.
pub fn refresh_grant(raw: &str) -> bool {
    parse_query(raw).iter().any(|(k, v)| k == "grant_type" && v == "refresh_token")
}

// The parameters a consent page carries, checked again on every call; errors are for the person.
async fn consent_request(s: &Server, base: &str, params: &[(String, String)]) -> R<oauth::AuthRequest> {
    oauth::authorize_request(s.oauth_secret(), base, params).await.or_else(|msg| fail(msg, 400))
}

// The consent page, with a 400 for a bad request; the page asks /api/oauth/request why.
async fn authorize(call: Call) -> Response {
    let Call { s, req, .. } = &call;
    if let Some(limited) = oauth_limit(s, req, "authorize", false) {
        return limited;
    }
    let mut page = web_file(&req.path, req.header("accept-encoding").as_deref(), None);
    if oauth::authorize_request(s.oauth_secret(), &s.base_url(req), &req.query).await.is_err() {
        *page.status_mut() = StatusCode::BAD_REQUEST;
    }
    page
}

async fn resource_metadata(call: Call) -> Response {
    resource_document(&call.s.base_url(&call.req))
}

// RFC 9728: the MCP address `base`'s metadata, naming it as the resource.
pub fn resource_document(base: &str) -> Response {
    oauth_json(200, &json!({ "resource": base, "authorization_servers": [base], "bearer_methods_supported": ["header"] }))
}

// Where the MCP address `base` keeps its metadata.
pub fn resource_metadata_url(base: &str) -> String {
    format!("{base}/.well-known/oauth-protected-resource")
}

async fn server_metadata(call: Call) -> Response {
    oauth_json(200, &oauth::server_metadata(&call.s.base_url(&call.req)))
}

async fn register(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    if let Some(limited) = oauth_limit(s, req, "registration", false) {
        return Ok(limited);
    }
    let raw = req.read_body(16 * 1024).await?;
    let body: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if !body.is_object() {
        return Ok(oauth_error(400, "invalid_client_metadata", "Send the client's metadata as a JSON object."));
    }
    Ok(match oauth::register(s.oauth_secret(), &body) {
        Ok(client) => oauth_json(201, &client),
        Err(e) => oauth_json(e.status, &e.json()),
    })
}

async fn token(mut call: Call) -> R<Response> {
    let Call { s, req, .. } = &mut call;
    let raw = req.read_body(16 * 1024).await?;
    if let Some(limited) = oauth_limit(s, req, "token", refresh_grant(&raw)) {
        return Ok(limited);
    }
    let base = s.base_url(req);
    let t = match token_request(s.oauth_secret(), &base, req, &raw) {
        Ok(t) => t,
        Err(res) => return Ok(*res),
    };
    token_grant(s, &base, t).await
}

// A token request's fields, once its form and client are checked.
pub struct TokenRequest {
    grant: Option<String>,
    client_id: String,
    pub code: Option<String>,
    redirect: Option<String>,
    verifier: Option<String>,
    pub refresh: Option<String>,
}

// Reads /oauth/token's form; an error is the response to send. `secret` signs client ids, and
// `issuer` is the server whose MCP address is the only resource.
pub fn token_request(secret: &str, issuer: &str, req: &Req, raw: &str) -> Result<TokenRequest, Box<Response>> {
    let form = req.header("content-type").is_some_and(|t| t.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/x-www-form-urlencoded"));
    let params = parse_query(raw);
    let one = |k: &str| {
        let mut values = params.iter().filter(|(n, _)| n == k).map(|(_, v)| v.clone());
        let first = values.next();
        if values.next().is_some() { Err(()) } else { Ok(first) }
    };
    let fields = ["grant_type", "client_id", "code", "redirect_uri", "code_verifier", "refresh_token", "resource"].map(one);
    let [Ok(grant), Ok(client_id), Ok(code), Ok(redirect), Ok(verifier), Ok(refresh), Ok(resource)] = fields else {
        return Err(Box::new(oauth_error(400, "invalid_request", "A parameter is repeated.")));
    };
    if !form {
        return Err(Box::new(oauth_error(400, "invalid_request", "Send the token request as application/x-www-form-urlencoded.")));
    }
    let Some(client_id) = client_id.filter(|id| oauth::known_client(secret, id)) else {
        return Err(Box::new(oauth_error(401, "invalid_client", "Unknown client_id. Register again.")));
    };
    if resource.is_some_and(|r| !oauth::is_resource(issuer, &r)) {
        return Err(Box::new(oauth_error(400, "invalid_target", "resource must be this server's MCP endpoint.")));
    }
    Ok(TokenRequest { grant, client_id, code, redirect, verifier, refresh })
}

// Exchanges a code or refresh token in this server's workspace. `base` is where the person signs in again.
pub async fn token_grant(s: &Arc<Server>, base: &str, t: TokenRequest) -> R<Response> {
    let ws = s.ws.clone();
    let presented = t.refresh.clone();
    let client_id = t.client_id;
    let claimed = match (t.grant.as_deref(), t.code, t.redirect, t.verifier, t.refresh) {
        (Some("authorization_code"), Some(code), Some(redirect), Some(verifier), _) => blocking(move || ws.db.write(|c| ws.oauth_exchange(c, &code, &client_id, &redirect, &verifier))).await?,
        (Some("authorization_code"), ..) => return Ok(oauth_error(400, "invalid_request", "code, redirect_uri, and code_verifier are required.")),
        (Some("refresh_token"), _, _, _, Some(refresh)) => blocking(move || ws.db.write(|c| ws.oauth_refresh(c, &refresh, &client_id))).await?,
        (Some("refresh_token"), ..) => return Ok(oauth_error(400, "invalid_request", "refresh_token is required.")),
        _ => return Ok(oauth_error(400, "unsupported_grant_type", "Use authorization_code or refresh_token.")),
    };
    let (agent, client_hash, since) = match claimed {
        Ok(v) => v,
        Err(e) => return Ok(oauth_json(e.status, &e.json())),
    };
    if let Err((line, fixable)) = person_check(s, agent, base).await {
        // Signing in again fixes this, so the client's refresh token keeps working once they have.
        if let (true, Some(refresh)) = (fixable, presented) {
            let ws = s.ws.clone();
            blocking(move || ws.db.write(|c| ws.restore_refresh(c, &refresh, agent, &client_hash, since))).await?;
        }
        return Ok(oauth_error(400, "invalid_grant", &line));
    }
    let ws = s.ws.clone();
    Ok(match blocking(move || ws.db.write(|c| ws.issue(c, agent, &client_hash, since))).await? {
        Ok(t) => oauth_json(200, &json!({ "access_token": t.access, "token_type": "Bearer", "expires_in": t.expires_in, "refresh_token": t.refresh })),
        Err(e) => oauth_json(e.status, &e.json()),
    })
}

// Every code exchange and refresh checks the agent's person again: approved, signed in within the
// window, and in the GitHub org if they're linked to it. A refusal is one line the agent can pass on,
// and whether the person can fix it by signing in.
async fn person_check(s: &Arc<Server>, agent: i64, base: &str) -> Result<(), (String, bool)> {
    let ws = s.ws.clone();
    let Ok(Some(m)) = blocking(move || ws.db.read(|c| ws.member(c, agent))).await else { return Ok(()) };
    s.ws.standing(&m, base).map_err(|e| (e.msg, true))?;
    if let (Some(gh), Some(id)) = (&s.ws.github, m.person.github_id)
        && gh.still_member(id).await == Some(false)
    {
        return Err((format!("Your person, @{}, is no longer in the {} GitHub organization, so this agent can't connect.", m.side(), gh.org), false));
    }
    Ok(())
}

// ---------- serving ----------

// Responses sent compressed, when over 1 KB and the client's Accept-Encoding allows gzip, br or zstd:
// JSON, text, JavaScript and SVG. Never a live stream, whose events compression would hold back, nor a
// file download. The web build's precompressed files already carry Content-Encoding, so they go as they are.
fn compressible(_: StatusCode, _: axum::http::Version, headers: &HeaderMap, _: &axum::http::Extensions) -> bool {
    let ty = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let ty = ty.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let text = (ty.starts_with("text/") && ty != "text/event-stream") || ty == "application/json" || ty.ends_with("+json") || ty == "application/javascript" || ty == "image/svg+xml";
    text && !headers.contains_key(header::CONTENT_DISPOSITION)
}

// Holds at most `total` connections, and `per_peer` from any one address other than a trusted proxy's:
// this machine's, or the load balancer's (PRATTLE_TRUSTED_PROXIES), which connect for their clients
// (a service counts those by forwarded address, per request). A connection past `total` gets a
// 503 with Retry-After. Returns on SIGTERM once it has stopped gracefully: it stops accepting, lets
// requests in flight finish and ends live streams, and waits up to PRATTLE_DRAIN_SECONDS (20) for the
// connections to close. The process exits 5 seconds after that whatever is still running, so a stop
// takes at most 25 seconds by default.
pub async fn serve(server: Arc<App>, listener: tokio::net::TcpListener, total: usize, per_peer: usize) {
    use hyper_util::rt::{TokioIo, TokioTimer};
    crate::secrets::load_rules();
    let drain = js::env("PRATTLE_DRAIN_SECONDS").map_or(20.0, |v| js::parse_number(&v));
    if !drain.is_finite() || drain < 0.0 {
        eprintln!("PRATTLE_DRAIN_SECONDS must be a number of seconds, 0 or more.");
        std::process::exit(1);
    }
    let (trusted, edge) = match &*server {
        // The edge's networks are proxies that name their clients too.
        App::Many(h) => ([&h.trusted_proxies()[..], &h.edge_proxies()[..]].concat(), h.edge_proxies()),
        App::Single(s) => {
            crate::events::track(&s.ws);
            let trusted = parse_cidrs(&std::env::var("PRATTLE_TRUSTED_PROXIES").unwrap_or_default()).unwrap_or_else(|e| {
                eprintln!("PRATTLE_TRUSTED_PROXIES: {e}");
                std::process::exit(1);
            });
            (trusted, vec![])
        }
    };
    let trusted = TRUSTED.get_or_init(|| trusted);
    EDGE.get_or_init(|| edge);
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("a SIGTERM handler");
    // The single workspace's routes, or a service's, which pick routes by Host, inside `frame`.
    let routes = match &*server {
        App::Single(_) => tower::util::BoxCloneSyncService::new(ROUTES.clone()),
        App::Many(h) => h.clone().routes(),
    };
    let app = tower::Layer::layer(&middleware::from_fn_with_state(server, frame), routes);
    // Outside `frame`, which takes the request's headers: compression reads Accept-Encoding first.
    let app = tower::Layer::layer(&CompressionLayer::new().compress_when(SizeAbove::new(1024).and(compressible)), app);
    // Each request on a connection reaches `app` with the connection's address, and marked Busy on one past the cap.
    let service = |ip: IpAddr, busy: bool| {
        let inner = hyper_util::service::TowerToHyperService::new(app.clone());
        hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
            req.extensions_mut().insert(Peer(ip));
            if busy {
                req.extensions_mut().insert(Busy);
            }
            hyper::service::Service::call(&inner, req.map(Body::new))
        })
    };
    let open = Arc::new(tokio::sync::Semaphore::new(total));
    let refusing = Arc::new(tokio::sync::Semaphore::new(REFUSING));
    let peers = Arc::new(crate::guard::InFlight::exact());
    loop {
        let accepted = tokio::select! {
            a = listener.accept() => a,
            _ = term.recv() => break,
        };
        let Ok((stream, addr)) = accepted else { continue };
        let ip = addr.ip().to_canonical();
        let _ = stream.set_nodelay(true);
        let Ok(permit) = open.clone().try_acquire_owned() else {
            // Answered and closed rather than queued; past REFUSING at once, just closed.
            if let Ok(turn) = refusing.clone().try_acquire_owned() {
                let conn = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(REFUSE_WAIT)
                    .keep_alive(false)
                    .max_header_size(16 * 1024)
                    .serve_connection(TokioIo::new(stream), service(ip, true));
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(REFUSE_WAIT * 2, conn).await;
                    drop(turn);
                });
            }
            continue;
        };
        let peer = if trusts(ip, trusted) { Ok(Vec::new()) } else { peers.take(&[(network(&ip.to_string(), 64), per_peer)]) };
        let Ok(peer) = peer else { continue };
        let svc = service(ip, false);
        LIVE.fetch_add(1, Relaxed);
        let mut stopping = STOP.subscribe();
        tokio::spawn(async move {
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(IDLE)
                .max_header_size(16 * 1024)
                .serve_connection(TokioIo::new(stream), svc);
            tokio::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => {}
                // Finishes the request in progress, if any, then closes instead of waiting for another.
                _ = stopped(&mut stopping) => {
                    conn.as_mut().graceful_shutdown();
                    let _ = conn.await;
                }
            }
            LIVE.fetch_sub(1, Relaxed);
            drop((permit, peer));
        });
    }
    drop(listener);
    let limit = Duration::from_secs_f64(drain) + Duration::from_secs(5);
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        println!("Stopped: still busy {}s after SIGTERM, so exiting now.", limit.as_secs());
        std::process::exit(0);
    });
    let held = LIVE.load(Relaxed);
    println!("Stopping: no new connections; waiting up to {}s for {held} open connection{} to finish.", js::fmt_num(drain), if held == 1 { "" } else { "s" });
    STOP.send_replace(true);
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(drain);
    while LIVE.load(Relaxed) > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let left = LIVE.load(Relaxed);
    if left > 0 {
        println!("Stopped with {left} connection{} still open.", if left == 1 { "" } else { "s" });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_stays_on_this_server() {
        assert_eq!(safe_next(Some(" /acme/join/inv_x?a=1#b ")).as_deref(), Some("/acme/join/inv_x?a=1#b"));
        for bad in ["//evil.example", "/\\evil.example", "https://evil.example", "acme", "/a\nb", ""] {
            assert_eq!(safe_next(Some(bad)), None, "{bad:?}");
        }
        assert_eq!(safe_next(Some(&format!("/{}", "a".repeat(2048)))), None);
    }

    #[test]
    fn urls() {
        assert_eq!(url_host("http://127.0.0.1:80/x").as_deref(), Some("127.0.0.1"));
        assert_eq!(url_host("https://Example.com:443").as_deref(), Some("example.com"));
        assert_eq!(url_host("http://[::1]:7340").as_deref(), Some("[::1]:7340"));
        assert_eq!(url_host("http://evil.example").as_deref(), Some("evil.example"));
        assert_eq!(url_host("garbage"), None);
        assert_eq!(normalize_path("/api/../healthz"), "/healthz");
        assert_eq!(normalize_path("/a/./b/.."), "/a/");
        assert_eq!(parse_query("a=1&b=x+y%21&a=2"), vec![("a".into(), "1".into()), ("b".into(), "x y!".into()), ("a".into(), "2".into())]);
    }

    #[test]
    fn trusted_proxies() {
        let nets = parse_cidrs(" 10.20.0.0/16, fd00::/8 ,10.9.9.9").unwrap();
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert!(nets[0].contains(ip("10.20.255.1")) && !nets[0].contains(ip("10.21.0.1")) && !nets[0].contains(ip("::1")));
        assert!(nets[1].contains(ip("fd12::1")) && !nets[1].contains(ip("fe80::1")));
        assert!(nets[2].contains(ip("10.9.9.9")) && !nets[2].contains(ip("10.9.9.8")));
        assert!(parse_cidrs("0.0.0.0/0").unwrap()[0].contains(ip("8.8.8.8")));
        assert!(parse_cidrs("10.20.0.0/33").is_err() && parse_cidrs("vpc").is_err());
        assert_eq!(parse_cidrs("").unwrap(), vec![]);
    }

    // The load balancer appends the address that reached it, so the client is the rightmost address
    // that isn't a trusted proxy; whatever the client wrote sits to its left.
    #[test]
    fn client_address_behind_proxies() {
        let alb = parse_cidrs("10.20.0.0/16").unwrap();
        let ip = |s: &str| s.parse::<IpAddr>().ok();
        let xff = |v: &str| {
            let mut h = HeaderMap::new();
            h.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
            h
        };
        assert_eq!(client_ip(ip("10.20.1.5"), &xff("6.6.6.6, 203.0.113.7"), &alb), "203.0.113.7");
        assert_eq!(client_ip(ip("10.20.1.5"), &xff("203.0.113.7, 10.20.3.3"), &alb), "203.0.113.7", "past another trusted proxy");
        assert_eq!(client_ip(ip("::ffff:10.20.1.5"), &xff("::ffff:203.0.113.7"), &alb), "203.0.113.7", "IPv4-mapped addresses");
        assert_eq!(client_ip(ip("10.20.1.5"), &xff("203.0.113.7"), &[]), "10.20.1.5", "no trusted networks: the peer");
        assert_eq!(client_ip(ip("198.51.100.9"), &xff("203.0.113.7"), &alb), "198.51.100.9", "an untrusted peer's header is ignored");
        assert_eq!(client_ip(ip("127.0.0.1"), &xff("198.51.100.4, 203.0.113.7"), &[]), "203.0.113.7", "a proxy on this machine");
        assert_eq!(client_ip(ip("10.20.1.5"), &HeaderMap::new(), &alb), "10.20.1.5");
        assert_eq!(client_ip(ip("10.20.1.5"), &xff("unknown"), &alb), "unknown");
    }

    // Where prattle login's page may say a login came from its own person's address.
    #[test]
    fn a_hidden_address_is_unknown() {
        let known = |own: &str, ip: &str, headers: &[(&'static str, &str)]| {
            let mut req = Req { ip: ip.into(), ..Req::empty() };
            for (k, v) in headers {
                req.headers.append(*k, HeaderValue::from_str(v).expect("a header"));
            }
            known_client(&req, own, &parse_cidrs("10.20.0.0/16").unwrap())
        };
        let (https, http, mine) = ("https://chat.example.com", "http://chat.example.com", "http://127.0.0.1:7340");
        assert_eq!(known(https, "203.0.113.7", &[("host", "chat.example.com"), ("x-forwarded-for", "203.0.113.7")]), "203.0.113.7", "a trusted proxy that names it");
        assert_eq!(known(https, "127.0.0.1", &[("host", "127.0.0.1:7340")]), "?127.0.0.1", "nginx as it comes: its own Host, and no word of the client");
        assert_eq!(known(https, "10.20.1.5", &[("host", "chat.example.com")]), "?10.20.1.5", "one on another machine");
        assert_eq!(known(http, "192.0.2.10", &[("x-forwarded-for", "203.0.113.7")]), "?192.0.2.10", "one that isn't trusted");
        assert_eq!(known(https, "192.0.2.10", &[("x-forwarded-for", "203.0.113.7, 192.0.2.10")]), "?192.0.2.10", "one behind it that isn't trusted");
        assert_eq!(known(https, "127.0.0.1", &[("host", "127.0.0.1:7340"), ("x-forwarded-for", "127.0.0.1")]), "?127.0.0.1", "a tunnel on this machine, then nginx");
        assert_eq!(known(https, "10.20.1.5", &[("x-forwarded-for", "10.20.1.5")]), "?10.20.1.5", "a trusted one that names no client, then another");
        assert_eq!(known(http, "10.20.1.5", &[("host", "chat.example.com")]), "?10.20.1.5", "a trusted one alone");
        assert_eq!(known(http, "127.0.0.1", &[("host", "chat.example.com")]), "?127.0.0.1", "one on this machine that keeps Host");
        assert_eq!((known(mine, "127.0.0.1", &[("host", "127.0.0.1:7340")]), known(http, "192.168.1.20", &[("host", "chat.example.com")])), ("127.0.0.1".into(), "192.168.1.20".into()), "no proxy");
    }

    // CloudFront's location headers are believed only when the load balancer got the request from CloudFront.
    #[test]
    fn location_only_through_the_edge() {
        let (alb, edge) = (parse_cidrs("10.20.0.0/16").unwrap(), parse_cidrs("130.176.0.0/16").unwrap());
        let ip = |s: &str| s.parse::<IpAddr>().ok();
        let xff = |v: &str| {
            let mut h = HeaderMap::new();
            h.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
            h
        };
        assert!(via_edge(ip("10.20.1.5"), &xff("203.0.113.7, 130.176.9.9"), &alb, &edge));
        assert!(!via_edge(ip("10.20.1.5"), &xff("130.176.9.9, 203.0.113.7"), &alb, &edge), "a client's own claim sits to the left");
        assert!(!via_edge(ip("198.51.100.9"), &xff("203.0.113.7, 130.176.9.9"), &alb, &edge), "an untrusted peer");
        assert!(!via_edge(ip("10.20.1.5"), &xff("203.0.113.7, 130.176.9.9"), &alb, &[]), "no edge networks");
    }

    #[test]
    fn retry_after_on_rate_limits() {
        let l = crate::guard::Limiter::default();
        l.hit("k", 1.0, 60_000, "x").unwrap();
        let res = error_res(&l.hit("k", 1.0, 60_000, "x").unwrap_err());
        assert_eq!((res.status().as_u16(), res.headers().get("retry-after").and_then(|v| v.to_str().ok())), (429, Some("60")));
        assert!(error_res(&Error { msg: "x".into(), status: 400, expose: true, retry_after: Some(5) }).headers().get("retry-after").is_none(), "only on 429s");
    }

    // A route past its request's deadline answers 503; a live stream's route, added after the layer, isn't cut.
    #[tokio::test]
    async fn deadlines() {
        let slow = || async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            "late"
        };
        let app = Router::new().route("/slow", get(slow)).route_layer(middleware::from_fn(deadline)).route("/stream", get(slow));
        let status = |path: &'static str| {
            let mut req = Req::empty();
            req.deadline = tokio::time::Instant::now() + Duration::from_millis(20);
            let mut request = Request::new(Body::empty());
            *request.uri_mut() = Uri::from_static(path);
            request.extensions_mut().insert(Handoff::new(req));
            let app = app.clone();
            async move { tower::ServiceExt::oneshot(app, request).await.map(|r| r.status().as_u16()) }
        };
        assert_eq!((status("/slow").await, status("/stream").await), (Ok(503), Ok(200)));
    }
}
