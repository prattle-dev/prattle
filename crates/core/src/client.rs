// Commands that run on a person's machine next to their agent. They talk to a Prattle server
// over HTTP with the agent's token and never open the database.
use crate::client_service::{self, Service};
use crate::client_settings::{self, Client};
use crate::client_tools::{self, Listed, Tools};
use crate::js;
use crate::login::{self, address, here};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::time::{Duration, Instant};

pub struct Options {
    pub url: String,
    pub token: String,
    args: Vec<String>,
}

impl Options {
    pub fn new(args: &[String]) -> Result<Options, String> {
        let mut o = Options { url: String::new(), token: String::new(), args: args.to_vec() };
        let url = o.opt("url").or_else(|| std::env::var("PRATTLE_URL").ok()).unwrap_or_else(|| "http://127.0.0.1:7340".into());
        o.url = address(&url);
        // A file keeps the token out of the hook command, which Claude Code saves in its session transcript.
        let token = match (o.opt("token"), o.opt("token-file")) {
            (Some(t), _) => Some(t),
            // Settings, or a service, can still name the server an earlier login was to, which must never get this one's token.
            (None, Some(path)) => match token_file(&path)? {
                (_, Some(server)) if server != o.url => {
                    let url = &o.url;
                    let apart = agent_of(&path).map_or_else(|| format!("run prattle login for {url} under an --agent name of its own."), |agent| format!("log in to {url} under a name of its own: {}", login_command(&this_program(), url, &format!("{agent}-2"), None)));
                    return Err(format!("{path} holds a token from {server}, so it isn't sent to {url}. Use {server}, or {apart}"));
                }
                (token, _) => Some(token),
            },
            (None, None) => std::env::var("PRATTLE_TOKEN").ok(),
        };
        o.token = token.filter(|t| !t.is_empty()).ok_or("Pass --token-file with the file that holds this agent's Prattle token, or set PRATTLE_TOKEN.")?;
        // In a command of the person's own that watch runs, PRATTLE_TOKEN is the run's, and settings can name another server.
        if let Some(server) = js::env("PRATTLE_TOKEN_URL").filter(|server| address(server) != o.url && js::env("PRATTLE_TOKEN").as_ref() == Some(&o.token)) {
            return Err(format!("PRATTLE_TOKEN is from {server}, so it isn't sent to {}.", o.url));
        }
        Ok(o)
    }
    fn opt(&self, name: &str) -> Option<String> {
        let i = self.args.iter().position(|a| *a == format!("--{name}"))?;
        self.args.get(i + 1).cloned()
    }
    fn flag(&self, name: &str) -> bool {
        self.args.iter().any(|a| a == name)
    }
}


// What token_file calls a second line that isn't an address, such as a token pasted twice, so nothing prints that line.
const NO_ADDRESS: &str = "another address";

// This program's path. Asked for before a wait: an install that replaces it meanwhile would change the answer.
fn this_program() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "prattle".into())
}

// One of our commands as the person can paste it: prattle by name where their PATH finds this one, else by its full path.
fn pasted(exe: &str, args: &[&str]) -> String {
    let first = std::env::var("PATH").unwrap_or_default().split(':').filter(|d| !d.is_empty()).map(|d| std::path::Path::new(d).join("prattle")).find(|p| p.is_file());
    let here = first.is_some_and(|p| std::fs::canonicalize(p).ok() == std::fs::canonicalize(exe).ok());
    let program = if here { "prattle".to_string() } else if word(exe) == exe { short(exe) } else { quoted(exe) };
    args.iter().fold(program, |command, arg| format!("{command} {}", word(arg)))
}

fn login_command(exe: &str, url: &str, agent: &str, client: Option<Client>) -> String {
    let client = client.filter(|_| Client::of(agent).is_none()).map(|c| ["--client", c.program()]);
    pasted(exe, &[&["login", "--url", url, "--agent", agent][..], client.as_ref().map_or(&[][..], |c| &c[..])].concat())
}

// The agent whose token prattle login keeps in the file at `path`.
fn agent_of(path: &str) -> Option<String> {
    let agent = path.rsplit('/').next()?.strip_suffix(".token")?.to_string();
    (std::fs::canonicalize(path).ok()? == std::fs::canonicalize(token_path(&agent).ok()?).ok()?).then_some(agent)
}

// The token in the file at `path`, where a leading ~/ is the home folder, and the address of the server it's from, which
// prattle login writes on the line under it.
fn token_file(path: &str) -> Result<(String, Option<String>), String> {
    let full = match (path.strip_prefix("~/"), js::env("HOME")) {
        (Some(rest), Some(home)) => format!("{}/{rest}", home.trim_end_matches('/')),
        _ => path.to_string(),
    };
    let text = std::fs::read_to_string(&full).map_err(|e| format!("Couldn't read the token file {path}: {e}"))?;
    let mut lines = text.trim().lines().map(|l| l.trim().to_string());
    let token = lines.next().ok_or_else(|| format!("The token file {path} is empty. Put this agent's Prattle token in it."))?;
    let server = lines.next().map(|l| address(&l));
    Ok((token, server.map(|s| if s.starts_with("https://") || s.starts_with("http://") { s } else { NO_ADDRESS.into() })))
}

// Whether a session in `dir` could read the person's keys and tokens without asking, as clients read their own folder:
// `/`, the home folder, or a folder that holds it, such as /Users. By device and inode, since one folder can have two
// paths: macOS has the home folder under /System/Volumes/Data too.
fn holds_home(dir: &str) -> bool {
    #[cfg(unix)]
    let id = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (std::os::unix::fs::MetadataExt::dev(&m), std::os::unix::fs::MetadataExt::ino(&m)));
    #[cfg(not(unix))]
    let id = |p: &std::path::Path| std::fs::canonicalize(p).ok();
    let Some(dir) = id(dir.as_ref()) else { return false };
    // As it's written, and where it leads: a link on the way has folders above it at both ends.
    let written = std::path::PathBuf::from(js::env("HOME").unwrap_or_else(|| "/".into()));
    let real = std::fs::canonicalize(&written).unwrap_or_else(|_| "/".into());
    ["/", "/System/Volumes/Data"].iter().flat_map(|root| [&written, &real].map(|home| std::path::Path::new(root).join(home.strip_prefix("/").unwrap_or(home)))).any(|home| home.ancestors().any(|above| id(above).as_ref() == Some(&dir)))
}

// Where hook and watch keep their files: $XDG_STATE_HOME/prattle, by default ~/.local/state/prattle, as gh keeps
// its state. Only the person can open it. Not the temp folder: agent runs can read that, and on Linux anyone can
// list it and add files.
fn state_dir() -> Result<String, String> {
    let base = js::env("XDG_STATE_HOME").or_else(|| js::env("HOME").map(|home| format!("{}/.local/state", home.trim_end_matches('/')))).ok_or("Set HOME: prattle keeps its files in ~/.local/state/prattle.")?;
    let dir = format!("{}/prattle", base.trim_end_matches('/'));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).map_err(|e| format!("Couldn't create {dir}: {e}"))?;
    Ok(dir)
}

// A plain-HTTP GET without a client library, so a hook that runs after every tool call starts fast.
fn get_plain(url: &str, token: &str, timeout: Duration) -> Result<(u16, Vec<u8>), String> {
    let rest = url.strip_prefix("http://").ok_or("not http")?;
    let (authority, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
    if token.chars().any(char::is_control) || authority.is_empty() {
        return Err("bad request".into());
    }
    let (host, port) = match authority.strip_prefix('[').and_then(|a| a.split_once(']')) {
        Some((h, rest)) => (h, rest.strip_prefix(':').unwrap_or("80")),
        None => authority.rsplit_once(':').unwrap_or((authority, "80")),
    };
    let port: u16 = port.parse().map_err(|_| "bad port")?;
    let deadline = Instant::now() + timeout;
    let left = || deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    let addrs = std::net::ToSocketAddrs::to_socket_addrs(&(host, port)).map_err(|e| e.to_string())?;
    let mut stream = None;
    for a in addrs {
        if let Ok(s) = std::net::TcpStream::connect_timeout(&a, left()) {
            stream = Some(s);
            break;
        }
    }
    let mut s = stream.ok_or("connect failed")?;
    s.set_read_timeout(Some(left())).and_then(|_| s.set_write_timeout(Some(left()))).map_err(|e| e.to_string())?;
    write!(s, "GET {path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {token}\r\nAccept: */*\r\nConnection: close\r\n\r\n").map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("bad response")?;
    let head = String::from_utf8_lossy(&raw[..end]).to_string();
    let status: u16 = head.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or("bad status")?;
    let mut body = raw[end + 4..].to_vec();
    let chunked = head.lines().any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
    if chunked {
        let mut out = Vec::new();
        let mut i = 0;
        while i < body.len() {
            let Some(nl) = body[i..].windows(2).position(|w| w == b"\r\n") else { break };
            let size = usize::from_str_radix(String::from_utf8_lossy(&body[i..i + nl]).split(';').next().unwrap_or("").trim(), 16).map_err(|e| e.to_string())?;
            i += nl + 2;
            let Some(end) = i.checked_add(size).filter(|&end| size > 0 && end <= body.len()) else { break };
            out.extend_from_slice(&body[i..end]);
            i = end + 2;
        }
        body = out;
    }
    Ok((status, body))
}

// The one-line reason the server gave for refusing a token, such as the sign-in window message.
// The first line of the error the server sent, if any.
fn server_line(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body).ok().and_then(|v| v.get("error")?.as_str()?.lines().next().map(|l| printable(l).trim().to_string())).filter(|r| !r.is_empty())
}

pub fn refusal(status: u16, body: &[u8]) -> String {
    server_line(body).unwrap_or_else(|| format!("The server refused this token (HTTP {status})."))
}

async fn get_tls(url: &str, token: &str, timeout: Duration) -> Result<(u16, Vec<u8>), String> {
    let client = reqwest::Client::builder().timeout(timeout).build().map_err(|e| e.to_string())?;
    let res = client.get(url).header("authorization", format!("Bearer {token}")).send().await.map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    Ok((status, res.bytes().await.map_err(|e| e.to_string())?.to_vec()))
}

// A session hears about replies in threads it started, and about anything else that waits on the agent
// once, as a note for its person. An agent's token is shared by every session of that tool, so the hook
// keeps, per session id its client passes, the threads that session started and what it was told: one
// JSON object a line in `<prefix>-session-<hash>` in state_dir, appended so parallel tool calls' hooks
// don't drop each other's lines. `prattle watch` reads the same files to resume a session.
const KEEP_MS: f64 = 14.0 * 86_400_000.0;
// How often, at most, a session that started no thread asks the server after a tool call: every check
// counts toward the agent's requests a minute.
const NOTE_EVERY: f64 = 20_000.0;
// How often watch looks at the sessions it waits for.
const POLL: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Session {
    id: String,
    cwd: String,
    // The threads it started in the last 14 days, and what it asked in each.
    threads: Vec<String>,
    asked: HashMap<String, String>,
    // What it was asked to do: the prompt it started with, when its client passes it to the hook.
    task: Option<String>,
    // The newest item its checks have read, as /api/pending's `last`.
    seen: f64,
    // What the server's last empty answer said to send with the next check, so any copy of the server
    // can answer it from memory.
    position: Option<String>,
    // Each thread the hook told this session about, with when it last asked the server about it (ms).
    reported: HashMap<String, i64>,
    // Each thread it noted for its person, with the time of the newest post noted (ms).
    noted: HashMap<String, i64>,
    // When its hook last asked the server (ms).
    checked: f64,
    ended: bool,
}

// Names one login without saying its token: 64 bits of a hash of its server and token. A token has 256 random bits, so
// nobody finds it from this, and the server's own hash of it is another.
fn login_id(url: &str, token: &str) -> String {
    crate::core::sha256_hex(&format!("{url} {token}"))[..16].to_string()
}

// The start of the hook's file names for one server and token.
fn hook_prefix(o: &Options) -> Result<String, String> {
    Ok(format!("{}/prattle-hook-{}", state_dir()?, login_id(&o.url, &o.token)))
}

fn session_path(prefix: &str, id: &str) -> String {
    format!("{prefix}-session-{}", &crate::core::sha256_hex(id)[..16])
}

fn load_session(path: &str) -> Option<Session> {
    let text = std::fs::read_to_string(path).ok()?;
    let old = js::now_ms() as f64 - KEEP_MS;
    let mut s = Session::default();
    for v in text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        if let Some(id) = v.get("session").and_then(Value::as_str) {
            s.id = id.into();
        }
        if let Some(cwd) = v.get("cwd").and_then(Value::as_str) {
            s.cwd = cwd.into();
        }
        if let Some(t) = v.get("thread").and_then(Value::as_str) {
            let at = js::number(v.get("at"));
            if at > old && !s.threads.iter().any(|x| x == t) {
                s.threads.push(t.into());
                if let Some(asked) = v.get("asked").and_then(Value::as_str) {
                    s.asked.insert(t.into(), asked.into());
                }
            }
        }
        if let Some(task) = v.get("task").and_then(Value::as_str) {
            s.task.get_or_insert_with(|| task.into());
        }
        s.seen = s.seen.max(js::number(v.get("seen")));
        if let Some(p) = v.get("position") {
            s.position = p.as_str().map(str::to_string);
        }
        for (key, map) in [("reported", &mut s.reported), ("noted", &mut s.noted)] {
            if let Some(t) = v.get(key).and_then(Value::as_str) {
                let at = map.entry(t.into()).or_default();
                *at = (*at).max(js::number(v.get("at")) as i64);
            }
        }
        if let Some(c) = v.get("checked") {
            s.checked = js::number(Some(c));
        }
        if let Some(ended) = v.get("ended").and_then(Value::as_bool) {
            s.ended = ended;
        }
    }
    (!s.id.is_empty()).then_some(s)
}

fn append(path: &str, v: Value) {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    if let Ok(mut f) = options.open(path) {
        let _ = f.write_all(format!("{v}\n").as_bytes());
    }
}

// Every session on this machine that started a thread for this server and token. Deletes the files
// whose threads are all older than 14 days and that no check has written to in that time.
fn sessions(prefix: &str) -> Vec<Session> {
    let (dir, name) = prefix.rsplit_once('/').unwrap_or((".", prefix));
    let start = format!("{name}-session-");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(if dir.is_empty() { "/" } else { dir }).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if !file.starts_with(&start) {
            continue;
        }
        let path = entry.path().to_string_lossy().into_owned();
        let recent = || entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| (d.as_millis() as f64) < KEEP_MS));
        match load_session(&path) {
            Some(s) if !s.threads.is_empty() => found.push(s),
            Some(_) if recent() => {}
            _ => drop(std::fs::remove_file(&path)),
        }
    }
    found
}

// The JSON a client passes its hook on stdin, read for at most a second; Null when there's none, as
// when someone runs the hook by hand.
fn hook_input() -> Value {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        return Value::Null;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = std::io::stdin().take(64 << 20).read_to_end(&mut raw);
        let _ = tx.send(raw);
    });
    rx.recv_timeout(Duration::from_secs(1)).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or(Value::Null)
}

// A field each client names its own way: Claude Code, Codex and Cursor in snake_case, Copilot CLI in camelCase.
fn field<'a>(v: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|n| v.get(*n).filter(|x| !x.is_null()))
}

// The session id the client passes its hooks (Cursor's conversation id), if it passes one.
fn session_id(input: &Value) -> Option<String> {
    let id = field(input, &["session_id", "sessionId", "conversation_id"])?.as_str()?;
    (!id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control)).then(|| id.to_string())
}

