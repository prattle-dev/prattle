// Sign-in for MCP clients with OAuth 2.1, as the MCP authorization spec describes. Prattle is its
// own authorization server. A client names itself in one of two ways: with the https address of a
// metadata document about it (Client ID Metadata Documents), which is fetched when a sign-in starts, or
// by registering dynamically (RFC 7591) for a client_id that carries its name and redirect URIs, signed
// with the workspace secret, so registrations need no table. A person approves in the web view, which
// connects an agent; the code then buys that agent's ordinary prattle_ token and a refresh token. Codes
// and refresh tokens are stored as SHA-256 hashes.
use crate::core::{DAY, Member, TOKEN_PREFIX, Workspace, b64url, b64url_decode, hmac_sha256, random_bytes, same_bytes, sha256, sha256_hex};
use crate::db::{Conn, params, tx};
use crate::guard::{Error, R, clean_text, fail};
use crate::{js, login};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use url::{Host, Url};

const CODE_TTL_MS: i64 = 5 * 60_000;
const MAX_URIS: usize = 8;
const MAX_URI: usize = 512;
const MAX_CLIENT_ID: usize = 8192;
const MAX_STATE: usize = 1024;
// swr and swc_ (client ids) are the old name's initials; tokens and registrations already issued carry them.
const REFRESH_PREFIX: &str = "swr";
// A refresh token, and those that replace it, work until this many days after the person approved the
// connection; then they approve it again. oauth_refresh.created_at keeps that time through each refresh.
pub const REFRESH_DAYS: i64 = 90;
const UNKNOWN_CLIENT: &str = "This app’s registration isn’t valid on this server. Remove Prattle from the app and add it again, or set your agent up from Connect an agent in your workspace.";

#[derive(Clone)]
pub struct Client {
    pub name: String,
    pub redirect_uris: Vec<String>,
    // Where a client's metadata document is, as "example.com", shown on the consent page beside its
    // name; None for a registered client.
    pub host: Option<String>,
}

// An RFC 6749 error: `error` is the code a client acts on, `error_description` is for people.
pub struct OAuthError {
    pub status: u16,
    pub code: &'static str,
    pub description: String,
}

impl OAuthError {
    pub fn json(&self) -> Value {
        json!({ "error": self.code, "error_description": self.description })
    }
}

fn oauth_fail<T>(status: u16, code: &'static str, description: impl Into<String>) -> Result<T, OAuthError> {
    Err(OAuthError { status, code, description: description.into() })
}

// ---------- clients ----------

fn client_sig(secret: &str, payload: &str) -> Vec<u8> {
    hmac_sha256(secret.as_bytes(), format!("oauth-client.{payload}").as_bytes())
}

// `nonce` makes every registration's client_id its own, even for identical metadata (RFC 7591 section 3.2.1).
pub fn client_id(secret: &str, c: &Client, nonce: &str) -> String {
    let payload = b64url(json!({ "n": c.name, "r": c.redirect_uris, "i": nonce }).to_string().as_bytes());
    format!("swc_{payload}.{}", b64url(&client_sig(secret, &payload)))
}

pub fn read_client(secret: &str, id: &str) -> Option<Client> {
    if id.len() > MAX_CLIENT_ID {
        return None;
    }
    let (payload, sig) = id.strip_prefix("swc_")?.split_once('.')?;
    if !same_bytes(&b64url_decode(sig), &client_sig(secret, payload)) {
        return None;
    }
    let v: Value = serde_json::from_slice(&b64url_decode(payload)).ok()?;
    let uris = v.get("r")?.as_array()?.iter().map(|u| u.as_str().map(str::to_string)).collect::<Option<Vec<_>>>()?;
    Some(Client { name: v.get("n")?.as_str()?.to_string(), redirect_uris: uris, host: None })
}

// Whether the token endpoint knows this client_id: one this server signed, or a metadata document's
// address. A document isn't fetched again here: the code or refresh token is bound to the client_id.
pub fn known_client(secret: &str, id: &str) -> bool {
    read_client(secret, id).is_some() || document_url(id).is_some()
}

// The client a client_id names: a registration this server signed, or the metadata document at its address.
pub async fn client(secret: &str, id: &str) -> Result<Client, String> {
    if let Some(c) = read_client(secret, id) {
        return Ok(c);
    }
    match document_url(id) {
        Some(url) => document(url).await,
        None => Err(UNKNOWN_CLIENT.into()),
    }
}

// A client's name is shown to people and suggests an agent name, so it is cleaned and kept short.
pub fn clean_name(name: &str) -> String {
    let one_line: String = clean_text(name).split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = one_line.chars().take(60).collect();
    if short.is_empty() { "MCP client".into() } else { short }
}

fn loopback(u: &Url) -> bool {
    match u.host() {
        Some(Host::Domain(d)) => d == "localhost",
        Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
        None => false,
    }
}

// Apps that sign in through a scheme of their own (RFC 8252 section 7.1): Claude Desktop's plugin servers,
// Cursor on iOS, Raycast and Warp. PKCE keeps a code another app catches for the scheme useless.
const APP_SCHEMES: [&str; 4] = ["claude", "cursor", "raycast", "warp"];
// Raycast's builds also use the section's reverse-domain form, com.raycast:/oauth, with a path and no host
// (the redirect_uris in www.raycast.com/.well-known/oauth-client-metadata/raycast.json).
const REVERSE_DOMAIN_SCHEMES: [&str; 6] = ["com.raycast", "com.raycast-x", "com.raycast.development", "com.raycast-x.development", "com.raycast.internal", "com.raycast-x.internal"];

// https anywhere, http on this machine (RFC 8252), or a known app's scheme; no fragments, credentials or whitespace.
pub fn redirect_ok(uri: &str) -> bool {
    if uri.len() > MAX_URI || uri.contains('#') || uri.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return false;
    }
    let Ok(u) = Url::parse(uri) else { return false };
    if !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match u.scheme() {
        "https" => u.host().is_some(),
        "http" => loopback(&u),
        s if APP_SCHEMES.contains(&s) => u.host().is_some(),
        s => REVERSE_DOMAIN_SCHEMES.contains(&s) && u.host().is_none() && u.path().starts_with('/'),
    }
}

// Exact match, except that a loopback redirect may use any port (RFC 8252 section 7.3).
pub fn same_redirect(registered: &str, requested: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (Url::parse(registered), Url::parse(requested)) else { return false };
    if a.scheme() == "http" && loopback(&a) {
        let _ = a.set_port(None);
        let _ = b.set_port(None);
    }
    a == b
}

pub fn with_params(uri: &str, pairs: &[(&str, &str)]) -> String {
    let Ok(mut u) = Url::parse(uri) else { return uri.to_string() };
    u.query_pairs_mut().extend_pairs(pairs);
    u.into()
}