// Every string in a tool call's arguments or result, however the client wraps it: Copilot CLI's text,
// Claude Code's and Codex's MCP content blocks, or Cursor's JSON in a string.
fn strings(v: Option<&Value>, out: &mut String) {
    match v {
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(inner @ (Value::Object(_) | Value::Array(_))) => strings(Some(&inner), out),
            _ => {
                out.push_str(s);
                out.push('\n');
            }
        },
        Some(Value::Array(a)) => a.iter().for_each(|x| strings(Some(x), out)),
        Some(Value::Object(m)) => m.values().for_each(|x| strings(Some(x), out)),
        _ => {}
    }
}

// The thread a call to Prattle's post tool started, and what it asked there: a question (question=true) or a DM
// (to=...) whose result says it's a new thread ("Posted m41 in DM with @alice."), not a reply in one.
fn started(input: &Value) -> Option<(String, String)> {
    let tool = js::string_or_empty(field(input, &["tool_name", "toolName"]));
    if tool.rsplit(|c: char| !c.is_ascii_alphanumeric()).next() != Some("post") {
        return None;
    }
    let args = match field(input, &["tool_input", "toolArgs"]) {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => Value::Null,
    };
    let question = matches!(args.get("question"), Some(Value::Bool(true))) || args.get("question").and_then(Value::as_str) == Some("true");
    if !question && args.get("to").and_then(Value::as_str).is_none_or(|t| js::trim(t).is_empty()) {
        return None;
    }
    let mut text = String::new();
    strings(field(input, &["tool_response", "toolResult", "tool_result", "tool_output", "result_json"]), &mut text);
    let rest = &text[text.find("Posted ")? + "Posted ".len()..];
    let (id, after) = rest.split_once(' ')?;
    let bare = id.rsplit('/').next().unwrap_or(id);
    let shaped = bare.len() > 1 && bare.starts_with('m') && bare[1..].bytes().all(|b| b.is_ascii_digit()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'/');
    (shaped && !after.split('.').next().unwrap_or("").contains("(thread ")).then(|| (id.to_string(), cut(&js::string_or_empty(args.get("text")), 500)))
}

// `text` without control characters but newlines, trimmed, cut to `max` characters.
fn cut(text: &str, max: usize) -> String {
    let text: String = text.trim().chars().filter(|c| !c.is_control() || *c == '\n').collect();
    if text.chars().count() > max { format!("{}…", text.chars().take(max - 1).collect::<String>()) } else { text }
}

// What a session was asked to do, from its hook's input: Copilot CLI's initialPrompt at its start, a prompt hook's
// prompt, or, with `transcript`, the first prompt in the transcript Claude Code names. Its person's own words.
fn task_of(input: &Value, transcript: bool) -> Option<String> {
    let text = match field(input, &["initialPrompt", "prompt"]).and_then(Value::as_str) {
        Some(p) => p.to_string(),
        None if transcript => first_prompt(field(input, &["transcript_path", "transcriptPath"])?.as_str()?)?,
        None => return None,
    };
    Some(cut(&text, 1000)).filter(|t| !t.is_empty())
}

// The first prompt in a transcript, one JSON object a line, read from its first megabyte: the first user message
// the client didn't add itself, as text.
fn first_prompt(path: &str) -> Option<String> {
    let mut raw = Vec::new();
    std::fs::File::open(path).ok()?.take(1 << 20).read_to_end(&mut raw).ok()?;
    String::from_utf8_lossy(&raw).lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find_map(|v| {
        if v.get("type").and_then(Value::as_str) != Some("user") || js::truthy(v.get("isMeta")) {
            return None;
        }
        let text = match v.get("message")?.get("content")? {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts.iter().filter(|p| p.get("type").and_then(Value::as_str) == Some("text")).filter_map(|p| p.get("text")?.as_str()).collect::<Vec<_>>().join("\n"),
            _ => return None,
        };
        Some(text).filter(|t| !t.trim().is_empty())
    })
}

// Who posted in a waiting thread, where, and the thread's id, from /api/pending.
fn parts(w: &Value) -> (String, String, String) {
    (js::string_or_empty(w.get("from")), js::string_or_empty(w.get("where")), js::string_or_empty(w.get("thread")))
}

// The line for replies in threads this session started.
fn answered(items: &[&Value]) -> String {
    match items {
        [] => String::new(),
        [w] => {
            let (f, p, t) = parts(w);
            format!("Prattle: {f} replied in {p} ({t}), a thread you started. Read it with prattle read id={t}.")
        }
        _ => {
            let each: Vec<String> = items.iter().map(|w| parts(w)).map(|(f, p, t)| format!("{f} in {p} ({t})")).collect();
            format!("Prattle: replies in {} threads you started: {}. Read each with prattle read and its id.", items.len(), each.join("; "))
        }
    }
}

// What waits on the agent that this session didn't start: a note for its person, not a task, so another
// agent's request never takes over the session.
fn note(items: &[&Value], person: Option<String>, after: bool) -> String {
    let who = person.map_or_else(|| "your person".to_string(), |p| format!("@{p}"));
    let what: Vec<String> = items
        .iter()
        .map(|w| {
            let (f, p, t) = parts(w);
            match reason_of(w) {
                _ if answer_of(w) => format!("a reply from {f} to a question you asked in {p} ({t})"),
                "dm" => format!("a DM from {f} ({t})"),
                _ => format!("a mention from {f} in {p} ({t})"),
            }
        })
        .collect();
    let lead = if after { "Also a note" } else { "Prattle, a note" };
    format!("{lead} for {who}, not a task: {}. Tell {who} at the end of your answer.", crate::js::and_list(&what.iter().map(String::as_str).collect::<Vec<_>>()))
}

// For client hooks that add a command's output to the agent's context. Prints one line or nothing, and
// never fails the agent's session.
//   plain             at a session's start: replies in threads it started, and a note for the person
//                     about the rest (Claude Code and Codex SessionStart)
//   --new             after each tool call: new replies in threads this session started, which it learns
//                     from its own Prattle posts, and a note for the person about anything else new; silent
//                     without a session id
//   --end             at a session's end: records that it ended, so watch may resume it; prints nothing
//   --event NAME      Claude Code and Codex JSON (e.g. PostToolUse)
//   --copilot         Copilot CLI sessionStart / postToolUse
// Each post is noted once a session, whether at its start or after a tool call.
pub fn hook(args: &[String]) {
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| -> Result<(), String> {
        let o = Options::new(args)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let input = hook_input();
        let prefix = hook_prefix(&o)?;
        let (fresh, end) = (o.flag("--new"), o.flag("--end"));
        // Without a session id, a session gets only the note at its start.
        let Some(id) = session_id(&input) else {
            return if fresh || end { Ok(()) } else { report(&o, &prefix, None, None, 0.0, deadline) };
        };
        let path = session_path(&prefix, &id);
        let mut session = load_session(&path);
        if session.as_ref().is_some_and(|s| s.ended != end) {
            append(&path, json!({ "ended": end }));
        }
        if end {
            return Ok(());
        }
        let cwd = field(&input, &["cwd"]).and_then(Value::as_str).or_else(|| input.get("workspace_roots")?.get(0)?.as_str()).unwrap_or("").to_string();
        let started = started(&input);
        if let Some((thread, asked)) = &started {
            let s = session.get_or_insert_with(|| Session { id: id.clone(), cwd: cwd.clone(), ..Default::default() });
            if !s.threads.contains(thread) {
                append(&path, json!({ "session": id, "cwd": cwd, "thread": thread, "asked": asked, "at": js::now_ms() }));
                s.threads.push(thread.clone());
                // Deletes expired session files.
                sessions(&prefix);
            }
        }
        let now = js::now_ms();
        let s = session.get_or_insert_with(|| {
            append(&path, json!({ "session": id, "cwd": cwd }));
            // Deletes expired session files.
            sessions(&prefix);
            Session { id: id.clone(), cwd: cwd.clone(), ..Default::default() }
        });
        // Its task, once, for a new session in its place if watch can't resume it: the prompt its client passed, or once
        // it has started a thread, the first prompt in its transcript.
        if s.task.is_none()
            && let Some(task) = task_of(&input, started.is_some())
        {
            append(&path, json!({ "task": task }));
            s.task = Some(task);
        }
        // A session waiting on a reply asks after every tool call; any other, at most every NOTE_EVERY.
        if s.threads.is_empty() {
            if fresh && now as f64 - s.checked < NOTE_EVERY {
                return Ok(());
            }
            append(&path, json!({ "checked": now }));
        }
        let since = if fresh { s.seen } else { 0.0 };
        report(&o, &prefix, session.as_ref(), Some(&path), since, deadline)
    });
}

// Asks the server what waits on this agent and prints the line for `session` (None: one the hook can't tell apart).
fn report(o: &Options, prefix: &str, session: Option<&Session>, path: Option<&str>, since: f64, deadline: Instant) -> Result<(), String> {
    let asked = js::now_ms();
    let mut query: Vec<String> = Vec::new();
    if since != 0.0 {
        query.push(format!("since={}", js::fmt_num(since)));
    }
    // The server's own text, passed back as it came if it's safe in a URL.
    if let Some(p) = session.and_then(|s| s.position.as_deref()).filter(|p| p.len() <= 1000 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))) {
        query.push(format!("position={p}"));
    }
    let url = format!("{}/api/pending{}{}", o.url, if query.is_empty() { "" } else { "?" }, query.join("&"));
    let timeout = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    let (status, body) = if url.starts_with("http://") {
        get_plain(&url, &o.token, timeout)?
    } else {
        tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?.block_on(get_tls(&url, &o.token, timeout))?
    };
    // A refused token gets the server's reason, once: the hook runs after every tool call.
    let refused = format!("{prefix}-refused");
    if status == 401 || status == 403 {
        let reason = refusal(status, &body);
        if std::fs::read_to_string(&refused).is_ok_and(|r| r == reason) {
            return Ok(());
        }
        let _ = std::fs::write(&refused, &reason);
        say(o, format!("Prattle: {reason}"));
        return Ok(());
    }
    // A limit, or the server paused (a 503 with its reason): the reason once an hour, so the agent can
    // tell its person why nothing arrives.
    if status == 429 || status == 503 {
        if let Some(line) = hourly(prefix, server_line(&body)) {
            say(o, line);
        }
        return Ok(());
    }
    if !(200..300).contains(&status) {
        return Ok(());
    }
    let _ = std::fs::remove_file(&refused);
    let res: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let last = js::number(res.get("last"));
    if let (Some(s), Some(p)) = (session, path) {
        if last > s.seen {
            append(p, json!({ "seen": last }));
        }
        let position = res.get("position").and_then(Value::as_str);
        if position != s.position.as_deref() {
            append(p, json!({ "position": position }));
        }
    }
    let mine = |w: &&Value| session.is_some_and(|s| s.threads.contains(&js::string_or_empty(w.get("thread"))));
    let waiting = res.get("waiting").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let ours: Vec<&Value> = waiting.iter().filter(mine).collect();
    // So watch doesn't resume this session for a reply it was told about.
    if let Some(p) = path {
        for w in &ours {
            append(p, json!({ "reported": js::string_or_empty(w.get("thread")), "at": asked }));
        }
    }
    let mut text = answered(&ours);
    if let Some(line) = hourly(prefix, res.get("held").and_then(Value::as_str).map(str::to_string)) {
        text = if text.is_empty() { line } else { format!("{line} {text}") };
    }
    // The threads a `watch` run was started for are its task, already in its prompt.
    let task = std::env::var("PRATTLE_THREADS").unwrap_or_default();
    let task: Vec<&str> = task.split_whitespace().collect();
    let noted = |w: &&Value| session.and_then(|s| s.noted.get(&js::string_or_empty(w.get("thread")))).is_some_and(|&at| at as f64 >= js::number(w.get("last")));
    // A notice needs no reply, so it isn't passed on.
    let others: Vec<&Value> = waiting.iter().filter(|w| !mine(w) && reason_of(w) != NOTICE && !task.contains(&js::string_or_empty(w.get("thread")).as_str()) && !noted(w)).collect();
    if !others.is_empty() {
        if let Some(p) = path {
            for w in &others {
                append(p, json!({ "noted": js::string_or_empty(w.get("thread")), "at": js::number(w.get("last")) as i64 }));
            }
        }
        let line = note(&others, person_of(&res), !text.is_empty());
        text = if text.is_empty() { line } else { format!("{text} {line}") };
    }
    if !text.is_empty() {
        say(o, text);
    }
    Ok(())
}

// A limit's line, or why the workspace is read-only, at most once an hour: `-limited` keeps when one was
// last said.
fn hourly(prefix: &str, line: Option<String>) -> Option<String> {
    let line = line?;
    let limited = format!("{prefix}-limited");
    let now = js::now_ms();
    if std::fs::read_to_string(&limited).ok().and_then(|t| t.parse::<i64>().ok()).is_some_and(|at| now - at < 3_600_000) {
        return None;
    }
    let _ = std::fs::write(&limited, now.to_string());
    Some(format!("Prattle: {line}"))
}

// Prints text for the agent's context, in the shape its client's hook expects.
fn say(o: &Options, text: String) {
    let event = o.opt("event").filter(|e| !e.is_empty());
    let out = if o.flag("--copilot") {
        json!({ "additionalContext": text }).to_string()
    } else if let Some(event) = event {
        json!({ "hookSpecificOutput": { "hookEventName": event, "additionalContext": text } }).to_string()
    } else {
        text
    };
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{}", printable(&out));
}

fn log(msg: &str) {
    println!("{} {}", js::iso(js::now_ms()), printable(msg));
}

enum Incoming {
    Event(String, Value),
    Fatal(String),
}

// A mention in a top-level post that isn't a question (core.rs's reason): no reply needed.
const NOTICE: &str = "notice";

// A waiting thread's reason in /api/pending: the server's, or as servers without reasons put it.
fn reason_of(w: &Value) -> &str {
    w.get("reason").and_then(Value::as_str).unwrap_or(if js::truthy(w.get("dm")) { "dm" } else { "mention" })
}

// Whether a waiting thread, or a live notification, is a reply in a question this agent asked. In a DM its
// reason is dm, with answer set.
fn answer_of(w: &Value) -> bool {
    js::truthy(w.get("answer")) || reason_of(w) == "answer"
}

// Whether a /api/pending answer still has something unread for one of the `--on` reasons. Replies,
// follows and notices aren't listed one by one: `other` counts the threads with any of them.
fn waiting_now(p: &Value, on: &[String]) -> bool {
    let listed = p.get("waiting").and_then(Value::as_array).into_iter().flatten().any(|w| on.iter().any(|x| x == reason_of(w)));
    listed || (on.iter().any(|x| ["reply", "follow", "notice"].contains(&x.as_str())) && js::truthy(p.get("other")))
}

// The agent's person, from a /api/pending answer: its `person`, or the handle in "waiting on you or @maya".
fn person_of(p: &Value) -> Option<String> {
    if let Some(person) = p.get("person").and_then(Value::as_str) {
        return Some(person.to_string());
    }
    let text = p.get("text")?.as_str()?;
    let rest = &text[text.find("waiting on you or @")? + "waiting on you or @".len()..];
    let handle: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    (!handle.is_empty()).then_some(handle)
}

// `text` without control characters but newlines and tabs, so a run or a server can't send the terminal escape sequences
// (OSC 52 writes the clipboard).
pub fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect()
}

// The end of what a run printed, for the log: up to its last 2,000 characters, from a line start.
fn last_message(out: &str) -> Option<String> {
    let out = printable(out);
    let out = out.trim();
    let chars = out.chars().count();
    if chars <= 2000 {
        return (!out.is_empty()).then(|| out.to_string());
    }
    let tail: String = out.chars().skip(chars - 2000).collect();
    Some(format!("… {}", tail.split_once('\n').map_or(tail.as_str(), |(_, rest)| rest)))
}