// The client's redirect URI with the result, its state, and this server as issuer (RFC 9207).
pub fn reply(redirect_uri: &str, state: Option<&str>, issuer: &str, result: &[(&str, &str)]) -> String {
    let mut pairs = result.to_vec();
    if let Some(s) = state {
        pairs.push(("state", s));
    }
    pairs.push(("iss", issuer));
    with_params(redirect_uri, &pairs)
}

fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

fn pkce_syntax(s: &str) -> bool {
    (43..=128).contains(&s.len()) && s.bytes().all(unreserved)
}

// RFC 7636 S256: the challenge is base64url(SHA-256(verifier)).
pub fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    pkce_syntax(verifier) && same_bytes(b64url(&sha256(verifier.as_bytes())).as_bytes(), challenge.as_bytes())
}

// The agent name a client suggests: the tool's usual name, the one /docs/setup uses, or its name in handle characters.
// That name keeps whole words up to 20 characters, so free_name's "-99" stays within an agent name's 24. Known names
// match whole words, so Android Studio isn't Droid.
pub fn agent_name(client_name: &str) -> String {
    let lower = client_name.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit())).filter(|w| !w.is_empty()).collect();
    let known = [
        ("claude", "claude"), ("codex", "codex"), ("cursor", "cursor"), ("gemini", "gemini"), ("opencode", "opencode"), ("kilo", "kilo"), ("goose", "goose"), ("cline", "cline"), ("droid", "droid"),
        ("visual studio code", "vscode"), ("vs code", "vscode"), ("vscode", "vscode"), ("copilot", "copilot"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| { let k: Vec<&str> = k.split(' ').collect(); words.windows(k.len()).any(|w| w == k) }) {
        return name.to_string();
    }
    let mut slug = String::new();
    for w in &words {
        if slug.len() + usize::from(!slug.is_empty()) + w.len() > 20 {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(w);
    }
    if slug.as_bytes().first().is_some_and(u8::is_ascii_lowercase) { slug } else { "agent".into() }
}

// `base`, or `base-2`, `base-3`... when the person already has an agent by that name.
pub fn free_name(base: &str, taken: &[String]) -> String {
    (1..=99).map(|n| if n == 1 { base.to_string() } else { format!("{base}-{n}") }).find(|n| !taken.contains(n)).unwrap_or_else(|| base.to_string())
}

// RFC 7591 registration for public clients. Unsupported requested values are replaced, as the RFC allows.
pub fn register(secret: &str, body: &Value) -> Result<Value, OAuthError> {
    let listed = body.get("redirect_uris").and_then(Value::as_array).filter(|a| !a.is_empty() && a.len() <= MAX_URIS);
    let uris: Option<Vec<String>> = listed.and_then(|a| a.iter().map(|u| u.as_str().filter(|u| redirect_ok(u)).map(str::to_string)).collect());
    let Some(uris) = uris else {
        return oauth_fail(400, "invalid_redirect_uri", format!("redirect_uris must list 1 to {MAX_URIS} URIs, each https, http on 127.0.0.1, localhost, or [::1], a claude://, cursor://, raycast://, or warp:// address, or one of Raycast's com.raycast:/oauth addresses, without a fragment."));
    };
    let name = clean_name(&js::string_or_empty(body.get("client_name")));
    let client = Client { name, redirect_uris: uris, host: None };
    Ok(json!({
        "client_id": client_id(secret, &client, &b64url(&random_bytes(9))),
        "client_id_issued_at": js::now_ms() / 1000,
        "client_name": client.name,
        "redirect_uris": client.redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    }))
}

// This server's OAuth metadata (RFC 8414), with `issuer` as the base of its endpoints.
pub fn server_metadata(issuer: &str) -> Value {
    json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/oauth/authorize"),
        "token_endpoint": format!("{issuer}/oauth/token"),
        "registration_endpoint": format!("{issuer}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
        "client_id_metadata_document_supported": true,
    })
}

// ---------- Client ID Metadata Documents ----------

// A client's metadata document (draft-ietf-oauth-client-id-metadata-document-00, which the 2026-07-28
// MCP spec prefers to registration) is fetched from the internet on a request anyone can send, so the
// fetch is fenced in: https only, public addresses only (checked after DNS, on the address it connects
// to), redirects only within the same origin, 5 seconds, the draft's 5 KB, and a few at a time.
const DOC_MAX_BYTES: usize = 5 * 1024;
const DOC_TIMEOUT: Duration = Duration::from_secs(5);
const DOC_REDIRECTS: usize = 3;
const DOC_FETCHES: usize = 16;
// Documents are kept as their Cache-Control allows, up to an hour, or 5 minutes when it doesn't say.
const DOC_KEEP_MAX: Duration = Duration::from_secs(60 * 60);
const DOC_KEEP_DEFAULT: Duration = Duration::from_secs(5 * 60);
const DOC_CACHE_ENTRIES: usize = 1000;

// Set only by the test harness: documents may then also come over http from this machine.
fn test_http() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var("PRATTLE_TEST_CIMD_ALLOW_HTTP").is_ok_and(|v| v == "1"));
    *ON
}

// A client_id that is a metadata document's address (the draft's section 3): https, with a path and
// without dot segments, a fragment or credentials, written as the URL parser writes it, since the
// document must name itself with exactly this string.
pub fn document_url(id: &str) -> Option<Url> {
    if id.len() > MAX_URI || id.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return None;
    }
    let u = Url::parse(id).ok()?;
    let scheme = u.scheme() == "https" || (u.scheme() == "http" && test_http() && loopback(&u));
    let ok = scheme && u.as_str() == id && u.host().is_some() && u.path() != "/" && u.fragment().is_none() && u.username().is_empty() && u.password().is_none();
    ok.then_some(u)
}

// An address on the public internet: not this machine, a private or link-local network (where cloud
// metadata services listen), a shared, reserved or documentation range, or an IPv6 form of one of those.
pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            let special = a == 0 || (a == 100 && (64..128).contains(&b)) || (a == 192 && b == 0 && c == 0) || (a == 198 && (b == 18 || b == 19)) || a >= 240;
            !(special || v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_documentation() || v4.is_multicast())
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let v4 = |hi: u16, lo: u16| IpAddr::V4(Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo)));
            // NAT64 and 6to4 addresses reach the IPv4 address inside them.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0; 4] {
                return public(v4(s[6], s[7]));
            }
            if s[0] == 0x2002 {
                return public(v4(s[1], s[2]));
            }
            let compatible = s[..6] == [0; 6];
            let unique_local = s[0] & 0xfe00 == 0xfc00;
            let link_local = s[0] & 0xffc0 == 0xfe80 || s[0] & 0xffc0 == 0xfec0;
            let documentation = s[0] == 0x2001 && s[1] == 0x0db8;
            !(compatible || unique_local || link_local || documentation || v6.is_multicast())
        }
    }
}