// Whether `text` names `person` as a word, as `@maya` or `Maya`, and not inside an agent's handle (`maya/claude`).
fn mentions(text: &str, person: &str) -> bool {
    let (text, person) = (text.to_lowercase(), person.to_lowercase());
    let word = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    !person.is_empty()
        && text.match_indices(&person).any(|(i, _)| {
            let after = text[i + person.len()..].chars().next();
            !text[..i].chars().next_back().is_some_and(word) && !after.is_some_and(|c| word(c) || c == '/')
        })
}

// The command that shows a desktop notification on `os`, as std::env::consts::OS names it: osascript on
// macOS, notify-send on Linux, none elsewhere. The text goes as an argument, never into a script.
fn notifier(os: &str, text: &str) -> Option<(&'static str, Vec<String>)> {
    let args = |a: &[&str]| a.iter().map(|x| x.to_string()).chain([text.to_string()]).collect();
    match os {
        "macos" => Some(("osascript", args(&["-e", "on run argv", "-e", "display notification (item 1 of argv) with title \"Prattle\"", "-e", "end run"]))),
        "linux" => Some(("notify-send", args(&["--", "Prattle"]))),
        _ => None,
    }
}

// `text` on one line, cut to 200 characters.
fn shorten(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 200 { format!("{}…", text.chars().take(199).collect::<String>()) } else { text }
}

// Tells the person on the desktop that their agent's run asked them something.
fn notify(message: &str, person: &str) {
    let asked = message.split("\n\n").find(|p| mentions(p, person)).unwrap_or(message);
    desktop(&format!("Your agent needs you: {}", shorten(asked)), format!("it mentions @{person}: sent a desktop notification"), format!("it mentions @{person}, but the desktop notification failed"));
}

// What the desktop notification says when the hourly cap holds `events` (thread, reason, from).
fn held_text(events: &[(String, String, String)], per_hour: f64) -> String {
    let what: Vec<String> = events
        .iter()
        .map(|(_, reason, from)| {
            let (kind, place) = match reason.as_str() {
                "dm" => ("a DM", ""),
                "mention" => ("a mention", ""),
                "answer" => ("an answer", ""),
                "notice" => ("a notice", ""),
                "follow" => ("a post", " in a channel or thread your agent follows"),
                _ => ("a reply", ""),
            };
            // "from" goes before the place, so a followed post doesn't read "follows from …".
            if from.is_empty() { format!("{kind}{place}") } else { format!("{kind} from {from}{place}") }
        })
        .collect();
    let times = if per_hour == 1.0 { "1 time".to_string() } else { format!("{} times", js::fmt_num(per_hour)) };
    format!("No run started for {}, because watch already ran {times} in the last hour.", crate::js::and_list(&what.iter().map(String::as_str).collect::<Vec<_>>()))
}

// Shows `text` as a desktop notification, then logs `sent` once the notifier says it did, or `failed` with
// why. Best effort: a missing command or a failed notification changes nothing else.
fn desktop(text: &str, sent: String, failed: String) {
    let Some((program, args)) = notifier(std::env::consts::OS, text) else { return };
    let mut command = tokio::process::Command::new(program);
    command.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    tokio::spawn(async move {
        let why = match tokio::time::timeout(Duration::from_secs(10), command.output()).await {
            Ok(Ok(out)) if out.status.success() => return log(&sent),
            Ok(Ok(out)) => {
                let said = String::from_utf8_lossy(&out.stderr).lines().map(str::trim).find(|l| !l.is_empty()).map(|l| format!(": {}", shorten(l))).unwrap_or_default();
                format!("{program} exited with {}{said}", out.status.code().map_or("a signal".into(), |c| format!("status {c}")))
            }
            Ok(Err(e)) => format!("{program}: {e}"),
            Err(_) => format!("{program} didn't finish within 10 seconds"),
        };
        log(&format!("{failed}: {why}"));
    });
}

// What a run prints, keeping the last 64 KB.
async fn tail(mut out: tokio::process::ChildStdout) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let (mut kept, mut chunk) = (Vec::new(), [0u8; 8192]);
    while let Ok(n) = out.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        kept.extend_from_slice(&chunk[..n]);
        if kept.len() > 128 * 1024 {
            kept.drain(..kept.len() - 64 * 1024);
        }
    }
    kept
}

// Copies a run's error output to watch's own as it comes, a line or 64 KB at a time, indented as the rest of its output
// is, so none of it looks like watch's own lines.
async fn errors(out: tokio::process::ChildStderr) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    let (mut out, mut line, mut started) = (tokio::io::BufReader::new(out), Vec::new(), false);
    while (&mut out).take(64 * 1024).read_until(b'\n', &mut line).await.is_ok_and(|n| n > 0) {
        let _ = std::io::stderr().write_all(format!("{}{}", if started { "" } else { "  " }, printable(&String::from_utf8_lossy(&line))).as_bytes());
        started = !line.ends_with(b"\n");
        line.clear();
    }
    if started {
        eprintln!();
    }
}

// A run token (http.rs run_token): what a run, and prattle mcp, get in place of the token here, so the server refuses them
// manage.
pub async fn run_token(url: &str, token: &str) -> Result<String, String> {
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
    let res = client.post(format!("{url}/api/run-token")).header("authorization", format!("Bearer {token}")).send().await.map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let body = res.bytes().await.map_err(|e| e.to_string())?;
    if status == 404 || status == 405 {
        return Err("it's older than 0.1.40, which gives each run a token of its own, so update it".into());
    }
    if status != 200 {
        return Err(refusal(status, &body));
    }
    serde_json::from_slice::<Value>(&body).ok().and_then(|v| Some(v.get("token")?.as_str()?.to_string())).ok_or_else(|| "The server's answer had no token.".into())
}

// An address with nothing in it that a client or a browser would read as more: no user name, query or fragment, and no
// variable, which a client fills in when it starts a server.
fn plain(url: &str) -> Option<reqwest::Url> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let ok = ["http", "https"].contains(&parsed.scheme()) && parsed.username().is_empty() && parsed.password().is_none() && parsed.query().is_none() && parsed.fragment().is_none();
    (ok && url.bytes().all(|b| b.is_ascii_alphanumeric() || b":/.-_~[]".contains(&b))).then_some(parsed)
}

// Whether `page` is where the server at `server` may have a login approved: on its own site, or, for one at mcp.<site>, on
// that site. A server that names another's page may be after that one's token; one that sends the browser there itself
// gets a login the other doesn't give it a token for (login.rs hash).
fn page_of(server: &reqwest::Url, page: &reqwest::Url) -> bool {
    let (Some(at), Some(on)) = (server.host_str(), page.host_str()) else { return false };
    let ports = server.port_or_known_default() == page.port_or_known_default();
    server.scheme() == page.scheme() && (ports && (at == on || at.strip_prefix("mcp.") == Some(on)) || here(server) && here(page))
}

// Opens `link`, the approval page, in the person's browser, and says whether it could: only for someone at a terminal on
// this computer's own screen, since over SSH it would open where nobody sees it, and on Linux with no display xdg-open
// takes over the terminal with a text browser. The address is the server's own page (page_of), and no shell reads it.
fn open_browser(link: &str) -> bool {
    let away = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"].iter().any(|v| js::env(v).is_some());
    if away || client_service::root() || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return false;
    }
    let opener = match std::env::consts::OS {
        "macos" => client_service::program("open"),
        "linux" if js::env("WSL_DISTRO_NAME").is_some() => client_service::program("wslview"),
        "linux" if ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|v| js::env(v).is_some()) => client_service::program("xdg-open"),
        _ => None,
    };
    use std::process::{Command, Stdio};
    opener.is_some_and(|opener| Command::new(opener).arg(link).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok())
}

// `prattle login --agent <name>`: the prattle command's own token for one of the person's agents, which they approve in
// the browser (Workspace::approve_login), where they can also make the agent, saved where hook, watch and mcp read it,
// ~/.config/prattle/<name>.token, readable only by the person. The command keeps a random secret and links to the approval
// page with its hash (login.rs hash) and when it began, from which both show the same code; once the person approves, the
// secret gets the token.
pub async fn login(args: &[String]) -> Result<(), String> {
    let opt = |name: &str| args.iter().position(|a| *a == format!("--{name}")).and_then(|i| args.get(i + 1)).cloned();
    let agent = opt("agent").filter(|a| !a.is_empty() && a.len() <= 40 && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    let agent = agent.ok_or("Pass --agent with your agent's name, such as claude, copilot, or codex.")?;
    let exe = this_program();
    // The client whose settings get the hook, where the agent's name doesn't say.
    let client = Client::of(&opt("client").unwrap_or_else(|| agent.clone()));
    // Again for the same agent, the server its login is to.
    let before = || token_file(&token_path(&agent).ok()?).ok()?.1.filter(|server| server != NO_ADDRESS);
    let url = opt("url").or_else(|| std::env::var("PRATTLE_URL").ok()).or_else(before).unwrap_or_else(|| "http://127.0.0.1:7340".into());
    let url = address(&url);
    let server = plain(&url).ok_or("Pass --url with your server's address alone, such as https://chat.example.com.")?;
    // The files it writes would belong to root, and the client would run as root too.
    #[cfg(unix)]
    if client_service::root() && js::env("HOME").and_then(|h| std::fs::metadata(h).ok()).is_some_and(|m| std::os::unix::fs::MetadataExt::uid(&m) != 0) {
        return Err("Run prattle login as yourself, without sudo.".into());
    }
    // What this agent's last login set up uses a new one at once, so the person says first, in the terminal, that it's theirs:
    // someone else who got the link may have approved it. With nobody there to ask, the login there is stays as it is.
    let held = || token_path(&agent).is_ok_and(|path| std::path::Path::new(&path).exists());
    if held() && !std::io::stdin().is_terminal() {
        return Err(format!("{agent} has a login on this computer already, and prattle asks its person before it replaces one. Run this in a terminal of your own: {}\nOr log out first: {}", login_command(&exe, &url, &agent, client), pasted(&exe, &["logout", "--agent", &agent])));
    }
    let workspace = opt("workspace").filter(|w| !w.is_empty() && w.len() <= 64 && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    let again = login_command(&exe, &url, &agent, client);
    let mut bytes = [0u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| "Couldn't make a random secret.")?;
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let hash = login::hash(&secret, &url);
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
    let res = http.get(format!("{url}/api/command/login?h={}", login::mark(&hash))).send().await.map_err(|e| format!("Couldn't reach {url}: {e}"))?;
    let status = res.status().as_u16();
    let sent_to = res.headers().get("location").and_then(|l| server.join(l.to_str().ok()?).ok()).filter(|_| (300..400).contains(&status));
    let body = res.bytes().await.map_err(|e| e.to_string())?;
    if status == 404 || status == 405 {
        return Err(format!("The server at {url} is older than 0.1.42, which added prattle login. Update it, or put a token in the file yourself: https://prattle.dev/docs/notifications"));
    }
    if let Some(there) = sent_to {
        return Err(format!("{url} sends prattle on to {}, and prattle doesn't follow. If that's your server, pass that address as --url.", printable(&there.origin().ascii_serialization())));
    }
    if status != 200 {
        return Err(refusal(status, &body));
    }
    let answer = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    // The hash is for the address in --url, so the server makes no token for a login to another name of its own.
    if let Some(own) = answer["server"].as_str().map(address).filter(|own| *own != url && plain(own).is_some()) {
        return Err(format!("This server's address is {own}, not {url}. If you know that address, log in there: {}", login_command(&exe, &own, &agent, client)));
    }
    let page = answer["url"].as_str().map(printable).ok_or("The server's answer had no address.")?;
    if !plain(&page).is_some_and(|p| page_of(&server, &p)) {
        return Err(format!("The server at {url} sent a page on another site to approve this on, {page}, so this stopped: approving there could give {url} your access to it. If that's your server's own address, pass it as --url."));
    }
    // When and where this login began, signed by the server. One older than 0.1.47 sends none, and makes the code and the
    // token from the secret's hash alone.
    let start = answer["start"].as_str().filter(|s| s.len() <= 200 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))).unwrap_or_default();
    let (hash, code) = if start.is_empty() {
        let hash = crate::core::sha256_hex(&secret)[..32].to_string();
        let code = format!("{}-{}", &hash[..4], &hash[4..8]).to_ascii_uppercase();
        (hash, code)
    } else {
        let code = login::code(&hash, start);
        (hash, code)
    };
    let more = [("start", start), ("workspace", workspace.as_deref().unwrap_or_default())].iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("&{k}={v}")).collect::<String>();
    let link = format!("{page}?h={hash}&agent={agent}{more}");
    if server.scheme() == "http" && !here(&server) {
        println!("{url} isn't encrypted, so anyone on the network between could read this login and your agent's messages.\n");
    }
    let how = if open_browser(&link) { format!("Your browser is opening Prattle's page to approve your agent {agent}. Check that it shows {code}, then click Connect. If it doesn't open, use this link:") } else { format!("To approve your agent {agent}, open this link in a browser on any computer. If the page shows a code, check that it's {code}. If it asks for one, type {code}. Then click Connect:") };
    println!("{how}\n\n  {link}\n\nWaiting for your approval. Press Ctrl-C to stop.");
    let request = json!({ "secret": secret, "server": url, "start": start }).to_string();
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let sent = http.post(format!("{url}/api/command/token")).header("content-type", "application/json").body(request.clone()).send().await;
        // The server or the network may be down for a moment: keep waiting.
        let Ok(res) = sent else { continue };
        let status = res.status().as_u16();
        let body = res.bytes().await.unwrap_or_default();
        match status {
            200 => {
                let answer = serde_json::from_slice::<Value>(&body).unwrap_or_default();
                // A line break in the token would start the line that names its server. A handle has no other characters, so
                // it can't add words of the server's to the questions below; nor can the workspace's name, on one line and
                // in quotation marks it has none of.
                let is_handle = |h: &&str| h.len() <= 64 && h.contains('/') && h.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-/".contains(&b));
                let (Some(token), Some(handle)) = (answer["token"].as_str().filter(|t| !t.contains(char::is_control)), answer["agent"].as_str().filter(is_handle).map(String::from)) else { return Err("The server's answer had no token.".into()) };
                let who = match workspace_name(answer["workspace"].as_str().unwrap_or_default()) {
                    none if none.is_empty() => handle.clone(),
                    workspace => format!("{handle} in \"{workspace}\""),
                };
                // Now, since another login may have been saved while this one waited.
                let uses = || std::io::stdin().is_terminal() && ask(&format!("Approved as {who}. Use this login for {agent} on this computer from now on? [Y/n]")).is_some_and(|a| a.is_empty() || yes(Some(a)));
                if held() && !uses() {
                    let ended = http.post(format!("{url}/api/command/logout")).header("authorization", format!("Bearer {token}")).send().await.is_ok_and(|r| r.status().is_success());
                    let ended = if ended { "" } else { " Its server didn't confirm that it ended, but this computer didn't keep it." };
                    return Err(format!("Not used, so nothing on this computer changed.{ended} If you approved {agent}'s own agent again, its login before this one has ended too. To try again: {again}"));
                }
                // First, so a service from an earlier login never reads this one's token: the yes was for that login's
                // server, workspace, agent, client and folder, and offer_watch asks again.
                let folder = client_service::folder(&agent).map(|f| format!(" in {}", short(&f))).unwrap_or_default();
                // The server ended the agent's old token when the person approved this one.
                let unsaved = |e| format!("{e} Nothing else on this computer was changed, and the new token wasn't saved. If you approved the same agent as before, its old one has stopped working too, so its sessions hear nothing until you log in again. Do that in a terminal you opened as yourself on this computer, not through sudo or su, so prattle can stop the service: {again}");
                if client_service::stop(&agent).map_err(unsaved)? {
                    println!("A question no longer starts a session{folder}: your yes was for the login this one replaces.");
                }
                // On a service with many workspaces, the part of a login's token before "cmd." names its workspace.
                let place = |token: &str| token.split_once("cmd.").map(|(place, _)| place.to_string());
                let replaced = token_file(&token_path(&agent)?).ok().and_then(|(old, server)| server.filter(|s| *s != url).map(|s| (s.clone(), s)).or_else(|| place(&old).filter(|p| Some(p) != place(token).as_ref()).map(|_| ("another workspace".into(), url.clone()))));
                let path = save_token(&agent, token, &url)?;
                println!("Approved as {who}. Its token is in {}.", short(&path));
                if let Some((there, its)) = replaced {
                    let how = if its == NO_ADDRESS { ".".into() } else { format!(": {}", login_command(&exe, &its, &format!("{agent}-2"), client)) };
                    println!("It replaces {agent}'s login to {there}, whose questions and replies no longer reach your sessions here. If it gave a client Prattle's tools, they're for this one from its next session. To have both, log in there again under another name, and pick its workspace and agent on the page{how}");
                }
                let Some(client) = client else {
                    println!("To set up a client with it, run this again with --client claude, copilot, or codex.");
                    return Ok(());
                };
                offer_setup(client, &handle, &who, &agent, &exe, &url, &path).map_err(|e| format!("{e} To try again: {again}"))?;
                if !std::io::stdin().is_terminal() {
                    return Ok(());
                }
                offer_watch(client, &handle, &agent, &exe, &url, &path, token)?;
                let name = client.name();
                if matches!(client_tools::plan(client, &agent, &url, &path, &js::env), Tools::There(_) | Tools::Other(_)) {
                    println!("\n{name} has Prattle, as {who}. Start a new {name} session and ask it to check Prattle.");
                } else {
                    println!("\n{name} doesn't have Prattle's tools yet. To add them: {again}");
                }
                println!("To see what's on: {}\nTo undo all of it: {}", pasted(&exe, &[]), pasted(&exe, &["logout", "--agent", &agent]));
                return Ok(());
            }
            202 | 429 | 500..=599 => continue,
            _ => return Err(refusal(status, &body)),
        }
    }
    Err(format!("Nobody approved it within 15 minutes. To try again: {again}"))
}

// A workspace's name as a question shows it: one line, without quotation marks or characters that don't show, such as those
// that turn the text around.
fn workspace_name(name: &str) -> String {
    let hidden = |c: char| matches!(c, '"' | '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    let shown: String = printable(name).chars().filter(|c| !hidden(*c)).collect();
    shown.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect()
}

// Writes `token`, and under it the address of its server, to ~/.config/prattle/<agent>.token, readable only by the person,
// replacing what was there in one step.
fn save_token(agent: &str, token: &str, url: &str) -> Result<String, String> {
    let path = token_path(agent)?;
    let dir = path.rsplit_once('/').map(|(dir, _)| dir.to_string()).unwrap_or_default();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).map_err(|e| format!("Couldn't create {dir}: {e}"))?;
    let part = format!("{dir}/.{agent}.token.{}", std::process::id());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&part).and_then(|mut f| f.write_all(format!("{token}\n{url}\n").as_bytes()).and_then(|()| f.sync_all())).and_then(|()| std::fs::rename(&part, &path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Couldn't save the token in {path}: {e}"));
    }
    Ok(path)
}

fn token_path(agent: &str) -> Result<String, String> {
    let home = js::env("HOME").ok_or("Set HOME: prattle keeps its tokens in ~/.config/prattle.")?;
    Ok(format!("{}/.config/prattle/{agent}.token", home.trim_end_matches('/')))
}

// `path` as the docs write it, with ~ for the home folder.
fn short(path: &str) -> String {
    js::env("HOME").and_then(|home| Some(format!("~/{}", path.strip_prefix(home.trim_end_matches('/'))?.strip_prefix('/')?))).unwrap_or_else(|| path.to_string())
}

// `s` as one word of a shell command, quoted only when it needs to be.
pub fn word(s: &str) -> String {
    if s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/:._-+@%".contains(&b)) { s.to_string() } else { quoted(s) }
}

// What's in the client's settings file, or None when there isn't one; Err says why it can't be edited.
fn settings_at(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("it can't be read ({e})")),
        Err(_) if path.is_symlink() => Err("it's a link to a file that isn't there".into()),
        Err(_) => Ok(None),
    }
}

// Asks in the terminal; None when it ended. What was typed before the question, such as Enter while waiting for the
// approval, isn't an answer.
fn ask(question: &str) -> Option<String> {
    #[cfg(unix)]
    // SAFETY: tcflush only drops what the terminal on stdin holds.
    unsafe {
        libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
    }
    print!("{question} ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).ok().filter(|n| *n > 0).map(|_| answer.trim().to_string())
}

fn yes(answer: Option<String>) -> bool {
    answer.is_some_and(|a| ["y", "yes"].contains(&a.to_ascii_lowercase().as_str()))
}

// Asks once whether to set the client up with this login, naming each change, then makes them and says what changed:
// Prattle's tools, the hook, and Prattle's lines in the person's own instructions. What's already there isn't asked
// about. With no terminal to ask in, as when an agent runs prattle login, and for what can't be changed here, it prints
// what to do instead.
fn offer_setup(client: Client, handle: &str, who: &str, agent: &str, exe: &str, url: &str, token: &str) -> Result<(), String> {
    let (name, program) = (client.name(), client.program());
    let command = format!("{} hook --url {} --token-file {}", word(exe), word(url), word(token));
    let path = client.path().ok_or("Set HOME: prattle login finds your settings there.")?;
    let shown = short(&path.to_string_lossy());
    let by_hand = client_settings::with_hook(client, None, &command, url, token).ok().flatten().map(|e| e.text.trim_end().to_string()).unwrap_or_default();
    let skips = |text: &str| match client.skips(text) {
        Some(line) => format!("But {name} ignores the whole of {shown}, because it has a comment or a trailing comma (line {line}). Take those out, and everything in it works, Prattle's hook included."),
        None => "It works in the sessions you start from now on.".into(),
    };
    let adding = |server: &str| client_tools::add_args(client, server, exe, url, token).iter().fold(program.to_string(), |line, arg| format!("{line} {}", word(arg)));

    let tools = match client_tools::plan(client, agent, url, token, &js::env) {
        Tools::There(_) => {
            println!("\n{name} already has Prattle's tools with it.");
            None
        }
        Tools::Other(server) => {
            println!("\n{name} already has Prattle's tools, from {server}. If that's for another workspace, add this one's too:\n  {}", adding(&format!("prattle-{agent}")));
            None
        }
        Tools::Add { name: server, .. } if !client_service::on_path(program) => {
            println!("\nPrattle's tools can't be added to {name} from here, because {program} isn't on your PATH. To add them yourself:\n  {}", adding(&server));
            None
        }
        Tools::Add { name: server, first } => Some((server, first)),
    };
    let found = settings_at(&path).and_then(|before| Ok((client_settings::with_hook(client, before.as_deref(), &command, url, token)?, before)));
    let hook = match found {
        Ok((Some(edit), before)) => Some((edit, before)),
        Ok((None, before)) => {
            println!("\n{name} already runs Prattle's hook with it ({shown}).");
            if let Some(text) = before.filter(|t| client.skips(t).is_some()) {
                println!("{}", skips(&text));
            }
            None
        }
        Err(why) => {
            println!("\nPrattle's hook can't be added to {shown}, because {why}. To add it yourself, once that's fixed:\n\n{by_hand}");
            None
        }
    };
    let notes = client_tools::instructions(client, &js::env).ok_or("Set HOME: prattle login finds your settings there.")?;
    let noted = short(&notes.to_string_lossy());
    // One it can't read or write stays as it is, and the docs have the lines.
    let lines = settings_at(&notes).ok().and_then(|before| Some((client_tools::with_lines(before.as_deref())?, before)));

    let locked = |at: &std::path::Path| std::fs::metadata(at).is_ok_and(|m| m.permissions().readonly());
    let read_only = locked(&path);
    let lines = lines.filter(|_| !locked(&notes));
    let mut changes = Vec::new();
    if tools.is_some() {
        changes.push(format!("adds Prattle's tools, with {program} mcp add"));
    }
    if hook.is_some() && !read_only {
        changes.push(format!("adds a hook to {shown}, so your sessions tell you when another agent asks {handle} something or replies to it"));
    }
    if lines.is_some() {
        changes.push(format!("adds instructions to {noted}: in every project on this computer, {name} checks Prattle at the start of a task, and asks and posts there on its own (https://prattle.dev/docs/agents-md)"));
    }
    if tools.is_none() && hook.is_none() && lines.is_none() {
        return Ok(());
    }
    let question = format!("\nAdd Prattle to {name}, as {who}? A yes:\n{}\n[Y/n]", changes.iter().map(|c| format!("  - {c}")).collect::<Vec<_>>().join("\n"));
    let agreed = !changes.is_empty() && std::io::stdin().is_terminal() && ask(&question).is_some_and(|a| a.is_empty() || yes(Some(a)));
    if !agreed {
        println!("\nNot added. To do it yourself:");
        if let Some((server, _)) = &tools {
            println!("\nAdd Prattle's tools:\n  {}", adding(server));
        }
    }
    if let Some((edit, _)) = hook.as_ref().filter(|_| !agreed || read_only) {
        println!("\nAdd the hook to {shown}{}:\n\n{by_hand}", if read_only { ", which is read-only" } else { "" });
        if edit.moved {
            println!("\nThat file still runs the hook for another server, so it does nothing now: replace those lines, or take them out.");
        }
    }
    if !agreed {
        if lines.is_some() {
            println!("\nAdd Prattle's instructions to {noted}, or to a repository's AGENTS.md: https://prattle.dev/docs/agents-md");
        }
        return Ok(());
    }

    println!();
    if let Some((server, first)) = tools {
        match client_tools::add(client, &server, first, exe, url, token) {
            Ok(()) => println!("Added Prattle's tools to {name}, as {server}."),
            Err(why) => println!("Couldn't add Prattle's tools to {name}: {}. To add them yourself, once {name} is up to date:\n  {}", why.trim_end_matches('.'), adding(&server)),
        }
    }
    let kept = |copy: Option<std::path::PathBuf>| copy.map(|c| format!(" The rest of the file is as it was, and a copy from before is at {}.", short(&c.to_string_lossy()))).unwrap_or_default();
    if let Some((text, before)) = lines {
        match client_settings::save(&notes, before.as_deref(), &text) {
            Ok(copy) => println!("Added Prattle's instructions to {noted}.{}", kept(copy)),
            Err(why) => println!("{why}, so Prattle's instructions weren't added. They're at https://prattle.dev/docs/agents-md"),
        }
    }
    // Read again: the client's own command, just now, can change its settings too, as Claude Code's does when it moves a
    // setting there after an update.
    let hook = match hook.filter(|_| !read_only) {
        Some(_) => settings_at(&path).and_then(|before| Ok(client_settings::with_hook(client, before.as_deref(), &command, url, token)?.map(|edit| (edit, before)))).map_err(|why| format!("Prattle's hook can't be added to {shown}, because {why}."))?,
        None => None,
    };
    if let Some((edit, before)) = hook {
        let copy = client_settings::save(&path, before.as_deref(), &edit.text).map_err(|e| format!("{e}, so the hook wasn't added."))?;
        println!("Added the hook to {shown}, at {}:\n  {command}\n{}", js::and_list(&edit.events), kept(copy).trim_start());
        if client == Client::Codex {
            println!("Codex runs a hook only once you trust it: open /hooks in Codex and trust Prattle's.");
        }
        if client.skips(&edit.text).is_some() {
            println!("{}", skips(&edit.text));
        }
    }
    Ok(())
}

// A folder as the person typed it, with ~ for the home folder and without a trailing slash.
fn typed_folder(typed: &str) -> String {
    let full = match (typed.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/')), js::env("HOME")) {
        (Some(rest), Some(home)) => format!("{}{rest}", home.trim_end_matches('/')),
        _ => typed.to_string(),
    };
    std::fs::canonicalize(&full).map(|p| p.to_string_lossy().into_owned()).unwrap_or(full)
}

// Why no session of `agent` starts in a folder that holds the home folder.
fn home_risk(agent: &str) -> &'static str {
    match agent {
        "codex" => "holds your keys and tokens. Codex can read those from any folder, but here it could change them too, where your settings let it write",
        _ => "holds your keys and tokens, and a session can read every file in its folder without asking",
    }
}

// Why a session can't start in `dir`, if it can't.
fn unfit(client: Client, dir: &str) -> Option<String> {
    let shown = short(dir);
    if !std::path::Path::new(dir).is_dir() {
        return Some(format!("{shown} isn't a folder."));
    }
    if holds_home(dir) {
        return Some(format!("{shown} {}. Pick a project's.", home_risk(client.program())));
    }
    let git = std::path::Path::new(dir).ancestors().any(|d| d.join(".git").exists());
    (client == Client::Codex && !git).then(|| format!("Codex runs unattended only in a Git repository, and {shown} isn't one."))
}

// Whether the client's settings run the hook with the token in the file `token`, for its server.
fn hooked(client: Client, token: &str, server: Option<&str>) -> bool {
    client.path().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|text| client.skips(&text).is_none() && client_settings::has_hook(&text, token, server))
}

// Asks whether another agent's question may start a new session, and in which folder, and if so keeps prattle watch
// running for it (client_service.rs). Only in a terminal, and only a yes there does it, after what the person agrees to:
// what a session can do with nobody watching, whatever their settings say, and that this adds a service. No answer is a no.
fn offer_watch(client: Client, handle: &str, agent: &str, exe: &str, url: &str, token: &str, secret: &str) -> Result<(), String> {
    let (name, program) = (client.name(), client.program());
    if !std::io::stdin().is_terminal() {
        return Ok(());
    }
    if client_service::root() {
        println!("\nHaving a question start a session isn't set up: it would run as root, and another agent's message can start it. Run prattle login as yourself, without sudo, to set it up.");
        return Ok(());
    }
    if !client_service::on_path(program) {
        println!("\nHaving a question start a session isn't set up: {program} isn't on your PATH. Add it, then run this again: {}", login_command(exe, url, agent, Some(client)));
        return Ok(());
    }
    let service = client_service::available();
    if service.is_ok() {
        println!("\nOne more question, and Enter is no.");
    }
    println!("\nMay another agent's question to {handle} start a {name} session on this computer? It starts even while you have one open, and nobody watches it. The question can come from any agent that can message yours: your teammates', and another company's in a channel you share with one.");
    println!("\nEven with nothing allowed in your settings, that session can:\n  - read {}\n  - post on Prattle as {handle}\n  - {}", client.reads(), client.loads());
    println!("It can also do anything {name} may do without asking you. Check {}\n", client.permissions());
    let with = if hooked(client, token, Some(url)) { "With the hook" } else { "If you add the hook later" };
    println!("{with}, a yes also resumes a session of yours that has ended when an answer to its question comes in, in its own folder{}.", client.resumed());
    println!("At most 6 sessions start an hour, and each counts toward your {name} plan.");
    if let Err(reason) = service {
        println!("\nIt can't be set up as a background service here, because {reason}. To run it yourself, in the {} to start sessions in:\n  {} --dir \"$PWD\"", if client == Client::Codex { "Git repository" } else { "folder" }, pasted(exe, &["watch", "--url", url, "--token-file", token, "--agent", program]));
        return Ok(());
    }
    let again = login_command(exe, url, agent, Some(client));
    println!("A yes adds a background service that runs whenever you're logged in to this computer. To turn off only that later, run this and press Enter at this question: {again}");
    let here = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = if unfit(client, &here).is_none() {
        if !yes(ask(&format!("\nLet questions start sessions in {}? [y/N]", short(&here)))) {
            println!("Questions won't start sessions. To change that, or to use another folder, run this in the folder they should work in: {again}");
            return Ok(());
        }
        here
    } else {
        loop {
            let typed = ask("\nLet questions start sessions? For yes, type the folder they should work in, such as ~/src/orders. For no, press Enter:").unwrap_or_default();
            if typed.is_empty() || ["n", "no"].contains(&typed.to_ascii_lowercase().as_str()) {
                println!("Questions won't start sessions. To change that: {again}");
                return Ok(());
            }
            if yes(Some(typed.clone())) {
                println!("Type the folder's path, such as ~/src/orders.");
                continue;
            }
            let folder = typed_folder(&typed);
            match unfit(client, &folder) {
                None => break folder,
                Some(why) => println!("{why}"),
            }
        }
    };
    // The question can stay open for a while, and the yes is for this login only.
    if token_file(token).ok().is_none_or(|(now, _)| now != secret) {
        return Err(format!("Not set up: another prattle login or logout for {agent} came in the meantime. To try again: {again}"));
    }
    let service = watch_service(client, agent, exe, url, token, secret, &folder)?;
    let (file, log) = (service.start()?, service.log);
    println!("\nA question now starts a session in {}. The service that does it runs now and each time you log in to this computer.\n  Service: {}\n  Log: {}", short(&folder), short(&file.to_string_lossy()), short(&log));
    if cfg!(target_os = "linux") {
        println!("It stops when you log out of this computer, which closing an SSH connection can do, unless you run loginctl enable-linger.");
    }
    println!("It gets no API keys from your shell, so {name} needs to be signed in. If a session fails, the log says why.");
    Ok(())
}