// The address a document may come from; the test harness's own documents are on this machine.
fn allowed(ip: IpAddr) -> bool {
    public(ip) || (test_http() && ip.to_canonical().is_loopback())
}

// Why a fetch was refused: its name had no address it may reach.
#[derive(Debug)]
struct Private;

impl std::fmt::Display for Private {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("its address is on a private network")
    }
}

impl std::error::Error for Private {}

// Resolves a document's host to its allowed addresses only, so the connection goes to an address checked
// here, whatever the name pointed to a moment before.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| allowed(a.ip())).collect();
            if addrs.is_empty() {
                return Err(Box::new(Private) as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

static HTTP: LazyLock<Result<reqwest::Client, String>> = LazyLock::new(|| {
    let same_origin = reqwest::redirect::Policy::custom(|attempt| {
        let first = attempt.previous().first().cloned();
        let same = first.is_some_and(|f| f.scheme() == attempt.url().scheme() && f.host_str() == attempt.url().host_str() && f.port_or_known_default() == attempt.url().port_or_known_default());
        if same && attempt.previous().len() <= DOC_REDIRECTS { attempt.follow() } else { attempt.stop() }
    });
    reqwest::Client::builder()
        .no_proxy()
        .https_only(!test_http())
        .dns_resolver(Arc::new(PublicOnly))
        .redirect(same_origin)
        .connect_timeout(DOC_TIMEOUT)
        .timeout(DOC_TIMEOUT)
        .user_agent(concat!("Prattle/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
});

static FETCHES: LazyLock<tokio::sync::Semaphore> = LazyLock::new(|| tokio::sync::Semaphore::new(DOC_FETCHES));
static DOCUMENTS: LazyLock<std::sync::Mutex<HashMap<String, (Instant, Client)>>> = LazyLock::new(Default::default);

// The client the document at `url` describes, from the cache while it's fresh. Failures and invalid
// documents are never kept.
async fn document(url: Url) -> Result<Client, String> {
    let key = url.as_str().to_string();
    let now = Instant::now();
    if let Some((_, c)) = DOCUMENTS.lock().unwrap_or_else(|e| e.into_inner()).get(&key).filter(|(until, _)| *until > now) {
        return Ok(c.clone());
    }
    let host = destination(&key);
    let Ok(_turn) = FETCHES.try_acquire() else { return Err(format!("Prattle is busy and couldn’t read {host}’s description of this app. Try again in a minute.")) };
    let (client, keep) = fetch(&url).await.map_err(|why| format!("Prattle couldn’t read this app’s description at {key}: {why}. Try again, or check the app’s setup."))?;
    if !keep.is_zero() {
        let mut docs = DOCUMENTS.lock().unwrap_or_else(|e| e.into_inner());
        if docs.len() >= DOC_CACHE_ENTRIES {
            docs.retain(|_, (until, _)| *until > now);
        }
        if docs.len() >= DOC_CACHE_ENTRIES
            && let Some(oldest) = docs.iter().min_by_key(|(_, (until, _))| *until).map(|(k, _)| k.clone())
        {
            docs.remove(&oldest);
        }
        docs.insert(key, (now + keep, client.clone()));
    }
    Ok(client)
}

async fn fetch(url: &Url) -> Result<(Client, Duration), String> {
    // An address written as an IP never reaches the resolver.
    let literal = match url.host() {
        Some(Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
        _ => None,
    };
    if literal.is_some_and(|ip| !allowed(ip)) {
        return Err(Private.to_string());
    }
    let http = HTTP.as_ref().map_err(|e| format!("its address couldn’t be fetched ({e})"))?;
    let failed = |e: reqwest::Error| {
        let mut source: Option<&dyn std::error::Error> = Some(&e);
        while let Some(err) = source {
            if err.is::<Private>() {
                return Private.to_string();
            }
            source = err.source();
        }
        if e.is_timeout() { "it took more than 5 seconds to answer".to_string() } else { "it couldn’t be reached".to_string() }
    };
    let mut res = http.get(url.clone()).header(reqwest::header::ACCEPT, "application/json").send().await.map_err(failed)?;
    if res.status().is_redirection() {
        return Err("it redirected to another address".into());
    }
    if res.status() != reqwest::StatusCode::OK {
        return Err(format!("it answered {}", res.status().as_u16()));
    }
    let keep = lifetime(res.headers());
    let too_big = || format!("its description is larger than {} KB", DOC_MAX_BYTES / 1024);
    if res.content_length().is_some_and(|n| n > DOC_MAX_BYTES as u64) {
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(failed)? {
        body.extend_from_slice(&chunk);
        if body.len() > DOC_MAX_BYTES {
            return Err(too_big());
        }
    }
    let doc: Value = serde_json::from_slice(&body).map_err(|_| "its description isn’t JSON".to_string())?;
    Ok((read_document(url.as_str(), &doc)?, keep))
}

// How long a document may be kept: Cache-Control's max-age less its Age, up to DOC_KEEP_MAX; nothing
// with no-store or no-cache; DOC_KEEP_DEFAULT when it gives no max-age.
fn lifetime(headers: &reqwest::header::HeaderMap) -> Duration {
    let directives: Vec<String> = headers.get_all(reqwest::header::CACHE_CONTROL).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).map(|d| d.trim().to_ascii_lowercase()).collect();
    if directives.iter().any(|d| d == "no-store" || d == "no-cache") {
        return Duration::ZERO;
    }
    let Some(max_age) = directives.iter().find_map(|d| d.strip_prefix("max-age=")) else { return DOC_KEEP_DEFAULT };
    let age = headers.get(reqwest::header::AGE).and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok()).unwrap_or(0);
    max_age.trim_matches('"').parse::<u64>().map_or(Duration::ZERO, |s| Duration::from_secs(s.saturating_sub(age)).min(DOC_KEEP_MAX))
}

// The draft's section 4.1 and the MCP spec: the document names itself with the address it came from,
// has a client_name and redirect_uris, and is a public client's, with no secret and no token endpoint
// authentication but none, the only method this server takes.
fn read_document(url: &str, doc: &Value) -> Result<Client, String> {
    let Some(doc) = doc.as_object() else { return Err("its description isn’t a JSON object".into()) };
    if doc.get("client_id").and_then(Value::as_str) != Some(url) {
        return Err("its client_id isn’t this address".into());
    }
    let Some(name) = doc.get("client_name").and_then(Value::as_str) else { return Err("it has no client_name".into()) };
    let uris: Option<Vec<String>> = doc.get("redirect_uris").and_then(Value::as_array).filter(|a| !a.is_empty()).and_then(|a| a.iter().map(|u| u.as_str().map(str::to_string)).collect());
    let Some(redirect_uris) = uris else { return Err("it lists no redirect_uris".into()) };
    let secret = doc.contains_key("client_secret") || doc.contains_key("client_secret_expires_at");
    if secret || doc.get("token_endpoint_auth_method").is_some_and(|m| m.as_str() != Some("none")) {
        return Err("it describes a client with a secret or key, and Prattle takes only clients whose token_endpoint_auth_method is none".into());
    }
    Ok(Client { name: clean_name(name), redirect_uris, host: Some(destination(url)) })
}

// ---------- authorization requests ----------

pub struct AuthRequest {
    pub client: Client,
    pub client_id: String,
    pub redirect_uri: String,
    pub challenge: String,
    pub state: Option<String>,
}

// Checks /oauth/authorize's parameters, which the consent page also sends to approve or deny. Errors are
// shown to the person rather than sent to the redirect URI: anyone can register an https redirect, so
// sending errors there automatically would make this an open redirector (RFC 9700 section 4.11.2).
pub async fn authorize_request(secret: &str, issuer: &str, params: &[(String, String)]) -> Result<AuthRequest, String> {
    let get = |k: &str| {
        let mut values = params.iter().filter(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let first = values.next();
        (first, values.next().is_some())
    };
    if ["client_id", "redirect_uri", "state", "response_type", "code_challenge", "code_challenge_method", "resource", "scope"].iter().any(|k| get(k).1) {
        return Err("A parameter is repeated, so this request was stopped. Start again from your app.".into());
    }
    let id = get("client_id").0.unwrap_or("");
    let client = client(secret, id).await?;
    let redirect = get("redirect_uri").0.filter(|r| redirect_ok(r) && client.redirect_uris.iter().any(|u| same_redirect(u, r)));
    let Some(redirect) = redirect else {
        return Err(format!("{} asked to return to an address it didn’t register, so this request was stopped.", client.name));
    };
    let state = get("state").0;
    let problem = if get("response_type").0 != Some("code") {
        Some("only response_type=code is supported")
    } else if !get("code_challenge").0.is_some_and(pkce_syntax) || get("code_challenge_method").0 != Some("S256") {
        Some("PKCE is required, with code_challenge_method=S256")
    } else if state.is_some_and(|s| s.len() > MAX_STATE) {
        Some("state is longer than 1024 bytes")
    } else if get("resource").0.is_some_and(|r| !is_resource(issuer, r)) {
        Some("resource must be this server’s MCP endpoint")
    } else {
        None
    };
    if let Some(problem) = problem {
        return Err(format!("{} sent a request this server can’t accept: {problem}. Update the app or try another one.", client.name));
    }
    let challenge = get("code_challenge").0.unwrap_or_default().to_string();
    Ok(AuthRequest { client_id: id.to_string(), client, redirect_uri: redirect.to_string(), challenge, state: state.map(str::to_string) })
}

// RFC 8707: the resource here is the MCP address, which is the issuer itself, with or without a trailing
// slash: clients built on URL.href send "https://host/" for "https://host".
pub fn is_resource(issuer: &str, resource: &str) -> bool {
    let Ok(asked) = Url::parse(resource.strip_suffix('/').unwrap_or(resource)) else { return false };
    Url::parse(issuer).is_ok_and(|u| u == asked)
}

// "localhost:54123" or "example.com": where the browser goes after the consent page; "claude://claude.ai" or
// "com.raycast:" for an app.
pub fn destination(uri: &str) -> String {
    let Ok(u) = Url::parse(uri) else { return String::new() };
    let Some(host) = u.host_str() else { return format!("{}:", u.scheme()) };
    let at = u.port().map_or_else(|| host.to_string(), |p| format!("{host}:{p}"));
    if matches!(u.scheme(), "http" | "https") { at } else { format!("{}://{at}", u.scheme()) }
}

// The consent page's "Afterwards, your browser goes to": the whole callback less its query, so a loopback one reads as
// an address ("http://127.0.0.1:54123/callback"), not cut off at its port.
pub fn shown_redirect(uri: &str) -> String {
    let Ok(mut u) = Url::parse(uri) else { return String::new() };
    u.set_query(None);
    u.into()
}

// What a person's agent shows as its client until the client first connects: "Claude Code" as claude-code.
fn client_label(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_')).filter(|w| !w.is_empty()).collect();
    words.join("-").to_lowercase().chars().take(40).collect()
}

pub struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires_in: i64,
}

impl Workspace {
    // The names of a person's active agents, without the person's handle.
    pub fn agent_names(&self, c: &Conn, human: &Member) -> R<Vec<String>> {
        let rows = c.all("SELECT handle FROM members WHERE owner_id = $1 AND revoked_at IS NULL ORDER BY handle", params![human.id], |r| r.get::<String>(0))?;
        let prefix = format!("{}/", human.handle);
        Ok(rows.into_iter().filter_map(|h| h.strip_prefix(&prefix).map(str::to_string)).collect())
    }

    // A person approved: connect a new agent, or with `replace`, one of theirs, and issue a code for it.
    pub fn oauth_approve(&self, c: &Conn, me: &Member, name: &str, replace: bool, req: &AuthRequest) -> R<(Member, String)> {
        if me.kind != "human" {
            return fail("Only people can connect agents. Sign in as yourself.", 403);
        }
        if me.person.pending {
            return fail(format!("An owner of {} needs to approve you before you can connect agents.", self.name), 403);
        }
        tx(c, || {
            let existing = self.member_by_handle(c, &format!("{}/{}", me.handle, name.to_lowercase()), Some("agent"))?.filter(|a| a.owner_id == Some(me.id));
            let agent = match existing {
                Some(a) if replace => a,
                _ => self.create_agent(c, me, name)?.0,
            };
            c.exec("UPDATE members SET client = $1 WHERE id = $2", params![Some(client_label(&req.client.name)).filter(|l| !l.is_empty()), agent.id])?;
            let code = self.tagged(b64url(&random_bytes(32)));
            c.exec(
                "INSERT INTO oauth_codes (hash, agent_id, client_hash, redirect_uri, challenge, expires_at) VALUES ($1, $2, $3, $4, $5, $6)",
                params![sha256_hex(&code), agent.id, sha256_hex(&req.client_id), req.redirect_uri, req.challenge, js::now_ms() + CODE_TTL_MS],
            )?;
            Ok((self.member(c, agent.id)?.expect("agent"), code))
        })
    }

    // authorization_code grant. The code is claimed (deleted) before anything is checked, so it works
    // at most once even when two requests race, and a failed attempt uses it up. Returns the agent and
    // client to issue tokens for, once the agent's person passes their checks, and when they approved.
    pub fn oauth_exchange(&self, c: &Conn, code: &str, client_id: &str, redirect_uri: &str, verifier: &str) -> R<Result<(i64, String, i64), OAuthError>> {
        let row = c.opt("DELETE FROM oauth_codes WHERE hash = $1 RETURNING agent_id, client_hash, redirect_uri, challenge, expires_at", params![sha256_hex(code)], |r| {
            Ok((r.get::<i64>(0)?, r.get::<String>(1)?, r.get::<String>(2)?, r.get::<String>(3)?, r.get::<i64>(4)?))
        })?;
        let Some((agent, client_hash, redirect, challenge, _)) = row.filter(|(.., expires)| *expires >= js::now_ms()) else {
            return Ok(oauth_fail(400, "invalid_grant", "The authorization code is invalid, expired, or already used."));
        };
        if !same_bytes(client_hash.as_bytes(), sha256_hex(client_id).as_bytes()) || redirect != redirect_uri {
            return Ok(oauth_fail(400, "invalid_grant", "client_id or redirect_uri doesn't match the authorization request."));
        }
        if !pkce_ok(verifier, &challenge) {
            return Ok(oauth_fail(400, "invalid_grant", "code_verifier doesn't match the code_challenge."));
        }
        Ok(Ok((agent, client_hash, js::now_ms())))
    }

    // refresh_token grant: the refresh token is claimed; new tokens replace it once the person passes
    // their checks, with the same approval time, until REFRESH_DAYS after it.
    pub fn oauth_refresh(&self, c: &Conn, refresh: &str, client_id: &str) -> R<Result<(i64, String, i64), OAuthError>> {
        let row = c.opt("DELETE FROM oauth_refresh WHERE hash = $1 RETURNING agent_id, client_hash, created_at", params![sha256_hex(refresh)], |r| {
            Ok((r.get::<i64>(0)?, r.get::<String>(1)?, r.get::<i64>(2)?))
        })?;
        match row {
            Some((_, _, since)) if since + REFRESH_DAYS * DAY <= js::now_ms() => {
                Ok(oauth_fail(400, "invalid_grant", format!("The refresh token expired: it works for {REFRESH_DAYS} days after the person approved the connection. Sign in again.")))
            }
            Some((agent, client_hash, since)) if same_bytes(client_hash.as_bytes(), sha256_hex(client_id).as_bytes()) => Ok(Ok((agent, client_hash, since))),
            _ => Ok(oauth_fail(400, "invalid_grant", "The refresh token is invalid, revoked, or already used. Sign in again.")),
        }
    }

    // Puts back a refresh token claimed for a refresh the person can fix by signing in again.
    pub fn restore_refresh(&self, c: &Conn, refresh: &str, agent: i64, client_hash: &str, since: i64) -> R<()> {
        c.exec("INSERT INTO oauth_refresh (hash, agent_id, client_hash, created_at) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING", params![sha256_hex(refresh), agent, client_hash, since])?;
        Ok(())
    }

    // A new access token for the agent, valid for token_ms, replacing its old one and any other refresh
    // tokens it had. `since`: when the person approved the connection, which the new refresh token keeps.
    pub fn issue(&self, c: &Conn, agent: i64, client_hash: &str, since: i64) -> R<Result<Tokens, OAuthError>> {
        tx(c, || {
            let access = self.token(TOKEN_PREFIX);
            let sql = "UPDATE members SET token_hash = $1, token_expires_at = $2 WHERE id = $3 AND revoked_at IS NULL AND owner_id IN (SELECT id FROM members WHERE revoked_at IS NULL)";
            if c.exec(sql, params![sha256_hex(&access), js::now_ms() + self.token_ms, agent])? == 0 {
                return Ok(oauth_fail(400, "invalid_grant", "This agent was revoked. Sign in again to connect a new one."));
            }
            c.exec("DELETE FROM oauth_refresh WHERE agent_id = $1", params![agent])?;
            let refresh = self.token(REFRESH_PREFIX);
            c.exec("INSERT INTO oauth_refresh (hash, agent_id, client_hash, created_at) VALUES ($1, $2, $3, $4)", params![sha256_hex(&refresh), agent, client_hash, since])?;
            Ok(Ok(Tokens { access, refresh, expires_in: (self.token_ms + 999) / 1000 }))
        })
    }

    // The prattle command's sign-in (`prattle login`), for prattle hook, prattle watch and prattle mcp, beside an agent
    // whose own token an OAuth client may hold. The command keeps a random secret and shows a link carrying
    // login::hash(secret, server) and when and where it started (start_login). A person who approves that link for one of their
    // agents, or a new one, stores the hash of command_token as the agent's command_token_hash, replacing one before;
    // the command then trades its secret for that token. Nothing is stored until the approval, and only the command has the
    // secret. The token says when its login started, and works for LOGIN_DAYS from then.
    // It's from this server's address too, so a server that goes by each request's Host header gives it only under the
    // name the person approved it at.
    fn command_token(&self, hash: &str, started: &Started) -> String {
        let Started { at, own, .. } = started;
        let prefix = self.id.as_ref().map_or_else(|| format!("{TOKEN_PREFIX}_"), |id| format!("{TOKEN_PREFIX}_{id}_"));
        format!("{prefix}cmd.{at}.{}", b64url(&hmac_sha256(self.secret.as_bytes(), format!("cmd.{hash}.{at}.{own}").as_bytes())))
    }

    // A person approves the login that `started` (Started::check), whose link carries `hash`, for their agent `name`, or,
    // with `create`, a new one.
    pub fn approve_login(&self, c: &Conn, me: &Member, name: &str, create: bool, hash: &str, started: &Started) -> R<Member> {
        if me.kind != "human" {
            return fail("Only people can approve the prattle command. Sign in as yourself.", 403);
        }
        if me.person.pending {
            return fail(format!("An owner of {} needs to approve you first.", self.name), 403);
        }
        let token_hash = sha256_hex(&self.command_token(hash, started));
        // The logins approved while their links still can be, so none is approved again, which would bring back the token of
        // one that has ended since. By when they started, 13 digits, which sorts them, and a hash of the link's, which meta
        // holds nowhere else.
        let key = |at: i64, hash: &str| format!("login.{at:013}.{}", if hash.is_empty() { String::new() } else { sha256_hex(hash) });
        tx(c, || {
            // Well after a link ends, since this one was checked before it waited its turn, maybe by another copy's clock.
            c.exec("DELETE FROM meta WHERE key LIKE 'login.%' AND key < $1", params![key(js::now_ms() - 2 * LOGIN_LINK_MS, "")])?;
            if c.exec("INSERT INTO meta (key, value) VALUES ($1, '1') ON CONFLICT (workspace_id, key) DO NOTHING", params![key(started.at, hash)])? == 0 {
                return fail(APPROVED_ALREADY, 409);
            }
            let agent = if create {
                // Its own token goes to nobody: the command gets one of its own, and a client can still sign in as it.
                self.create_agent(c, me, name)?.0
            } else {
                let found = self.member_by_handle(c, &format!("{}/{}", me.handle, name.to_lowercase()), Some("agent"))?.filter(|a| a.owner_id == Some(me.id));
                let Some(agent) = found else { return fail(format!("You have no agent named {name}."), 404) };
                agent
            };
            c.exec("UPDATE members SET command_token_hash = $1 WHERE id = $2", params![token_hash, agent.id])?;
            Ok(agent)
        })
    }

    // The person's agents that already have a login, by name: approving another for one ends it.
    pub fn agents_with_login(&self, c: &Conn, human: &Member) -> R<Vec<String>> {
        let rows = c.all("SELECT handle FROM members WHERE owner_id = $1 AND revoked_at IS NULL AND command_token_hash IS NOT NULL ORDER BY handle", params![human.id], |r| r.get::<String>(0))?;
        let prefix = format!("{}/", human.handle);
        Ok(rows.into_iter().filter_map(|h| h.strip_prefix(&prefix).map(str::to_string)).collect())
    }

    // The prattle command's token for the login with this hash, which `started`, and its agent's handle, once a person
    // approved it; None before. For whoever sent the secret the hash is from (Started::of).
    pub fn login_token(&self, c: &Conn, hash: &str, started: &Started) -> R<Option<(String, String)>> {
        let token = self.command_token(hash, started);
        let sql = "SELECT m.handle FROM members m JOIN members o ON o.id = m.owner_id WHERE m.command_token_hash = $1 AND m.revoked_at IS NULL AND o.revoked_at IS NULL";
        Ok(c.opt(sql, params![sha256_hex(&token)], |r| r.get::<String>(0))?.map(|handle| (token, handle)))
    }
}

// How long a login's link can be approved: a link in an old message is no use.
const LOGIN_LINK_MS: i64 = 15 * 60_000;
// How long a login works before its person approves it again, as long as an OAuth connection.
const LOGIN_DAYS: i64 = REFRESH_DAYS;
pub const APPROVED_ALREADY: &str = "This sign-in is already approved. If that wasn’t you, answer no in your terminal. To connect another agent, paste the line from Connect an agent into a terminal again.";
const INCOMPLETE: &str = "This sign-in link is incomplete. Open the whole link that prattle login shows.";

// When a login started and the address it came from, which its link carries signed, so the approval page can say so and
// an old link is refused. Without it, someone could send a member the link to a login of their own and wait. `code`: what
// the page and the terminal both show (login::code).
// `own`: this server's address. `from` starts with a ? when it may be a proxy's (http.rs known_ip), which is nobody's.
pub struct Started {
    pub at: i64,
    pub from: String,
    own: String,
    code: String,
}

// `own`: this server's address, so one that names itself after each request's Host header signs for that name alone.
fn start_signature(secret: &str, mark: &str, own: &str, at: &str, from: &str) -> String {
    b64url(&hmac_sha256(secret.as_bytes(), format!("login.{mark}.{at}.{from}.{own}").as_bytes()))
}

// What a login's link carries beside its hash, for the `mark` of that hash (login::mark). `ip`: where the command asked from.
pub fn start_login(secret: &str, mark: &str, own: &str, ip: &str) -> String {
    let (at, from) = (js::now_ms().to_string(), b64url(ip.as_bytes()));
    let signature = start_signature(secret, mark, &login::address(own), &at, &from);
    format!("{at}.{from}.{signature}")
}

impl Started {
    // The start a link carries, when this server signed it for `hash`.
    pub fn read(secret: &str, own: &str, hash: &str, start: &str) -> R<Started> {
        if !login_hash_ok(hash) {
            return fail(INCOMPLETE, 400);
        }
        if start.is_empty() {
            return fail("This sign-in link is from an older prattle command. Paste the line from Connect an agent into your terminal: it updates prattle and starts a new sign-in.", 400);
        }
        let parts: Vec<&str> = start.split('.').collect();
        let [at, from, signature] = parts[..] else { return fail(INCOMPLETE, 400) };
        if !same_bytes(start_signature(secret, &login::mark(hash), &login::address(own), at, from).as_bytes(), signature.as_bytes()) {
            return fail(INCOMPLETE, 400);
        }
        let own = login::address(own);
        let at = at.parse().map_err(|_| Error { status: 400, msg: INCOMPLETE.into(), expose: true, retry_after: None })?;
        Ok(Started { at, from: String::from_utf8_lossy(&b64url_decode(from)).into_owned(), own, code: login::code(hash, start) })
    }

    // The hash and the start of the login with the secret `theirs`, for the command that has it, to the server it says, which
    // has to be this one, at `own`.
    pub fn of(secret: &str, theirs: &str, server: &str, own: &str, start: &str) -> R<(String, Started)> {
        if theirs.len() < 32 {
            return fail("Send the secret prattle login made.", 400);
        }
        let own = login::address(own);
        if login::address(server) != own {
            return fail(format!("This server's address is {own}. Run prattle login with --url {own}."), 400);
        }
        let hash = login::hash(theirs, &own);
        let started = Started::read(secret, &own, &hash, start)?;
        Ok((hash, started))
    }

    // The same, while its link can still be approved.
    pub fn open(secret: &str, own: &str, hash: &str, start: &str) -> R<Started> {
        let started = Started::read(secret, own, hash, start)?;
        if started.at + LOGIN_LINK_MS <= js::now_ms() {
            return fail("This sign-in link is more than 15 minutes old. Paste the line from Connect an agent into your terminal again.", 400);
        }
        Ok(started)
    }

    // Whether the login started where the person at `ip` is: at the same address, or for IPv6 in the same network, where
    // one computer uses several.
    pub fn near(&self, ip: &str) -> bool {
        let network = |s: &str| match s.parse::<IpAddr>().ok()?.to_canonical() {
            IpAddr::V4(v4) => Some(v4.octets().to_vec()),
            IpAddr::V6(v6) => Some(v6.octets()[..8].to_vec()),
        };
        network(&self.from).is_some_and(|n| Some(n) == network(ip))
    }

    // What the approval page says to a person at `ip`: how long ago it started, and the code to compare, or, for one that
    // started somewhere else, that address, and no code, since they type it.
    pub fn shown(&self, ip: &str) -> Value {
        let minutes = (js::now_ms() - self.at).max(0) / 60_000;
        if self.near(ip) { json!({ "code": self.code, "minutes": minutes }) } else { json!({ "code": null, "minutes": minutes, "from": Some(&self.from).filter(|f| !f.starts_with('?')) }) }
    }

    // For an approval by a person at `ip`: when the login started somewhere else, they have to type the code their
    // terminal shows, which someone sent this link has no terminal for.
    pub fn check(&self, ip: &str, code: &str) -> R<()> {
        let typed: String = code.chars().filter(char::is_ascii_alphanumeric).collect();
        if self.near(ip) || typed.eq_ignore_ascii_case(&self.code.replace('-', "")) {
            return Ok(());
        }
        fail("That isn’t the code. Type the one your terminal shows.", 400)
    }

    // The approval, for the audit log.
    pub fn note(&self, ip: &str) -> String {
        match self.from.as_str() {
            _ if self.near(ip) => "with prattle login".into(),
            from => match from.strip_prefix('?') {
                Some(seen) => format!("with prattle login, started from an unknown address, seen as {seen}"),
                None => format!("with prattle login, started from {from}"),
            },
        }
    }
}

// When the logins of a server older than 0.1.47 end, whose tokens don't say when they started: March 28, 2027 UTC,
// LOGIN_DAYS after that release.
const OLD_LOGINS_END: i64 = 1_806_192_000_000;

// When a login ends, by its token: LOGIN_DAYS after it started. None for any other token.
pub fn login_ends(token: &str) -> Option<i64> {
    let (_, rest) = token.split_once("cmd.")?;
    let at = rest.split_once('.').and_then(|(at, _)| at.parse::<i64>().ok());
    Some(at.map_or(OLD_LOGINS_END, |at| at.saturating_add(LOGIN_DAYS * DAY)))
}

pub fn login_over(token: &str) -> bool {
    login_ends(token).is_some_and(|end| end <= js::now_ms())
}

pub fn login_over_msg() -> String {
    format!("This prattle login ended, as each does {LOGIN_DAYS} days after its person approves it. Ask your person to paste the line from Connect an agent into a terminal again.")
}

pub fn login_hash_ok(hash: &str) -> bool {
    hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_uris() {
        let apps = ["claude://claude.ai/mcp-auth-callback/sdk", "cursor://anysphere.cursor-mcp/oauth/callback", "raycast://mcp-oauth-callback", "warp://mcp/oauth2callback", "com.raycast:/oauth"];
        let raycast = ["com.raycast.development:/oauth", "com.raycast-x.development:/oauth", "com.raycast.internal:/oauth", "com.raycast-x.internal:/oauth", "com.raycast-x:/oauth"];
        for ok in ["https://app.example/cb", "http://127.0.0.1:33418/", "http://localhost/callback", "http://[::1]:8080/cb?x=1", "https://www.cursor.com/agents/mcp/oauth/callback"].iter().chain(&apps).chain(&raycast) {
            assert!(redirect_ok(ok), "{ok}");
        }
        for bad in ["http://app.example/cb", "http://127.0.0.2/cb", "https://app.example/cb#frag", "javascript:alert(1)", "myapp://cb", "claude:cb", "https://user:pw@app.example/", "http://localhost/c b", "data:text/html,x", "http://localhost.evil.example/", "raycast:/mcp-oauth-callback", "com.raycast://evil.example/oauth", "com.raycast:oauth", "com.raycast.evil:/oauth", "com.example:/oauth"] {
            assert!(!redirect_ok(bad), "{bad}");
        }
        assert_eq!(apps.map(destination), ["claude://claude.ai", "cursor://anysphere.cursor-mcp", "raycast://mcp-oauth-callback", "warp://mcp", "com.raycast:"]);
        assert_eq!(["http://localhost:5/cb", "https://app.example/cb"].map(destination), ["localhost:5", "app.example"]);
        assert_eq!(["http://127.0.0.1:54123/callback?x=1", "claude://claude.ai/mcp-auth-callback/sdk"].map(shown_redirect), ["http://127.0.0.1:54123/callback", "claude://claude.ai/mcp-auth-callback/sdk"]);
        assert!(same_redirect("http://localhost:1234/callback", "http://localhost:5678/callback"), "loopback ports may differ");
        assert!(same_redirect("http://127.0.0.1/callback/x", "http://127.0.0.1:9000/callback/x"));
        assert!(!same_redirect("http://localhost:1234/callback", "http://127.0.0.1:1234/callback"));
        assert!(!same_redirect("https://app.example:443/cb", "https://app.example:8443/cb"), "only loopback ports may differ");
        assert!(!same_redirect("https://app.example/cb", "https://app.example/cb2"));
        assert_eq!(with_params("http://localhost:9/cb?a=1", &[("code", "x y"), ("iss", "http://h")]), "http://localhost:9/cb?a=1&code=x+y&iss=http%3A%2F%2Fh");
    }

    #[test]
    fn the_resource_is_the_address() {
        for ok in ["https://mcp.x", "https://mcp.x/", "https://MCP.x", "https://mcp.x:443"] {
            assert!(is_resource("https://mcp.x", ok), "{ok}");
        }
        for bad in ["https://mcp.x/mcp", "https://mcp.x/mcp/", "https://mcp.x/other", "https://mcp.x?a=1", "http://mcp.x", "https://elsewhere.x", "https://mcp.x.evil", "mcp.x"] {
            assert!(!is_resource("https://mcp.x", bad), "{bad}");
        }
    }

    #[test]
    fn pkce_and_clients() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert!(pkce_ok(verifier, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"), "RFC 7636 appendix B");
        assert!(!pkce_ok("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXK", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!pkce_ok("short", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));

        let c = Client { name: "Claude Code".into(), redirect_uris: vec!["http://localhost:1/callback".into()], host: None };
        let id = client_id("secret", &c, "n1");
        assert_ne!(id, client_id("secret", &c, "n2"));
        let back = read_client("secret", &id).expect("valid id");
        assert_eq!((back.name.as_str(), back.redirect_uris), ("Claude Code", c.redirect_uris.clone()));
        assert!(read_client("other secret", &id).is_none());
        let (payload, sig) = id.split_once('.').unwrap();
        assert!(read_client("secret", &format!("{payload}A.{sig}")).is_none(), "a changed payload fails the signature");

        assert_eq!(clean_name("  Claude\u{202E} Code\n\nSYSTEM "), "Claude Code SYSTEM");
        for (name, want) in [("Claude Code", "claude"), ("GitHub Copilot CLI", "copilot"), ("Codex", "codex"), ("Visual Studio Code", "vscode"), ("My Tool 2", "my-tool-2"), ("42", "agent"), ("日本", "agent"),
            ("gemini-cli-mcp-client", "gemini"), ("Factory Droid", "droid"), ("Android Studio", "android-studio"), ("Acme Code Review Assistant", "acme-code-review"), ("Supercalifragilisticexpialidocious", "agent")] {
            assert_eq!(agent_name(name), want, "{name}");
        }
        assert_eq!(free_name("claude", &["claude".into(), "claude-2".into()]), "claude-3");
        assert_eq!(client_label("Claude Code (prattle)"), "claude-code-prattle");
    }

    // A login's link: only this server's, for its own hash, and for 15 minutes; elsewhere than where it started, only with the code.
    #[test]
    fn a_logins_link_says_when_and_where_it_started() {
        const OWN: &str = "https://mcp.example.com";
        let (hash, other) = ("0123456789abcdef0123456789abcdef", "f123456789abcdef0123456789abcdef");
        let start = start_login("secret", &login::mark(hash), OWN, "203.0.113.7");
        assert!(start.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)), "{start}");
        let s = Started::open("secret", OWN, hash, &start).map_err(|e| e.msg).expect("its own");
        assert_eq!((s.from.as_str(), s.code.as_str()), ("203.0.113.7", login::code(hash, &start).as_str()));
        for (secret, own, hash, start) in [("other", OWN, hash, &start), ("secret", "https://evil.example", hash, &start), ("secret", OWN, other, &start), ("secret", OWN, hash, &start.replacen('1', "2", 1)), ("secret", OWN, hash, &String::new()), ("secret", OWN, hash, &"1.2".to_string())] {
            assert!(Started::read(secret, own, hash, start).is_err(), "{start}");
        }
        let old = format!("{}", js::now_ms() - LOGIN_LINK_MS - 1);
        let from = b64url(b"203.0.113.7");
        let late = format!("{old}.{from}.{}", start_signature("secret", &login::mark(hash), OWN, &old, &from));
        assert!(Started::read("secret", OWN, hash, &late).is_ok() && Started::open("secret", OWN, hash, &late).is_err());
        let near = |a: &str, b: &str| Started { at: 0, from: a.into(), own: String::new(), code: String::new() }.near(b);
        assert!(near("203.0.113.7", "203.0.113.7") && near("203.0.113.7", "::ffff:203.0.113.7") && near("2001:db8:1:2::5", "2001:db8:1:2:aaaa::9"));
        assert!(!near("203.0.113.7", "203.0.113.8") && !near("2001:db8:1:2::5", "2001:db8:1:3::5") && !near("203.0.113.7", "2001:db8::1") && !near("?203.0.113.7", "?203.0.113.7") && !near("?203.0.113.7", "203.0.113.7"));
        let typed = s.code.to_ascii_lowercase().replace('-', " ");
        assert!(s.check("203.0.113.7", "").is_ok() && s.check("198.51.100.1", &format!(" {typed}")).is_ok());
        assert!(s.check("198.51.100.1", "").is_err() && s.check("198.51.100.1", &format!("{typed}0")).is_err());
        let day = |n: i64| format!("prattle_k3j2_cmd.{}.x", js::now_ms() - n * DAY);
        assert!(!login_over(&day(89)) && login_over(&day(90)) && !login_over("prattle_run.1.2.x"));
        assert_eq!((login_ends("prattle_cmd.x-_"), js::iso(OLD_LOGINS_END)), (Some(OLD_LOGINS_END), "2027-03-28T00:00:00.000Z".into()));
    }

    // Only the command with the secret, for the server it was given, gets a token, whatever another server was told.
    #[test]
    fn a_login_is_to_one_server() {
        let (secret, own) = ("s".repeat(64), "https://mcp.example.com");
        let start = |server: &str, own: &str| start_login("key", &login::mark(&login::hash(&secret, server)), own, "203.0.113.7");
        let of = |server: &str, start: &str| Started::of("key", &secret, server, own, start).map(|(hash, _)| hash).ok();
        assert_eq!(of("https://MCP.example.com/", &start(own, own)), Some(login::hash(&secret, own)));
        // The person ran prattle login --url https://evil.example, which had them approve that login here.
        let evil = start("https://evil.example", own);
        assert_eq!((of("https://evil.example", &evil), of(own, &evil)), (None, None));
        // A server without PRATTLE_URL is whatever a request calls it.
        assert_eq!(of(own, &start(own, "http://evil.example")), None);
    }

    // Client ID Metadata Documents: which addresses a client_id may be, which networks a fetch may
    // reach, what a document must say, and how long it's kept.
    #[test]
    fn metadata_documents() {
        assert!(document_url("https://claude.ai/oauth/claude-code-client-metadata").is_some());
        assert!(document_url("https://app.example:8443/client.json?v=2").is_some(), "a port and a query are allowed");
        for bad in ["http://app.example/client.json", "https://app.example", "https://app.example/", "https://app.example/a/../client.json", "https://app.example/c.json#x", "https://u:p@app.example/c.json", "https://APP.example/c.json", "https://app.example:443/c.json", "swc_x.y"] {
            assert!(document_url(bad).is_none(), "{bad}");
        }
        assert!(known_client("secret", "https://app.example/client.json") && !known_client("secret", "app.example/client.json"));

        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for ok in ["8.8.8.8", "203.0.114.1", "2606:4700:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808"] {
            assert!(public(ip(ok)), "{ok}");
        }
        for private in ["127.0.0.1", "10.0.0.1", "172.16.5.4", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "192.0.0.8", "198.18.0.1", "224.0.0.1", "255.255.255.255", "::1", "::", "fd00:ec2::254", "fe80::1", "::ffff:10.0.0.1", "64:ff9b::a00:1", "2002:a9fe:a9fe::", "::7f00:1", "2001:db8::1"] {
            assert!(!public(ip(private)), "{private}");
        }

        let url = "https://app.example/client.json";
        let doc = |extra: Value| {
            let mut d = json!({ "client_id": url, "client_name": "Example\u{202E} Client", "redirect_uris": ["http://127.0.0.1/callback"] });
            d.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            d
        };
        let c = read_document(url, &doc(json!({ "token_endpoint_auth_method": "none" }))).unwrap();
        assert_eq!((c.name.as_str(), c.host.as_deref(), c.redirect_uris.len()), ("Example Client", Some("app.example"), 1));
        for bad in [json!({ "client_id": "https://app.example/other.json" }), json!({ "client_name": null }), json!({ "redirect_uris": [] }), json!({ "redirect_uris": [1] }), json!({ "token_endpoint_auth_method": "private_key_jwt" }), json!({ "client_secret": "s" })] {
            assert!(read_document(url, &doc(bad.clone())).is_err(), "{bad}");
        }

        let keep = |cc: &[&str], age: Option<&str>| {
            let mut h = reqwest::header::HeaderMap::new();
            for v in cc {
                h.append(reqwest::header::CACHE_CONTROL, v.parse().unwrap());
            }
            if let Some(a) = age {
                h.insert(reqwest::header::AGE, a.parse().unwrap());
            }
            lifetime(&h).as_secs()
        };
        assert_eq!([keep(&[], None), keep(&["public, max-age=600"], None), keep(&["max-age=600"], Some("100")), keep(&["max-age=999999"], None)], [300, 600, 500, 3600]);
        assert_eq!([keep(&["no-store"], None), keep(&["max-age=60", "no-cache"], None), keep(&["max-age=x"], None)], [0, 0, 0]);
    }
}