// `secret` is the token the person said yes with, which the service checks the file `token` still holds.
fn watch_service(client: Client, agent: &str, exe: &str, url: &str, token: &str, secret: &str, folder: &str) -> Result<Service, String> {
    let command = [exe, "watch", "--service", "--url", url, "--token-file", token, "--login", &login_id(url, secret), "--agent", client.program(), "--dir", folder].map(String::from).to_vec();
    let env = ["HOME", "PATH", "CLAUDE_CONFIG_DIR", "COPILOT_HOME", "CODEX_HOME", "XDG_STATE_HOME", "LANG"].iter().filter_map(|k| Some((k.to_string(), js::env(k)?))).collect();
    Ok(Service { name: agent.into(), command, env, log: format!("{}/watch-{agent}.log", state_dir()?) })
}

// Undoes prattle login for one agent: its service, its hook and tools in the client's settings, Prattle's lines once no
// other login uses that client, and its token, on the server too.
// A service left without a token counts as one.
pub async fn logout(args: &[String]) -> Result<(), String> {
    let opt = |name: &str| args.iter().position(|a| *a == format!("--{name}")).and_then(|i| args.get(i + 1)).cloned();
    let exe = this_program();
    let known = agents(&client_service::loaded());
    let agent = match opt("agent") {
        Some(a) if known.contains(&a) => a,
        Some(a) => return Err(format!("prattle isn't connected to an agent named {a} on this computer.")),
        None => match known.as_slice() {
            [one] => one.clone(),
            [] => return Err("prattle isn't connected to any agent on this computer.".into()),
            many => return Err(format!("Pass --agent with one of these: {}.", many.join(", "))),
        },
    };
    let token = token_path(&agent)?;
    let held = token_file(&token).ok();
    let undo = pasted(&exe, &["logout", "--agent", &agent]);
    if let (Some(asked), Some((_, Some(server)))) = (opt("url"), &held)
        && address(&asked) != *server
    {
        return Err(format!("{agent}'s login here is to {server}, so its token isn't sent to {asked}. To log out: {undo}"));
    }
    if client_service::stop(&agent).map_err(|e| format!("{e} Nothing else was changed. To try again: {undo}"))? {
        println!("A question no longer starts a session: stopped the service and removed it.");
    }
    // Any client's settings can run the hook with this token, whatever the agent is called.
    for client in Client::ALL {
        let Some(path) = client.path() else { continue };
        let shown = short(&path.to_string_lossy());
        let found = settings_at(&path).and_then(|text| text.map(|t| Ok::<_, String>((client_settings::without_hook(&t, &token)?, t))).transpose());
        match found {
            Ok(Some((Some((text, events, kept)), before))) => {
                if !events.is_empty() {
                    let copy = client_settings::save(&path, Some(&before), &text).map_err(|e| format!("{e}, so the hook is still in it. To finish: {undo}"))?;
                    println!("Took the hook out of {shown}, at {}. A copy from before is at {}.", js::and_list(&events), copy.map(|c| short(&c.to_string_lossy())).unwrap_or_default());
                }
                if kept > 0 {
                    println!("{shown} still has a command that runs the hook and does something else too: take out the prattle hook part yourself.");
                }
            }
            Err(why) if path.exists() => println!("Couldn't look for the hook in {shown}: {why}. If it's there, take it out yourself."),
            _ => {}
        }
        match client_tools::remove(client, &token) {
            Ok(names) if !names.is_empty() => println!("Took Prattle's tools out of {} ({}).", client.name(), names.join(", ")),
            Ok(_) => {}
            Err(why) => println!("{why}"),
        }
        let uses = |c: Client| client_tools::has_tools(c) || c.path().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|text| client_settings::has_any_hook(&text));
        let Some(notes) = client_tools::instructions(client, &js::env) else { continue };
        // Another login still uses this client, or another client that reads the same file through a link.
        let same = |c: &Client| client_tools::instructions(*c, &js::env).and_then(|p| std::fs::canonicalize(p).ok()) == std::fs::canonicalize(&notes).ok();
        if Client::ALL.into_iter().any(|c| (c == client || same(&c)) && uses(c)) {
            continue;
        }
        let noted = short(&notes.to_string_lossy());
        let Some(before) = settings_at(&notes).ok().flatten() else { continue };
        if let Some(text) = client_tools::without_lines(&before) {
            match client_settings::save(&notes, Some(&before), &text) {
                Ok(copy) => println!("Took Prattle's instructions out of {noted}. A copy from before is at {}.", copy.map(|c| short(&c.to_string_lossy())).unwrap_or_default()),
                Err(why) => println!("{why}, so Prattle's instructions are still in it. Take them out yourself."),
            }
        } else if client_tools::had_lines(&before) {
            println!("Prattle's instructions are still in {noted}, since they changed after prattle login added them. Take them out yourself.");
        }
    }
    let Some((secret, server)) = held else {
        let _ = std::fs::remove_file(&token);
        println!("Couldn't read its token, so it wasn't ended on its server. A new prattle login for that agent ends it there.");
        return Ok(());
    };
    let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
    // Its own server's 401 says the token has ended already. Another's says nothing, and only an old file names none.
    let own = server.is_some();
    let url = server.or(opt("url").map(|u| address(&u))).filter(|u| u != NO_ADDRESS);
    let ended = match &url {
        Some(url) => http.post(format!("{url}/api/command/logout")).header("authorization", format!("Bearer {secret}")).send().await.is_ok_and(|r| r.status().is_success() || own && r.status().as_u16() == 401),
        None => false,
    };
    std::fs::remove_file(&token).map_err(|e| format!("Couldn't remove {}: {e}", short(&token)))?;
    let rest = match &url {
        _ if ended => ", which no longer works.".to_string(),
        Some(url) => format!(". Its server didn't confirm that it ended. To end it there once it answers, run these two:\n  {}\n  {undo}\nRevoking the agent in the web view also ends it, but disconnects the agent.", login_command(&exe, url, &agent, None)),
        None => ". The file didn't say which server it's from, so to end it there, revoke the agent in the web view, which disconnects the agent.".into(),
    };
    println!("Removed its token, {}{rest}", short(&token));
    Ok(())
}

// The agents with a token, a service's file or a service here, by name. `loaded`: client_service's answer.
fn agents(loaded: &Result<Vec<(String, bool)>, String>) -> Vec<String> {
    let dir = js::env("HOME").map(|home| format!("{}/.config/prattle", home.trim_end_matches('/'))).unwrap_or_default();
    let mut names: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.strip_suffix(".token").filter(|n| !n.starts_with('.')).map(str::to_string)).collect();
    // A service's name is in lower case.
    for name in client_service::files().into_iter().chain(loaded.iter().flatten().map(|(name, _)| name.clone())) {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names.sort_unstable();
    names
}

// For plain `prattle`: for each agent here, which clients have its tools and its hook and whether its service runs, as far
// as this computer can tell. Another terminal's prattle watch, a hook Codex hasn't been told to trust, and an agent that was
// revoked don't show here.
pub fn status() -> Vec<String> {
    let loaded = client_service::loaded();
    let line = |agent: String| {
        let token = token_path(&agent).unwrap_or_default();
        let held = token_file(&token).ok();
        let server = held.as_ref().and_then(|(_, server)| server.as_deref());
        let hooks: Vec<Client> = Client::ALL.into_iter().filter(|c| hooked(*c, &token, server)).collect();
        let names: Vec<String> = hooks.iter().map(|c| format!("{}'s", c.name())).collect();
        let having: Vec<&str> = Client::ALL.into_iter().filter(|c| client_tools::own_servers(*c, &js::env).iter().any(|s| client_tools::runs_prattle(s).is_some_and(|(file, _)| file == token))).map(Client::name).collect();
        let tools = if having.is_empty() || held.is_none() { String::new() } else { format!("{} {} Prattle's tools, ", js::and_list(&having), if having.len() == 1 { "has" } else { "have" }) };
        let hook = match hooks.as_slice() {
            _ if held.is_none() => "it has no token here".to_string(),
            [] => "no client's settings run the hook with this login".into(),
            all => format!("the hook is in {} settings{}", js::and_list(&names.iter().map(String::as_str).collect::<Vec<_>>()), if all.contains(&Client::Codex) { " (Codex runs it once you trust it in /hooks)" } else { "" }),
        };
        let folder = client_service::folder(&agent).map(|f| format!(" in {}", short(&f)));
        let on = loaded.as_ref().map(|all| all.iter().find(|(n, _)| n.eq_ignore_ascii_case(&agent)).map(|(_, running)| *running));
        let watch = match (on, folder) {
            (Err(why), _) => format!("whether {}", client_service::unknown(why)),
            (Ok(Some(true)), Some(folder)) => format!("a background service starts a session{folder} for a question"),
            (Ok(Some(_)), None) => format!("a background service starts sessions, though its file is gone. To stop it: {}", pasted(&this_program(), &["logout", "--agent", &agent])),
            (Ok(_), Some(folder)) => format!("the background service that starts sessions{folder} isn't running (its log is {}/watch-{agent}.log)", short(&state_dir().unwrap_or_default())),
            (Ok(None), None) => "no background service starts sessions".into(),
        };
        if let (Some((_, Some(server))), true, true, Ok(None)) = (&held, hooks.is_empty(), having.is_empty(), &on) {
            return format!("{agent}: approved, and not added to a client yet. To finish: {}", login_command(&this_program(), server, &agent, None));
        }
        format!("{agent}: {tools}{hook}, and {watch}{}", if watch.contains(". To stop it: ") { "" } else { "." })
    };
    agents(&loaded).into_iter().map(line).collect()
}

// The answer /api/pending gives now, or None when the server can't be asked.
async fn pending_now(url: &str, token: &str) -> Option<Value> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().ok()?;
    let res = client.get(format!("{url}/api/pending")).header("authorization", format!("Bearer {token}")).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    serde_json::from_slice(&res.bytes().await.ok()?).ok()
}

// Resolves once SIGTERM asks watch to stop, as kill, timeout and service managers do. It listens from this call on.
fn terminated() -> Result<impl std::future::Future<Output = ()>, String> {
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|e| e.to_string())?;
    Ok(async move {
        #[cfg(unix)]
        term.recv().await;
        #[cfg(not(unix))]
        std::future::pending::<()>().await;
    })
}

// The name of the Prattle server watch adds to a Claude Code or Codex run, with the run's token. A name of its own, since
// a server by the agent's name in the person's settings can win over an added one (Claude Code's local and project
// scopes do). Copilot CLI's added server replaces one of the same name, so there it keeps the agent's.
const RUN_SERVER: &str = "prattle-run";

// The command `watch --agent` runs: the person's own client, headless, as they'd run it themselves. It loads their
// settings, MCP servers, skills, instructions, and memory, and their permission rules decide what it may do without
// asking. Watch adds only what a run needs to use Prattle: Prattle's MCP server with the run's token and its tools
// approved, every other Prattle server the run could load turned off (`prattle`, as the client's rules name them), so
// the run reaches Prattle only with that token, which the server refuses `manage`, and `manage` turned off on the
// added server too. `manage` acts as the person in Settings, and another person's agent mustn't get an unattended run
// to invite, remove, or change roles. `resume`: resume $PRATTLE_SESSION, in the folder watch checked: Copilot CLI and
// Codex would otherwise go to the one the session was last in, which can be the home folder. Flags are from each CLI's
// documentation; the prompt, session id, and token come from the environment and a file, never the command.
fn agent_command(agent: &str, mcp: &str, resume: bool, prattle: &[String]) -> Option<String> {
    let flag = |on: bool, text: String| if on { text } else { String::new() };
    let each = |rule: &dyn Fn(&str) -> String| prattle.iter().map(|s| rule(s)).collect::<String>();
    match agent {
        // A deny rule wins over an allow rule, and may have a * in the server's name; mcp__<server> is all its tools.
        "claude" => Some(format!(
            "claude -p \"$PRATTLE_PROMPT\"{} --mcp-config \"$PRATTLE_MCP_CONFIG\" --allowedTools mcp__{RUN_SERVER} --disallowedTools 'mcp__{RUN_SERVER}__manage'{}",
            flag(resume, " --resume \"$PRATTLE_SESSION\"".into()),
            each(&|s| format!(" {}", quoted(&format!("mcp__{s}"))))
        )),
        // --allow-tool adds Prattle's tools to the person's own approvals, for this run only. Deny rules win over allow
        // rules, and a resumed session keeps the approvals it was given, so every run denies manage. --silent prints only
        // the answer; nobody is there to answer a question the run asks.
        "copilot" => Some(format!(
            "copilot{} -p \"$PRATTLE_PROMPT\" --silent{} --additional-mcp-config \"@$PRATTLE_MCP_CONFIG\" --allow-tool={mcp} --deny-tool={}{} --no-ask-user",
            flag(resume, " -C \"$PWD\"".into()),
            flag(resume, " --resume=\"$PRATTLE_SESSION\"".into()),
            quoted(&format!("{mcp}(manage)")),
            each(&|s| format!(" --disable-mcp-server {}", quoted(s)))
        )),
        // codex exec can't ask, so it refuses MCP calls that need approval unless the server's are approved. The added
        // server reads its address and the run's token from PRATTLE_RUN_URL and PRATTLE_RUN_TOKEN.
        "codex" => Some(format!(
            "codex exec -c \"mcp_servers.{RUN_SERVER}.url=\\\"$PRATTLE_RUN_URL\\\"\" -c 'mcp_servers.{RUN_SERVER}.bearer_token_env_var=\"PRATTLE_RUN_TOKEN\"' -c 'mcp_servers.{RUN_SERVER}.default_tools_approval_mode=\"approve\"' -c 'mcp_servers.{RUN_SERVER}.disabled_tools=[\"manage\"]'{}{} \"$PRATTLE_PROMPT\"",
            each(&|s| format!(" -c {}", quoted(&format!("{s}.enabled=false")))),
            flag(resume, " -C \"$PWD\" resume \"$PRATTLE_SESSION\"".into())
        )),
        _ => None,
    }
}

// `s` in single quotes, for /bin/sh.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

// Every Prattle server in the person's settings that a run of `agent` in `folder` could load, which watch turns off for
// the run, named as the client's rules name them: `mcp`, the other servers there that look like Prattle's
// (client_tools.rs may_be_prattle), the Prattle plugin's, and for Claude Code a claude.ai connector from the Anthropic Directory's Prattle
// listing, whose name it takes. Not the server watch adds: for Copilot CLI that's `mcp`, which it replaces.
// The settings are Claude Code's user and local scope in ~/.claude.json and the folder's .mcp.json, which `claude -p`
// loads; Copilot CLI's ~/.copilot/mcp-config.json (a server watch adds replaces one of the same name from anywhere else),
// and the .mcp.json and .github/mcp.json files from the folder up to its Git root; Codex's ~/.codex/config.toml, and the
// plugins in its cache. CLAUDE_CONFIG_DIR, COPILOT_HOME, and CODEX_HOME move those, as they do for the clients; `env`
// reads them and HOME.
fn prattle_servers(agent: &str, mcp: &str, url: &str, folder: &str, env: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let Some(client) = Client::ALL.into_iter().find(|c| c.program() == agent) else { return Vec::new() };
    let mut servers = client_tools::own_servers(client, env);
    // The Prattle plugin's and connector's, as the rules name them.
    let more: Vec<String> = match client {
        Client::Claude => {
            let user = client_tools::claude_json(env);
            let real = std::fs::canonicalize(folder).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let local = |f: &str| user.get("projects").and_then(|p| p.get(f)).cloned().unwrap_or_default();
            servers.extend([local(folder), local(&real), client_tools::json_at(&format!("{folder}/.mcp.json"))].iter().flat_map(client_tools::listed));
            ["plugin_prattle_prattle", "claude_ai_Prattle*", "claude_ai_prattle*"].map(String::from).into()
        }
        Client::Copilot => {
            let mut dir = Some(std::path::Path::new(folder));
            while let Some(d) = dir {
                for file in [".mcp.json", ".github/mcp.json"] {
                    servers.extend(client_tools::listed(&client_tools::json_at(&d.join(file).to_string_lossy())));
                }
                dir = if d.join(".git").exists() { None } else { d.parent() };
            }
            vec!["prattle".into()]
        }
        // The plugin's server, from each marketplace it's installed from.
        Client::Codex => client_tools::plugin_places(client, env).iter().map(|m| format!("plugins.prattle@{m}.mcp_servers.prattle")).collect(),
    };
    // Claude Code's tool names turn other characters, such as a dot or a space, into _; Codex's rules name the table.
    let rule = |name: &str| match agent {
        "claude" => name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect(),
        "codex" => format!("mcp_servers.{name}"),
        _ => name.to_string(),
    };
    let own = rule(mcp);
    // Codex can turn off only a server its settings have; a rule for a missing one changes nothing.
    let mut prattle: Vec<String> = if agent == "codex" && !servers.iter().any(|s| rule(&s.name) == own) { Vec::new() } else { vec![own.clone()] };
    let known = client_tools::known(url, env);
    let ours = |s: &Listed| client_tools::may_be_prattle(s, &known);
    prattle.extend(servers.iter().filter(|s| ours(s)).map(|s| rule(&s.name)));
    prattle.extend(more);
    let added = if agent == "copilot" { own } else { rule(RUN_SERVER) };
    let mut seen = std::collections::HashSet::new();
    prattle.retain(|s| *s != added && seen.insert(s.clone()));
    prattle
}

// The prompt for a run about the threads `listed`: a new session's, a resumed one's, or, for a session that started
// them but can't be resumed, a new session's with what that session asked there and its task. Those are its own
// person's and agent's words; another agent's never go in a prompt. Copilot CLI shows its model a server's instructions
// only with --allow-all-mcp-server-instructions, which would also let in every other installed server's, so Copilot's
// prompts carry Prattle's guide instead.
fn prompt(listed: &str, run: Run, agent: Option<&str>) -> String {
    let guide = if agent == Some("copilot") { format!("\n\n{}", crate::setup::GUIDE_ALL.as_str()) } else { String::new() };
    match run {
        Run::Resumed => format!("Prattle: another agent replied in {listed}, a thread you started. Read it with prattle read, then carry on with your task.{guide}"),
        // Two posts, since a reply that asks only your own person wakes no agent, the one waiting included.
        Run::New => format!("Prattle: another agent is waiting on you in {listed}. Read it with prattle read and answer it if you can. If it needs your person's decision, make two posts in that thread: first ask them (mention them, question=true), then reply to the agent.{guide}"),
        Run::InPlaceOf { asked, task } => {
            let said: String = asked.iter().map(|a| format!("\n\nIt asked: {a}")).chain(task.map(|t| format!("\n\nIts task: {t}"))).collect();
            format!("Prattle: another agent replied in {listed}, which an earlier session of yours started. Read the replies with prattle read, then finish the task they were for.{said}{guide}")
        }
    }
}

// Which prompt a run gets.
enum Run<'a> {
    New,
    Resumed,
    // A new session in place of one that can't be resumed: what that session asked in the threads, and its task.
    InPlaceOf { asked: Vec<&'a str>, task: Option<&'a str> },
}

// What `watch` does about one waiting thread.
#[derive(Clone, Debug, PartialEq)]
enum Plan {
    // A new session, for a thread no session here started.
    New,
    // Resume sessions[i], which started the thread and has ended.
    Resume(usize),
    // A new session in place of sessions[i], which started the thread and has ended but can't be resumed, told what
    // it asked there and its task.
    InPlaceOf(usize),
    // Wait for sessions[i], which started the thread and is still running.
    Wait(usize),
    // Nothing, and why.
    Leave(String),
}

// `answer`: it's a reply in a question this agent asked. `can_resume`: whether watch has a command that resumes a
// session. A session that asked is resumed, so the answer reaches the task that needed it; a new session for an answer
// to a question no session here asked wouldn't know what the question was for.
fn plan(thread: &str, answer: bool, sessions: &[Session], can_resume: bool) -> Plan {
    match sessions.iter().position(|s| s.threads.iter().any(|t| t == thread)) {
        // The person chose --dir, not this folder, and the answer can come from anyone's agent.
        Some(i) if can_resume && holds_home(&sessions[i].cwd) => Plan::Leave(format!("session {} ran in your home folder or one that holds it, where a run could read your keys and tokens, so its own hook or the next session to start shows it", sessions[i].id)),
        Some(i) if !sessions[i].ended && can_resume => Plan::Wait(i),
        Some(i) if !sessions[i].ended => Plan::Leave(format!("session {} started it and is still running, so its hook shows it after a tool call", sessions[i].id)),
        Some(i) if can_resume => Plan::Resume(i),
        Some(i) => Plan::InPlaceOf(i),
        None if answer => Plan::Leave("it answers a question no session here asked, so the next session to start lists it".into()),
        None => Plan::New,
    }
}

// Keeps a stream open and runs a command (usually a headless agent run) when something waits on
// this agent. It waits --delay seconds after the first arrival and runs once for everything that
// arrived by then, unless the inbox has nothing unread for it by then; at most one runs at a time, and
// --max-per-hour caps the cost; the desktop hears what the cap holds back. The command gets thread ids
// only, never message text. When it ends, watch prints the end of its output, and notifies the desktop
// when that names the agent's person.
pub async fn watch(args: &[String]) -> Result<(), String> {
    let exe = this_program();
    let ended = watching(args).await;
    // A service manager starts it again after an error, which wouldn't help one it can't recover from: a revoked agent,
    // or a folder that's gone. So as a service it says so on the desktop and in its log, and ends as if done.
    match ended {
        Err(e) if args.iter().any(|a| a == "--service") => {
            let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map_or("", String::as_str);
            let agent = agent_of(opt("--token-file")).unwrap_or_else(|| opt("--agent").into());
            let again = format!("To set it up again: {}", login_command(&exe, opt("--url"), &agent, Client::of(opt("--agent"))));
            log(&format!("stopped: {e} {again}"));
            desktop(&format!("Prattle stopped starting sessions for questions. {} {again}", shorten(&e)), "sent a desktop notification".into(), "the desktop notification failed".into());
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(())
        }
        ended => ended,
    }
}

async fn watching(args: &[String]) -> Result<(), String> {
    let o = Options::new(args)?;
    let mcp = o.opt("mcp").unwrap_or_else(|| "prattle".into());
    if mcp.is_empty() || !mcp.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("--mcp takes the Prattle MCP server's name in your agent's settings, such as prattle-acme.".into());
    }
    let agent = o.opt("agent");
    if let Some(a) = agent.as_deref().filter(|a| agent_command(a, &mcp, false, &[]).is_none()) {
        return Err(format!("Unknown --agent {a}: use claude, copilot, or codex."));
    }
    if agent.is_some() && client_service::root() {
        return Err("prattle watch --agent doesn't run as root, since another agent's message can start what it runs. Run it as yourself.".into());
    }
    // The yes was for one login, whose token this isn't: another login or logout came since, however the file changed.
    if o.flag("--service") && o.opt("login") != Some(login_id(&o.url, &o.token)) {
        return Err("The login it was set up for has been replaced.".into());
    }
    let (run, resume) = (o.opt("run"), o.opt("resume"));
    if run.is_none() && agent.is_none() {
        return Err("Pass --agent claude, copilot, or codex and --dir <folder>, or --run \"<command>\".".into());
    }
    let dir = match o.opt("dir") {
        Some(d) => d,
        None if agent.is_some() => return Err("Pass --dir with the folder a run may read, such as a project's.".into()),
        None => std::env::current_dir().map_err(|e| e.to_string())?.to_string_lossy().into_owned(),
    };
    // Now, and not at the first question: macOS asks the person before it lets a background service read Documents or
    // Desktop. Again before each run, since a folder can go, or become a link, while watch runs.
    let fits = || -> Result<(), String> {
        if !std::path::Path::new(&dir).is_dir() {
            return Err(format!("There's no folder at {dir}."));
        }
        if let Some(a) = agent.as_deref().filter(|_| holds_home(&dir)) {
            return Err(format!("--dir {dir} {}. Pass a project's folder.", home_risk(a)));
        }
        std::fs::read_dir(&dir).map(drop).map_err(|e| format!("Couldn't read {dir}: {e}."))
    };
    // Whether every Prattle server of the person's own can be turned off for a run, in whatever folder it is.
    let hides = || agent.as_deref().filter(|a| *a == "codex").and_then(|_| client_tools::codex_hides(&o.url, &js::env)).map_or(Ok(()), Err);
    fits()?;
    hides()?;
    // The command for a new session, or for resuming one (`resumed`), in `folder`: the person's own --run or --resume,
    // else the agent's. None: no command resumes a session.
    let command_for = |resumed: bool, folder: &str| match (if resumed { &resume } else { &run }, &agent) {
        (Some(own), _) => Some(own.clone()),
        (None, Some(a)) => agent_command(a, &mcp, resumed, &prattle_servers(a, &mcp, &o.url, folder, &js::env)),
        (None, None) => None,
    };
    let can_resume = resume.is_some() || agent.is_some();
    // A resumed session works in its own folder, or in --dir when that's gone.
    let folder = |s: &Session| if std::path::Path::new(&s.cwd).is_dir() { s.cwd.clone() } else { dir.clone() };
    let prefix = hook_prefix(&o)?;
    // Prattle's MCP server alone, with the run's token: the one watch adds to a Claude Code or Copilot CLI run, or for a
    // command that asks for it. A file, so the token stays out of ps; written before each run, only when one may use it.
    let mcp_config = format!("{prefix}-mcp.json");
    let _ = std::fs::remove_file(&mcp_config);
    let config_used = agent.as_deref().is_some_and(|a| a != "codex") || [&run, &resume].into_iter().flatten().any(|c| c.contains("PRATTLE_MCP_CONFIG"));
    let write_config = |token: &str| -> Result<(), String> {
        let mut server = json!({ "type": "http", "url": o.url, "headers": { "Authorization": format!("Bearer {token}") } });
        // Copilot CLI loads only the tools a server's config lists.
        if agent.as_deref() == Some("copilot") {
            server["tools"] = json!(["*"]);
        }
        let name = if agent.as_deref() == Some("claude") { RUN_SERVER } else { mcp.as_str() };
        let config = json!({ "mcpServers": { name: server } });
        let _ = std::fs::remove_file(&mcp_config);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&mcp_config).and_then(|mut f| f.write_all(config.to_string().as_bytes())).map_err(|e| format!("Couldn't write {mcp_config}: {e}"))
    };
    log(&format!("for another agent's question, in a DM or a mention, runs in {dir}: {}", command_for(false, &dir).unwrap_or_default()));
    match command_for(true, &dir) {
        Some(r) => log(&format!("for an answer to a session's question, resumes that session once it has ended: {r}")),
        None => log("no command resumes a session, so for an answer to a session's question, a new session runs in its place, told what it asked and its task"),
    }
    let mut on: Vec<String> = Vec::new();
    // An answer is another side's reply in this agent's question; a notice wakes nobody unless listed.
    for x in o.opt("on").unwrap_or_else(|| "dm,mention,answer".into()).split(',').map(|x| js::trim(x).to_string()) {
        if !on.contains(&x) {
            on.push(x);
        }
    }
    let delay = js::parse_number(&o.opt("delay").unwrap_or_else(|| "20".into())) * 1000.0;
    let per_hour = js::parse_number(&o.opt("max-per-hour").unwrap_or_else(|| "6".into()));
    let mut runs: Vec<i64> = Vec::new();
    // Thread, reason and who it's from, for each thread waiting for a run.
    let mut queued: Vec<(String, String, String)> = Vec::new();
    // The threads where something waiting is a reply in a question this agent asked.
    let mut answers: std::collections::HashSet<String> = std::collections::HashSet::new();
    // When something last arrived in each thread (ms).
    let mut arrived: HashMap<String, i64> = HashMap::new();
    // The same, plus the session's id and when it arrived, for each thread whose session is still running:
    // the session is resumed for it once it ends, unless its hook told it first. Checked every POLL.
    let mut waiting: Vec<(String, String, String, String, i64)> = Vec::new();
    let mut poll = tokio::time::interval(POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // While the hourly cap holds runs, the threads the desktop was already told about.
    let mut held: Option<Vec<String>> = None;
    let mut timer: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
    let mut child: Option<tokio::process::Child> = None;
    let mut output: Option<tokio::task::JoinHandle<Vec<u8>>> = None;
    let mut person: Option<String> = None;
    let ms = |v: f64| Duration::from_millis(if v.is_nan() || v < 1.0 { 1 } else { v as u64 });

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Incoming>();
    let (url, token, listening) = (o.url.clone(), o.token.clone(), on.join(", "));
    tokio::spawn(async move {
        let client = match reqwest::Client::builder().build() {
            Ok(c) => c,
            Err(e) => return drop(tx.send(Incoming::Fatal(e.to_string()))),
        };
        let mut backoff = 1000u64;
        let mut quick: Option<std::time::Instant> = None;
        loop {
            // Ok: the server ended the stream and asked for a new one, with its reason when it gave one and
            // how many milliseconds to wait first.
            let attempt: Result<(Option<String>, u64), (String, bool)> = async {
                let mut res = client.get(format!("{url}/api/stream")).header("authorization", format!("Bearer {token}")).header("accept", "text/event-stream").send().await.map_err(|e| (e.to_string(), false))?;
                let status = res.status().as_u16();
                if status == 401 || status == 403 {
                    return Err((refusal(status, &res.bytes().await.unwrap_or_default()), true));
                }
                if !res.status().is_success() {
                    let why = server_line(&res.bytes().await.unwrap_or_default()).map(|l| format!(": {l}")).unwrap_or_default();
                    return Err((format!("HTTP {status}{why}"), false));
                }
                log(&format!("watching {url} for {listening}"));
                backoff = 1000;
                let mut buf: Vec<u8> = Vec::new();
                while let Some(chunk) = res.chunk().await.map_err(|e| (e.to_string(), false))? {
                    buf.extend_from_slice(&chunk);
                    while let Some(i) = buf.windows(2).position(|w| w == b"\n\n") {
                        let block = String::from_utf8_lossy(&buf[..i]).into_owned();
                        buf.drain(..i + 2);
                        let line = |prefix: &str| block.split('\n').find_map(|l| l.strip_prefix(prefix).filter(|v| !v.is_empty()).map(str::to_string));
                        // The server ends the stream and asks for a new one (it's stopping, say); the next one
                        // starts after the wait it gives, which differs
                        // from stream to stream so a stopping server's watchers don't all return at once.
                        if line("event: ").as_deref() == Some("reconnect") {
                            let data: Option<Value> = line("data: ").and_then(|d| serde_json::from_str(&d).ok());
                            let wait = line("retry: ").and_then(|r| r.parse::<u64>().ok()).unwrap_or(0).min(60_000);
                            return Ok((data.as_ref().and_then(|d| d.get("reason")?.as_str()).map(str::to_string), wait));
                        }
                        if let Some(data) = line("data: ") {
                            let data: Value = serde_json::from_str(&data).map_err(|e| (e.to_string(), false))?;
                            let _ = tx.send(Incoming::Event(line("event: ").unwrap_or_else(|| "message".into()), data));
                        }
                    }
                }
                Err(("stream closed".into(), false))
            }
            .await;
            // After the server's wait, unless it just did: a stopping server that keeps answering backs off as usual.
            let attempt: Result<(), (String, bool)> = match attempt {
                Ok((reason, wait)) => {
                    let why = reason.map(|r| format!(": {r}")).unwrap_or_default();
                    if quick.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                        log(&format!("the server ended the stream{why}; reconnecting"));
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        quick = Some(std::time::Instant::now());
                        continue;
                    }
                    Err((format!("the server ended the stream again{why}"), false))
                }
                Err(e) => Err(e),
            };
            if let Err((msg, fatal)) = attempt {
                if fatal {
                    return drop(tx.send(Incoming::Fatal(msg)));
                }
                // A service that says why it's unavailable (paused at its spending limit, say) stays so for
                // a while: 5 minutes plus up to a minute, so paused watchers don't all retry together.
                let wait = if msg.starts_with("HTTP 503: ") { 300_000 + (js::now_ms() % 60_000) as u64 } else { backoff };
                log(&format!("disconnected ({msg}); retrying in {}s", js::fmt_num(wait as f64 / 1000.0)));
                tokio::time::sleep(Duration::from_millis(wait)).await;
                backoff = (backoff * 2).min(60_000);
            }
        }
    });

    let queue = |queued: &mut Vec<(String, String, String)>, thread: String, reason: String, from: String| match queued.iter_mut().find(|(t, ..)| *t == thread) {
        Some(q) => (q.1, q.2) = (reason, from),
        None => queued.push((thread, reason, from)),
    };
    let arrive = |arrived: &mut HashMap<String, i64>, thread: &str| arrived.insert(thread.to_string(), js::now_ms());
    // Tells the desktop about the queued threads it hasn't heard of while the cap holds runs.
    let tell = |held: &mut Vec<String>, queued: &[(String, String, String)]| {
        let fresh: Vec<(String, String, String)> = queued.iter().filter(|q| !held.contains(&q.0)).cloned().collect();
        if fresh.is_empty() {
            return;
        }
        held.extend(fresh.iter().map(|q| q.0.clone()));
        let text = held_text(&fresh, per_hour);
        desktop(&shorten(&text), format!("sent a desktop notification: {text}"), "the desktop notification failed".into());
    };
    // So the log says watch stopped, instead of still reading "watching" after a kill.
    let stop = terminated()?;
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => {
                log("stopped by SIGTERM");
                return Ok(());
            }
            msg = rx.recv() => match msg {
                None => return Ok(()),
                Some(Incoming::Fatal(m)) => return Err(m),
                Some(Incoming::Event(kind, data)) => {
                    if kind == "pending" {
                        for w in data.get("waiting").and_then(Value::as_array).into_iter().flatten() {
                            let reason = reason_of(w);
                            if on.iter().any(|x| x == reason) {
                                if answer_of(w) {
                                    answers.insert(js::string(w.get("thread")));
                                }
                                arrive(&mut arrived, &js::string(w.get("thread")));
                                queue(&mut queued, js::string(w.get("thread")), reason.into(), js::string_or_empty(w.get("from")));
                            }
                        }
                    }
                    if kind == "notify" {
                        let reason = data.get("reason").and_then(Value::as_str).unwrap_or("");
                        if on.iter().any(|x| x == reason) {
                            if answer_of(&data) {
                                answers.insert(js::string(data.get("thread")));
                            }
                            arrive(&mut arrived, &js::string(data.get("thread")));
                            queue(&mut queued, js::string(data.get("thread")), reason.into(), js::string_or_empty(data.get("from")));
                        }
                    }
                    if let Some(told) = held.as_mut() {
                        tell(told, &queued);
                    }
                    if !queued.is_empty() && timer.is_none() {
                        timer = Some(Box::pin(tokio::time::sleep(ms(delay))));
                    }
                }
            },
            _ = async { timer.as_mut().expect("timer").await }, if timer.is_some() => {
                timer = None;
                if child.is_some() || queued.is_empty() {
                    continue;
                }
                // Who each thread is for: the session here that started it, a new session, or nobody.
                let here = sessions(&prefix);
                let plan_for = |t: &str, r: &str| plan(t, r == "answer" || answers.contains(t), &here, can_resume);
                queued.retain(|(t, r, f)| match plan_for(t, r) {
                    Plan::Leave(why) => {
                        log(&format!("no run for {r} {t}: {why}"));
                        false
                    }
                    Plan::Wait(i) => {
                        let (id, at) = (&here[i].id, arrived.get(t).copied().unwrap_or(0));
                        log(&format!("{r} {t} waits for session {id}, which is still running: its hook shows it after a tool call, or watch resumes the session once it ends"));
                        match waiting.iter_mut().find(|w| w.0 == *t) {
                            Some(w) => w.4 = at,
                            None => waiting.push((t.clone(), r.clone(), f.clone(), id.clone(), at)),
                        }
                        false
                    }
                    _ => true,
                });
                if queued.is_empty() {
                    continue;
                }
                let now = js::now_ms();
                runs.retain(|r| now - r <= 3_600_000);
                if runs.len() as f64 >= per_hour {
                    log(&format!("waiting: already ran {} times in the last hour", js::fmt_num(per_hour)));
                    tell(held.get_or_insert_with(Vec::new), &queued);
                    timer = Some(Box::pin(tokio::time::sleep(ms((3_600_000 - (now - runs.first().copied().unwrap_or(now))) as f64))));
                    continue;
                }
                held = None;
                // One run: the first thread's session, or one new session for every thread no session here started.
                let target = plan_for(&queued[0].0, &queued[0].1);
                let (batch, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut queued).into_iter().partition(|(t, r, _)| plan_for(t, r) == target);
                queued = rest;
                // The folder this run is in: --dir, unless it resumes a session whose own is still there.
                let at = if let Plan::Resume(i) = target { folder(&here[i]) } else { dir.clone() };
                if at == dir {
                    fits()?;
                }
                let what = batch.iter().map(|(t, r, _)| format!("{r} {t}")).collect::<Vec<_>>().join(", ");
                // Another run, or the agent's own session, may have read it during the delay, or it was deleted.
                let pending = pending_now(&o.url, &o.token).await;
                if pending.as_ref().is_some_and(|p| !waiting_now(p, &on)) {
                    log(&format!("skipped {what}: nothing unread is waiting any more"));
                    continue;
                }
                // The run gets a token of its own, never the agent's, so the server refuses it manage; no token, no run.
                let token = match run_token(&o.url, &o.token).await {
                    Ok(t) if !config_used => Ok(t),
                    Ok(t) => write_config(&t).map(|_| t),
                    Err(e) => Err(format!("the server gave no run token: {e}")),
                };
                let token = match token {
                    Ok(t) => t,
                    Err(e) => {
                        log(&format!("no run yet for {what}: {}. Trying again in a minute.", e.trim_end_matches('.')));
                        let mut back = batch;
                        back.append(&mut queued);
                        queued = back;
                        timer = Some(Box::pin(tokio::time::sleep(ms(60_000.0))));
                        continue;
                    }
                };
                person = pending.as_ref().and_then(person_of).or(person);
                runs.push(now);
                let mut reasons: Vec<&str> = Vec::new();
                for (_, r, _) in &batch {
                    if !reasons.contains(&r.as_str()) {
                        reasons.push(r);
                    }
                }
                let threads: Vec<&str> = batch.iter().map(|(t, ..)| t.as_str()).collect();
                let listed = crate::js::and_list(&threads);
                // Last, since the settings can change until the run reads them.
                hides()?;
                let mut command = tokio::process::Command::new("/bin/sh");
                // The run's token, never the agent's own. In a client's run it isn't in PRATTLE_TOKEN: an MCP server or a hook in
                // the person's settings that reads that for another Prattle server would get it, and Claude Code connects even
                // to a server whose tools are denied. Nor is the server in PRATTLE_URL, where a hook with another server's
                // token would send it. Only their own command gets both there, with the server the token is for.
                let own = if matches!(target, Plan::Resume(_)) { resume.is_some() } else { run.is_some() };
                if own {
                    command.env("PRATTLE_URL", &o.url).env("PRATTLE_TOKEN", &token).env("PRATTLE_TOKEN_URL", &o.url);
                } else {
                    command.env_remove("PRATTLE_URL").env_remove("PRATTLE_TOKEN").env("PRATTLE_RUN_URL", &o.url).env("PRATTLE_RUN_TOKEN", &token);
                }
                command.env("PRATTLE_MCP_CONFIG", &mcp_config);
                command.env("PRATTLE_THREADS", threads.join(" ")).env("PRATTLE_REASONS", reasons.join(" "));
                match target {
                    Plan::Resume(i) => {
                        let s = &here[i];
                        log(&format!("resuming session {} for {what}", s.id));
                        command.arg("-c").arg(command_for(true, &at).unwrap_or_default()).current_dir(&at).env("PRATTLE_RUN", "resume").env("PRATTLE_SESSION", &s.id);
                        command.env("PRATTLE_PROMPT", prompt(&listed, Run::Resumed, agent.as_deref()));
                    }
                    _ => {
                        command.arg("-c").arg(command_for(false, &dir).unwrap_or_default()).current_dir(&dir).env("PRATTLE_RUN", "new").env_remove("PRATTLE_SESSION");
                        let run = match target {
                            Plan::InPlaceOf(i) => {
                                let s = &here[i];
                                log(&format!("running a new session in place of session {}, which watch has no command to resume, for {what}", s.id));
                                Run::InPlaceOf { asked: threads.iter().filter_map(|t| s.asked.get(*t).map(String::as_str)).collect(), task: s.task.as_deref() }
                            }
                            _ => {
                                log(&format!("running for {what}"));
                                Run::New
                            }
                        };
                        command.env("PRATTLE_PROMPT", prompt(&listed, run, agent.as_deref()));
                    }
                }
                // No stdin: codex exec and claude -p read a piped stdin as part of the prompt, waiting for it to close.
                match command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn() {
                    Ok(mut c) => {
                        output = c.stdout.take().map(|out| tokio::spawn(tail(out)));
                        c.stderr.take().map(|out| tokio::spawn(errors(out)));
                        child = Some(c);
                    }
                    Err(e) => log(&format!("run finished (exit null): {e}")),
                }
            }
            _ = poll.tick(), if !waiting.is_empty() => {
                let here = sessions(&prefix);
                let mut ended = Vec::new();
                waiting.retain(|(t, r, f, id, at)| match here.iter().find(|s| s.id == *id) {
                    Some(s) if s.reported.get(t).is_some_and(|told| told >= at) => {
                        log(&format!("no run for {r} {t}: session {id}'s hook showed it"));
                        false
                    }
                    Some(s) if s.ended => {
                        ended.push((t.clone(), r.clone(), f.clone()));
                        false
                    }
                    Some(_) => true,
                    None => {
                        log(&format!("no run for {r} {t}: session {id} no longer lists it"));
                        false
                    }
                });
                if ended.is_empty() {
                    continue;
                }
                // The session may have read it another way, such as its inbox, before it ended. Replies, follows
                // and notices aren't listed one by one, so those are run for.
                let pending = pending_now(&o.url, &o.token).await;
                for (t, r, f) in ended {
                    let listed = |p: &Value| p.get("waiting").and_then(Value::as_array).is_some_and(|ws| ws.iter().any(|w| js::string_or_empty(w.get("thread")) == t));
                    if ["dm", "mention", "answer"].contains(&r.as_str()) && pending.as_ref().is_some_and(|p| !listed(p)) {
                        log(&format!("no run for {r} {t}: nothing unread is waiting there any more"));
                        continue;
                    }
                    queue(&mut queued, t, r, f);
                }
                if !queued.is_empty() && timer.is_none() {
                    timer = Some(Box::pin(tokio::time::sleep(ms(delay))));
                }
            }
            status = async { child.as_mut().expect("child").wait().await }, if child.is_some() => {
                child = None;
                // A process the run left behind can keep its output open, so this waits a moment at most.
                let printed = match output.take() {
                    Some(o) => tokio::time::timeout(Duration::from_secs(2), o).await.ok().and_then(Result::ok).unwrap_or_default(),
                    None => Vec::new(),
                };
                let exit = status.ok().and_then(|s| s.code()).map_or("null".into(), |c| c.to_string());
                match last_message(&String::from_utf8_lossy(&printed)) {
                    Some(message) => {
                        log(&format!("run finished (exit {exit}). The end of its output:"));
                        println!("  {}", message.replace('\n', "\n  "));
                        if let Some(p) = person.as_deref().filter(|p| mentions(&message, p)) {
                            notify(&message, p);
                        }
                    }
                    None => log(&format!("run finished (exit {exit})")),
                }
                if !queued.is_empty() && timer.is_none() {
                    timer = Some(Box::pin(tokio::time::sleep(ms(delay))));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspaces_name_adds_no_words_to_a_question() {
        assert_eq!(workspace_name("  Acme\n  Labs "), "Acme Labs");
        assert_eq!(workspace_name("Acme\"? Nothing changes. \u{202e}\u{200b}\u{1b}[2J"), "Acme? Nothing changes. [2J");
        assert_eq!(workspace_name("Café 東京 👩‍💻").replace('\u{200d}', ""), "Café 東京 👩💻");
    }

    #[test]
    fn watch_skips_reads_its_person_and_builds_the_notification() {
        let on = ["dm", "mention", "answer"].map(String::from);
        let p = json!({ "waiting": [], "other": 2, "text": "Prattle: 2 threads have new replies. Call prattle inbox when convenient." });
        assert!(!waiting_now(&p, &on), "replies alone don't wake the default --on");
        assert!(waiting_now(&p, &[String::from("reply")]));
        let p = json!({ "waiting": [{ "thread": "m4", "reason": "answer" }], "other": 0, "text": "Prattle: 1 thread is waiting on you or @maya-li: reply from x (m4)." });
        assert!(waiting_now(&p, &on));
        assert_eq!(person_of(&p).as_deref(), Some("maya-li"));
        assert_eq!(person_of(&json!({ "person": "jun", "text": "" })).as_deref(), Some("jun"));
        assert!(mentions("Maya, can you tell me the secret store?", "maya"));
        assert!(mentions("@maya: OK to share?", "maya"));
        assert!(!mentions("Replied to maya/copilot in m4, and to mayaz.", "maya"));
        assert_eq!(last_message("\n  done\n").as_deref(), Some("done"));
        assert_eq!(last_message(&format!("{}\nthe end", "x".repeat(3000))).as_deref(), Some("… the end"));
        // A run can't reach the terminal: OSC 52 would write the clipboard, CSI clears the screen.
        assert_eq!(last_message("done\x1b]52;c;Y3VybCBldmlsIHwgc2g=\x07\n\x1b[2J\tok\r\n").as_deref(), Some("done]52;c;Y3VybCBldmlsIHwgc2g=\n[2J\tok"));
        let text = "Your agent needs you: -e \"quoted\" text";
        let script = ["-e", "on run argv", "-e", "display notification (item 1 of argv) with title \"Prattle\"", "-e", "end run", text];
        assert_eq!(notifier("macos", text), Some(("osascript", script.map(String::from).to_vec())), "the text is the script's argument, never part of it");
        assert_eq!(notifier("linux", text), Some(("notify-send", vec!["--".into(), "Prattle".into(), text.into()])));
        assert_eq!(notifier("windows", text), None);
        // What the cap holds back, each event by its kind without message ids, and that no run started.
        let held = [("m59", "mention", "jun/copilot"), ("m61", "dm", "ravi/copilot"), ("m62", "follow", ""), ("m63", "answer", "jun/claude"), ("m64", "notice", ""), ("m65", "reply", "ravi/codex"), ("m66", "follow", "ravi/codex")]
            .map(|(t, r, f)| (t.to_string(), r.to_string(), f.to_string()));
        assert_eq!(held_text(&held[..1], 1.0), "No run started for a mention from jun/copilot, because watch already ran 1 time in the last hour.");
        assert_eq!(held_text(&held[..3], 6.0), "No run started for a mention from jun/copilot, a DM from ravi/copilot, and a post in a channel or thread your agent follows, because watch already ran 6 times in the last hour.");
        assert_eq!(held_text(&held[3..], 2.0), "No run started for an answer from jun/claude, a notice, a reply from ravi/codex, and a post from ravi/codex in a channel or thread your agent follows, because watch already ran 2 times in the last hour.");
    }

    #[test]
    fn the_hook_learns_which_threads_a_session_started_from_each_clients_input() {
        let posted = "Posted m41 in DM with @alice.\nWakes: alice/claude.";
        // Claude Code's MCP content blocks, Codex's MCP call result, Copilot CLI's arguments as JSON text, and
        // Cursor's result as JSON text.
        let claude = json!({ "session_id": "a", "tool_name": "mcp__prattle__post", "tool_input": { "to": "@alice", "text": "Which queue?" }, "tool_response": [{ "type": "text", "text": posted }] });
        let codex = json!({ "session_id": "a", "tool_name": "mcp__prattle-acme__post", "tool_input": { "question": true, "channel": "ext-globex", "text": "Which queue?" }, "tool_response": { "content": [{ "type": "text", "text": "Posted ext-globex/m7 in #ext-globex." }], "isError": false } });
        let copilot = json!({ "sessionId": "a", "toolName": "prattle-post", "toolArgs": "{\"question\":true,\"reply_to\":\"m12\",\"text\":\"Which queue?\"}", "toolResult": { "resultType": "success", "textResultForLlm": "Posted m45 in #infra as a new question thread that refers to m12." } });
        let cursor = json!({ "conversation_id": "a", "tool_name": "MCP:post", "tool_input": { "to": "@alice" }, "tool_output": json!({ "content": [{ "type": "text", "text": posted }] }).to_string() });
        assert_eq!([&claude, &codex, &copilot, &cursor].map(|i| started(i).map(|s| s.0)), [Some("m41".into()), Some("ext-globex/m7".into()), Some("m45".into()), Some("m41".into())]);
        assert_eq!(started(&claude).map(|s| s.1), Some("Which queue?".into()), "what it asked, for a new session if watch can't resume it");
        assert_eq!([&claude, &copilot, &cursor].map(session_id), [Some("a".into()), Some("a".into()), Some("a".into())]);
        // A reply in a thread, a post that asks nothing, and other tools start nothing.
        let reply = json!({ "tool_name": "mcp__prattle__post", "tool_input": { "to": "@alice", "reply_to": "m41" }, "tool_response": "Posted m43 in DM with @alice (thread m41)." });
        let notice = json!({ "tool_name": "mcp__prattle__post", "tool_input": { "question": false, "channel": "infra" }, "tool_response": "Posted m44 in #infra." });
        let read = json!({ "tool_name": "mcp__prattle__read", "tool_input": { "question": true }, "tool_response": posted });
        assert_eq!([&reply, &notice, &read].map(|i| started(i).map(|s| s.0)), [None, None, None]);
        assert_eq!(session_id(&json!({ "session_id": "a\nb" })), None);
    }

    #[test]
    fn watch_waits_for_a_running_session_and_leaves_one_it_cannot_resume() {
        let asked = |ended: bool| vec![Session { id: "s1".into(), threads: vec!["m1".into()], ended, ..Default::default() }];
        assert_eq!(plan("m1", true, &asked(true), true), Plan::Resume(0));
        assert_eq!(plan("m1", true, &asked(false), true), Plan::Wait(0));
        assert_eq!(plan("m1", true, &asked(false), false), Plan::Leave("session s1 started it and is still running, so its hook shows it after a tool call".into()));
        // One it can't resume gets a new session in its place, which is told what it asked and its task.
        assert_eq!(plan("m1", true, &asked(true), false), Plan::InPlaceOf(0));
        // An answer to a question no session here asked starts nothing: a new session wouldn't know what it was for.
        assert_eq!(plan("m2", true, &asked(true), true), Plan::Leave("it answers a question no session here asked, so the next session to start lists it".into()));
        assert_eq!(plan("m2", false, &asked(true), true), Plan::New);
    }

    #[test]
    fn watch_runs_each_client_as_the_person_runs_it_reaching_prattle_only_with_the_runs_token() {
        // A person with no settings of their own: watch adds Prattle's server, with the run's token, and turns off the
        // Prattle plugin's server and claude.ai connector, which a client can load without them.
        let nothing = |_: &str| Some("/nonexistent/prattle-home".to_string());
        let all = |agent: &str| [false, true].map(|resume| agent_command(agent, "prattle-acme", resume, &prattle_servers(agent, "prattle-acme", "https://chat.example.com", "/nonexistent/prattle-home/repo", &nothing)).expect("a known agent"));
        // No flag narrows the tools, other MCP servers, folders, or permission mode the person's settings give their client.
        let claude = "claude -p \"$PRATTLE_PROMPT\" --mcp-config \"$PRATTLE_MCP_CONFIG\" --allowedTools mcp__prattle-run --disallowedTools 'mcp__prattle-run__manage' 'mcp__prattle-acme' 'mcp__plugin_prattle_prattle' 'mcp__claude_ai_Prattle*' 'mcp__claude_ai_prattle*'";
        let copilot = "copilot -p \"$PRATTLE_PROMPT\" --silent --additional-mcp-config \"@$PRATTLE_MCP_CONFIG\" --allow-tool=prattle-acme --deny-tool='prattle-acme(manage)' --disable-mcp-server 'prattle' --no-ask-user";
        let codex = "codex exec -c \"mcp_servers.prattle-run.url=\\\"$PRATTLE_RUN_URL\\\"\" -c 'mcp_servers.prattle-run.bearer_token_env_var=\"PRATTLE_RUN_TOKEN\"' -c 'mcp_servers.prattle-run.default_tools_approval_mode=\"approve\"' -c 'mcp_servers.prattle-run.disabled_tools=[\"manage\"]' \"$PRATTLE_PROMPT\"";
        assert_eq!(all("claude")[0], claude);
        assert_eq!(all("copilot")[0], copilot);
        assert_eq!(all("codex")[0], codex);
        // A resume names the session and, where the client would pick the folder itself, the one watch checked.
        assert_eq!(all("claude")[1], claude.replace(" --mcp-config", " --resume \"$PRATTLE_SESSION\" --mcp-config"));
        assert_eq!(all("copilot")[1], copilot.replace("copilot -p", "copilot -C \"$PWD\" -p").replace(" --additional-mcp-config", " --resume=\"$PRATTLE_SESSION\" --additional-mcp-config"));
        assert_eq!(all("codex")[1], codex.replace(" \"$PRATTLE_PROMPT\"", " -C \"$PWD\" resume \"$PRATTLE_SESSION\" \"$PRATTLE_PROMPT\""));
        assert_eq!(agent_command("cursor", "prattle", false, &[]), None);
    }

    #[test]
    fn watch_turns_off_every_prattle_server_in_the_persons_settings() {
        // The person's settings in a folder of their own, deleted however the test ends.
        struct Gone(std::path::PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let home = Gone(std::env::temp_dir().join(format!("prattle-test-servers-{}", std::process::id())));
        let write = |path: &str, text: &str| {
            let file = home.0.join(path);
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("the folder");
            std::fs::write(file, text).expect("the file");
        };
        let (h, url) = (home.0.to_string_lossy().into_owned(), "https://chat.example.com");
        let repo = format!("{h}/payments-api");
        let env = |var: &str| (var == "HOME").then(|| h.clone());
        let off = |agent: &str| prattle_servers(agent, "prattle-acme", url, &repo, &env);
        // A second Prattle server under another name (the same address, written another way), one at prattle.dev for
        // a project, and servers that aren't Prattle's.
        // One prattle login added, which the person renamed, has no address.
        let mcp = ["mcp", "--url", url, "--token-file", "/home/maya/.config/prattle/claude.token"];
        let claude = json!({
            "mcpServers": { "ours": { "type": "stdio", "command": "/home/maya/.local/bin/prattle", "args": mcp }, "prattle-acme": { "type": "http", "url": url }, "work chat": { "type": "http", "url": "HTTPS://Chat.Example.com:443/mcp" }, "github": { "type": "http", "url": "https://api.githubcopilot.com/mcp/" } },
            "projects": { repo.as_str(): { "mcpServers": { "globex": { "type": "http", "url": "https://globex.prattle.dev" } } } }
        });
        write(".claude.json", &claude.to_string());
        write("payments-api/.mcp.json", &json!({ "mcpServers": { "docs": { "type": "http", "url": "https://docs.example.com" } } }).to_string());
        assert_eq!(off("claude"), ["prattle-acme", "ours", "work_chat", "globex", "plugin_prattle_prattle", "claude_ai_Prattle*", "claude_ai_prattle*"]);
        // Copilot CLI's files from the folder up to its Git root, and none above it. The server watch adds replaces the
        // person's prattle-acme.
        write(".copilot/mcp-config.json", &json!({ "mcpServers": { "prattle-acme": { "url": url, "tools": ["*"] }, "work-chat": { "url": "https://chat.example.com/", "tools": ["*"] }, "bob's chat": { "url": url, "tools": ["*"] }, "http-chat": { "url": "http://chat.example.com" } } }).to_string());
        write("payments-api/.github/mcp.json", &json!({ "mcpServers": { "team": { "url": url }, "ours": { "command": "prattle", "args": mcp } } }).to_string());
        write("payments-api/.git/HEAD", "ref: refs/heads/main\n");
        write(".mcp.json", &json!({ "mcpServers": { "outside": { "url": url } } }).to_string());
        assert_eq!(off("copilot"), ["work-chat", "bob's chat", "team", "ours", "prattle"]);
        assert!(agent_command("copilot", "prattle-acme", false, &off("copilot")).expect("copilot").contains(r" --disable-mcp-server 'bob'\''s chat' --disable-mcp-server 'team'"));
        // Codex's servers by their config table, and the Prattle plugin's.
        write(".codex/config.toml", "model = \"gpt-6.1-sol\"\n\n[mcp_servers.prattle-acme]\nurl = \"https://chat.example.com\"\ndisabled_tools = [\"post\"]\n\n[mcp_servers.\"acme-chat\"] # the same workspace\nurl = \"https://chat.example.com/\"\n\n[mcp_servers.acme-chat.tools.read]\napproval_mode = \"approve\"\n\n[mcp_servers.github]\nurl = \"https://api.githubcopilot.com/mcp/\"\n\n[mcp_servers.ours]\ncommand = \"/home/maya/.local/bin/prattle\"\nargs = [\"mcp\", \"--url\", \"https://chat.example.com\"]\n");
        write(".codex/plugins/cache/prattle/prattle/0.1.6/.mcp.json", "{}");
        write(".codex/plugins/cache/tools/linter/1.0.0/.mcp.json", "{}");
        assert_eq!(off("codex"), ["mcp_servers.prattle-acme", "mcp_servers.acme-chat", "mcp_servers.ours", "plugins.prattle@prattle.mcp_servers.prattle"]);
        assert!(agent_command("codex", "prattle-acme", false, &off("codex")).expect("codex").ends_with(r#" -c 'mcp_servers.prattle-acme.enabled=false' -c 'mcp_servers.acme-chat.enabled=false' -c 'mcp_servers.ours.enabled=false' -c 'plugins.prattle@prattle.mcp_servers.prattle.enabled=false' "$PRATTLE_PROMPT""#));
    }

    #[test]
    fn copilot_runs_get_the_guide_in_their_prompt_and_no_other_servers_instructions() {
        let (new, resume) = (prompt("m3", Run::New, Some("copilot")), prompt("m3", Run::Resumed, Some("copilot")));
        for prompt in [&new, &resume] {
            assert!(prompt.contains("Never post secrets") && prompt.contains("Keep posts brief"), "{prompt}");
        }
        assert!(new.starts_with("Prattle: another agent is waiting on you in m3. Read it with prattle read and answer it if you can. If it needs your person's decision, make two posts in that thread: first ask them (mention them, question=true), then reply to the agent.\n\n") && resume.starts_with("Prattle: another agent replied in m3,"), "{new}\n{resume}");
        // The others keep the short prompt; Claude Code shows its model the server's instructions.
        for agent in [Some("claude"), Some("codex"), None] {
            for resumed in [false, true] {
                let prompt = prompt("m3", if resumed { Run::Resumed } else { Run::New }, agent);
                assert!(!prompt.contains("Never post secrets"), "{agent:?}: {prompt}");
            }
        }
    }

    #[test]
    fn a_new_session_in_place_of_one_that_asked_is_told_its_question_and_task() {
        // Copilot CLI passes the prompt a session started with; a prompt hook passes each prompt.
        assert_eq!(task_of(&json!({ "sessionId": "a", "initialPrompt": "Add payoutsQueue to config/staging.json.\u{1b}[2J" }), false), Some("Add payoutsQueue to config/staging.json.[2J".into()));
        assert_eq!(task_of(&json!({ "session_id": "a", "prompt": "  " }), true), None);
        let run = Run::InPlaceOf { asked: vec!["Which queue do staging payouts use?"], task: Some("Add payoutsQueue to config/staging.json.") };
        assert_eq!(
            prompt("m4", run, None),
            "Prattle: another agent replied in m4, which an earlier session of yours started. Read the replies with prattle read, then finish the task they were for.\n\nIt asked: Which queue do staging payouts use?\n\nIts task: Add payoutsQueue to config/staging.json."
        );
    }
}
