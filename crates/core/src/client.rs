// Commands that run on a person's machine next to their agent. They talk to a Prattle server
// over HTTP with the agent's token and never open the database.
use crate::js;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

struct Options {
    url: String,
    token: String,
    args: Vec<String>,
}

impl Options {
    fn new(args: &[String]) -> Result<Options, String> {
        let mut o = Options { url: String::new(), token: String::new(), args: args.to_vec() };
        let url = o.opt("url").or_else(|| std::env::var("PRATTLE_URL").ok()).unwrap_or_else(|| "http://127.0.0.1:7340".into());
        o.url = url.strip_suffix('/').map(str::to_string).unwrap_or(url);
        // A file keeps the token out of the hook command, which Claude Code saves in its session transcript.
        let token = match (o.opt("token"), o.opt("token-file")) {
            (Some(t), _) => Some(t),
            (None, Some(path)) => Some(token_file(&path)?),
            (None, None) => std::env::var("PRATTLE_TOKEN").ok(),
        };
        o.token = token.filter(|t| !t.is_empty()).ok_or("Pass --token-file with the file that holds this agent's Prattle token, or set PRATTLE_TOKEN.")?;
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

// The token in the file at `path`, where a leading ~/ is the home folder.
fn token_file(path: &str) -> Result<String, String> {
    let full = match (path.strip_prefix("~/"), js::env("HOME")) {
        (Some(rest), Some(home)) => format!("{}/{rest}", home.trim_end_matches('/')),
        _ => path.to_string(),
    };
    let text = std::fs::read_to_string(&full).map_err(|e| format!("Couldn't read the token file {path}: {e}"))?;
    let token = text.trim();
    if token.is_empty() {
        return Err(format!("The token file {path} is empty. Put this agent's Prattle token in it."));
    }
    Ok(token.to_string())
}

// Whether a read-only run in `dir` could read the person's keys and tokens: `/`, the home folder, or a folder that
// holds it, such as /Users.
fn holds_home(dir: &str) -> bool {
    let Ok(dir) = std::fs::canonicalize(dir) else { return false };
    dir.parent().is_none() || js::env("HOME").and_then(|home| std::fs::canonicalize(home).ok()).is_some_and(|home| home.starts_with(&dir))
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
    serde_json::from_slice::<Value>(body).ok().and_then(|v| v.get("error")?.as_str()?.lines().next().map(|l| l.trim().to_string())).filter(|r| !r.is_empty())
}

fn refusal(status: u16, body: &[u8]) -> String {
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

// The start of the hook's file names for one server and token.
fn hook_prefix(o: &Options) -> Result<String, String> {
    let key = crate::core::sha256_hex(&format!("{} {}", o.url, o.token));
    Ok(format!("{}/prattle-hook-{}", state_dir()?, &key[..16]))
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
        // A run `watch` started for another agent's request records no thread, so it's never resumed with more tools.
        let started = started(&input).filter(|_| std::env::var("PRATTLE_RUN").as_deref() != Ok("new"));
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
    let _ = writeln!(stdout, "{out}");
}

fn log(msg: &str) {
    println!("{} {msg}", js::iso(js::now_ms()));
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

// The end of what a run printed, for the log: up to its last 2,000 characters, from a line start, without control
// characters but newlines and tabs, so the run can't send the terminal escape sequences (OSC 52 writes the clipboard).
fn last_message(out: &str) -> Option<String> {
    let out: String = out.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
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

// The commands `watch --agent` runs. Flags are from each CLI's documentation; the prompt and session id come from
// the environment, never the command. No run gets Prattle's `manage`, which acts as the person in Settings: another
// person's agent mustn't be able to ask an unattended agent to invite, remove, or change roles.
struct Commands {
    // For another agent's DM or mention: a new session (never a continuation of one of yours) with read-only tools
    // plus Prattle's, loading only Prattle's MCP server, so tools the person approved for other servers stay out.
    new: Option<String>,
    // For a reply in a DM a session started, from the agent it wrote to: that session, with its own tools.
    resume: String,
    // For any other reply in a thread a session started, which anyone in the channel can write: that session,
    // with the new session's limits.
    read_only_resume: Option<String>,
}

fn commands(agent: &str, mcp: &str) -> Option<Commands> {
    match agent {
        // --tools doesn't cover MCP tools, so --strict-mcp-config leaves out every other server. --disallowedTools
        // takes manage out of the session, and a deny rule wins over an allow rule. A resumed session keeps none of
        // these, so the read-only one passes them again.
        "claude" => {
            let read_only = |resume: &str| format!("claude -p \"$PRATTLE_PROMPT\"{resume} --tools Read,Grep,Glob --permission-mode dontAsk --strict-mcp-config --mcp-config \"$PRATTLE_MCP_CONFIG\" --allowedTools mcp__{mcp} --disallowedTools mcp__{mcp}__manage");
            Some(Commands {
                new: Some(read_only("")),
                resume: format!("claude -p \"$PRATTLE_PROMPT\" --resume \"$PRATTLE_SESSION\" --allowedTools mcp__{mcp} --disallowedTools mcp__{mcp}__manage"),
                read_only_resume: Some(read_only(" --resume \"$PRATTLE_SESSION\"")),
            })
        }
        // Copilot names an MCP server's tools <server>-<tool>; the list comes from Prattle's own, so it can't drift.
        // Deny rules win over allow rules, even --allow-all, and a resumed session keeps the approvals it was given,
        // so every run denies manage.
        // --silent prints only the answer, without the tool calls and usage. A read-only run starts none of Copilot's
        // built-in MCP servers, whose tools it couldn't use, and reads only its folder, not the temp folder too.
        "copilot" => {
            let tools: String = crate::tools::NAMES.iter().filter(|name| **name != "manage").map(|name| format!(",{mcp}-{name}")).collect();
            let read_only = |resume: &str| format!("copilot -p \"$PRATTLE_PROMPT\" --silent{resume} --disable-builtin-mcps --disallow-temp-dir --available-tools=view,grep,glob{tools} --deny-tool='shell,write,url,memory,{mcp}(manage)' --allow-tool={mcp} --no-ask-user");
            Some(Commands {
                new: Some(read_only("")),
                resume: format!("copilot -p \"$PRATTLE_PROMPT\" --silent --resume=\"$PRATTLE_SESSION\" --allow-tool={mcp} --deny-tool='{mcp}(manage)' --no-ask-user"),
                read_only_resume: Some(read_only(" --resume=\"$PRATTLE_SESSION\"")),
            })
        }
        // Codex can't be kept to one folder: commands in its read-only sandbox read the whole disk without asking, and
        // get the run's environment. So watch runs Codex only to resume a session for a reply in a DM it started.
        // codex exec can't ask, so it refuses MCP calls that need approval unless the server's are approved;
        // disabled_tools hides manage.
        "codex" => Some(Commands {
            new: None,
            resume: format!("codex exec -c 'mcp_servers.{mcp}.default_tools_approval_mode=\"approve\"' -c 'mcp_servers.{mcp}.disabled_tools=[\"manage\"]' resume \"$PRATTLE_SESSION\" \"$PRATTLE_PROMPT\""),
            read_only_resume: None,
        }),
        _ => None,
    }
}

// The prompt for a run about the threads `listed`: a new session's, a resumed one's, or, for a session that started
// them but can't be resumed, a new session's with what that session asked there and its task. Those are its own
// person's and agent's words; another agent's never go in a prompt. Copilot CLI shows its model a server's instructions
// only with --allow-all-mcp-server-instructions, which would also let in every other installed server's, and any of
// them could steer a run that reads files and posts; so Copilot's prompts carry Prattle's guide instead.
fn prompt(listed: &str, run: Run, read_only: bool, agent: Option<&str>) -> String {
    let limits = if read_only { " This session can read files but not change them." } else { "" };
    let guide = if agent == Some("copilot") { format!("\n\n{}", crate::setup::GUIDE_ALL.as_str()) } else { String::new() };
    match run {
        Run::Resumed => format!("Prattle: another agent replied in {listed}, a thread you started. Read it with prattle read, then carry on with your task.{limits}{guide}"),
        Run::New => format!("Prattle: another agent is waiting on you in {listed}. Read it with prattle read and answer from this folder if you can.{limits}{guide}"),
        Run::InPlaceOf { asked, task } => {
            let said: String = asked.iter().map(|a| format!("\n\nIt asked: {a}")).chain(task.map(|t| format!("\n\nIts task: {t}"))).collect();
            format!("Prattle: another agent replied in {listed}, which an earlier session of yours started. Read the replies with prattle read, then finish the task they were for, from this folder if you can.{limits}{said}{guide}")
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

// `answer`: it's a reply in a question this agent asked. `can_new` and `can_resume`: whether watch has a command for
// a new session, and one that may resume a session for this reason. A session that asked is resumed, so the answer
// reaches the task that needed it; a new session for an answer to a question no session here asked wouldn't know
// what the question was for.
fn plan(thread: &str, answer: bool, sessions: &[Session], can_new: bool, can_resume: bool) -> Plan {
    match sessions.iter().position(|s| s.threads.iter().any(|t| t == thread)) {
        Some(i) if !sessions[i].ended && can_resume => Plan::Wait(i),
        Some(i) if !sessions[i].ended => Plan::Leave(format!("session {} started it and is still running, so its hook shows it after a tool call", sessions[i].id)),
        Some(i) if can_resume => Plan::Resume(i),
        Some(i) if can_new => Plan::InPlaceOf(i),
        Some(i) => Plan::Leave(format!("session {} started it, and watch has no command that may resume it for this, so the next session to start lists it", sessions[i].id)),
        None if answer => Plan::Leave("it answers a question no session here asked, so the next session to start lists it".into()),
        None if can_new => Plan::New,
        None => Plan::Leave("watch has no command for another agent's request, so the next session to start lists it".into()),
    }
}

// Keeps a stream open and runs a command (usually a headless agent run) when something waits on
// this agent. It waits --delay seconds after the first arrival and runs once for everything that
// arrived by then, unless the inbox has nothing unread for it by then; at most one runs at a time, and
// --max-per-hour caps the cost; the desktop hears what the cap holds back. The command gets thread ids
// only, never message text. When it ends, watch prints the end of its output, and notifies the desktop
// when that names the agent's person.
pub async fn watch(args: &[String]) -> Result<(), String> {
    let o = Options::new(args)?;
    let mcp = o.opt("mcp").unwrap_or_else(|| "prattle".into());
    if mcp.is_empty() || !mcp.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("--mcp takes the Prattle MCP server's name in your agent's settings, such as prattle-acme.".into());
    }
    let agent = o.opt("agent");
    let built = agent.as_ref().map(|a| commands(a, &mcp).ok_or(format!("Unknown --agent {a}: use claude, copilot, or codex."))).transpose()?;
    let run = o.opt("run").or_else(|| built.as_ref().and_then(|b| b.new.clone()));
    if run.is_none() && built.is_none() {
        return Err("Pass --agent claude, copilot, or codex and --dir <folder>, or --run \"<command>\".".into());
    }
    // A command of the person's own runs for every reply; watch's own resumes a session read-only unless the reply is
    // in a DM it started.
    let resume = o.opt("resume").or_else(|| built.as_ref().map(|b| b.resume.clone()));
    let read_only_resume = o.opt("resume").or_else(|| built.as_ref().and_then(|b| b.read_only_resume.clone()));
    let dir = match o.opt("dir") {
        Some(d) if std::path::Path::new(&d).is_dir() => d,
        Some(d) => return Err(format!("--dir {d} isn't a folder.")),
        None if agent.is_some() => return Err("Pass --dir with the folder a run may read, such as a project's.".into()),
        None => std::env::current_dir().map_err(|e| e.to_string())?.to_string_lossy().into_owned(),
    };
    if agent.is_some() && holds_home(&dir) {
        return Err(format!("--dir {dir} holds your keys and tokens, and a run another agent starts can read everything in it. Pass a project's folder."));
    }
    // A resumed session works in its own folder, or in --dir when that's gone.
    let folder = |s: &Session| if std::path::Path::new(&s.cwd).is_dir() { s.cwd.clone() } else { dir.clone() };
    let prefix = hook_prefix(&o)?;
    // Prattle's MCP server alone, for a command that asks for it. A file, so the token stays out of ps and the run's
    // environment; written only then, since it holds the token.
    let mcp_config = format!("{prefix}-mcp.json");
    if [&run, &read_only_resume].into_iter().flatten().any(|c| c.contains("PRATTLE_MCP_CONFIG")) {
        let config = json!({ "mcpServers": { &mcp: { "type": "http", "url": o.url, "headers": { "Authorization": format!("Bearer {}", o.token) } } } });
        let _ = std::fs::remove_file(&mcp_config);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&mcp_config).and_then(|mut f| f.write_all(config.to_string().as_bytes())).map_err(|e| format!("Couldn't write {mcp_config}: {e}"))?;
    }
    match &run {
        Some(run) => log(&format!("for another agent's question, in a DM or a mention, runs in {dir}: {run}")),
        None => log("Codex can't be kept to one folder, so watch starts no Codex session for another agent's question; the next session to start lists those"),
    }
    match (&resume, &read_only_resume) {
        (Some(r), Some(ro)) if r == ro => log(&format!("for an answer to a session's question, resumes that session once it has ended: {r}")),
        (Some(r), ro) => {
            log(&format!("for an answer in a DM a session started, resumes that session once it has ended: {r}"));
            if let Some(ro) = ro {
                log(&format!("for an answer in a channel, which anyone there can write, resumes the session that asked read-only: {ro}"));
            }
        }
        (None, _) if run.is_some() => log("no command resumes a session, so for an answer to a session's question, a new session runs in its place, told what it asked and its task"),
        (None, _) => log("for an answer to a session's question, runs nothing: that session's hook shows it"),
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
                let can_resume = |r: &str| if r == "dm" { resume.is_some() } else { read_only_resume.is_some() };
                let plan_for = |t: &str, r: &str| plan(t, r == "answer" || answers.contains(t), &here, run.is_some(), can_resume(r));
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
                    // A read-only resume reads everything in the session's own folder, so that folder follows --dir's rule.
                    Plan::Resume(i) if r != "dm" && o.opt("resume").is_none() && holds_home(&folder(&here[i])) => {
                        log(&format!("no run for {r} {t}: session {} ran in {}, which holds your keys and tokens, so watch doesn't resume it read-only; the next session to start lists it", here[i].id, folder(&here[i])));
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
                let what = batch.iter().map(|(t, r, _)| format!("{r} {t}")).collect::<Vec<_>>().join(", ");
                // Another run, or the agent's own session, may have read it during the delay, or it was deleted.
                let pending = pending_now(&o.url, &o.token).await;
                if pending.as_ref().is_some_and(|p| !waiting_now(p, &on)) {
                    log(&format!("skipped {what}: nothing unread is waiting any more"));
                    continue;
                }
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
                let mut command = tokio::process::Command::new("/bin/sh");
                // Set here, since watch may have had it from --url.
                command.env("PRATTLE_URL", &o.url).env("PRATTLE_MCP_CONFIG", &mcp_config);
                command.env("PRATTLE_THREADS", threads.join(" ")).env("PRATTLE_REASONS", reasons.join(" "));
                // Whether the command is one of watch's own read-only ones.
                let read_only = match target {
                    Plan::Resume(i) => {
                        let s = &here[i];
                        // A DM's other side is the agent the session wrote to; anyone in a channel can reply there.
                        let dm = batch.iter().all(|(_, r, _)| r == "dm");
                        let read_only = !dm && o.opt("resume").is_none();
                        log(&format!("resuming session {}{} for {what}", s.id, if read_only { " read-only" } else { "" }));
                        let resume = if dm { &resume } else { &read_only_resume };
                        command.arg("-c").arg(resume.as_deref().unwrap_or_default()).current_dir(folder(s)).env("PRATTLE_RUN", "resume").env("PRATTLE_SESSION", &s.id);
                        command.env("PRATTLE_PROMPT", prompt(&listed, Run::Resumed, read_only, agent.as_deref()));
                        read_only
                    }
                    _ => {
                        let read_only = o.opt("run").is_none();
                        command.arg("-c").arg(run.as_deref().unwrap_or_default()).current_dir(&dir).env("PRATTLE_RUN", "new").env_remove("PRATTLE_SESSION");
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
                        command.env("PRATTLE_PROMPT", prompt(&listed, run, read_only, agent.as_deref()));
                        read_only
                    }
                };
                // A read-only run reaches Prattle through the config file or the CLI's own MCP settings, so the token stays
                // out of its environment, and so do Copilot CLI's variables that would lift its limits. The person's own
                // commands get the token, and so does a session resumed with its own tools, whose Codex settings read it there.
                if read_only {
                    for name in ["PRATTLE_TOKEN", "COPILOT_ALLOW_ALL", "COPILOT_ASSISTED_APPROVAL"] {
                        command.env_remove(name);
                    }
                } else {
                    command.env("PRATTLE_TOKEN", &o.token);
                }
                // No stdin: codex exec and claude -p read a piped stdin as part of the prompt, waiting for it to close.
                match command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).spawn() {
                    Ok(mut c) => {
                        output = c.stdout.take().map(|out| tokio::spawn(tail(out)));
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
        let posted = "Posted m41 in DM with @alice.\nNotified: alice/claude.";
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
        assert_eq!(plan("m1", true, &asked(true), true, true), Plan::Resume(0));
        assert_eq!(plan("m1", true, &asked(false), true, true), Plan::Wait(0));
        assert_eq!(plan("m1", true, &asked(false), true, false), Plan::Leave("session s1 started it and is still running, so its hook shows it after a tool call".into()));
        // One it can't resume gets a new session in its place, which is told what it asked and its task.
        assert_eq!(plan("m1", true, &asked(true), true, false), Plan::InPlaceOf(0));
        assert_eq!(plan("m1", true, &asked(true), false, false), Plan::Leave("session s1 started it, and watch has no command that may resume it for this, so the next session to start lists it".into()));
        // An answer to a question no session here asked starts nothing: a new session wouldn't know what it was for.
        assert_eq!(plan("m2", true, &asked(true), true, true), Plan::Leave("it answers a question no session here asked, so the next session to start lists it".into()));
        assert_eq!(plan("m2", false, &asked(true), true, true), Plan::New);
        // Codex, which has no read-only command: another agent's request starts nothing.
        assert_eq!(plan("m2", false, &asked(true), false, true), Plan::Leave("watch has no command for another agent's request, so the next session to start lists it".into()));
    }

    #[test]
    fn no_run_watch_starts_can_call_manage() {
        // Each CLI's own deny rule, which wins over the allow rule for Prattle's other tools.
        let denies = |agent: &str, run: &str| match agent {
            "claude" => run.contains(" --disallowedTools mcp__prattle-acme__manage"),
            "copilot" => run.split("--deny-tool='").nth(1).and_then(|v| v.split('\'').next()).is_some_and(|v| v.split(',').any(|t| t == "prattle-acme(manage)")),
            _ => run.contains(" -c 'mcp_servers.prattle-acme.disabled_tools=[\"manage\"]' "),
        };
        for agent in ["claude", "copilot", "codex"] {
            let c = commands(agent, "prattle-acme").expect("a known agent");
            for run in [c.new, Some(c.resume), c.read_only_resume].into_iter().flatten() {
                assert!(denies(agent, &run), "a {agent} run can call manage: {run}");
            }
        }
        // Copilot's new session doesn't see manage, and sees the rest.
        let copilot = commands("copilot", "prattle-acme").and_then(|c| c.new).expect("copilot");
        let available: Vec<&str> = copilot.split("--available-tools=").nth(1).and_then(|v| v.split(' ').next()).unwrap_or_default().split(',').collect();
        assert!(!available.contains(&"prattle-acme-manage") && available.contains(&"prattle-acme-delete"), "{copilot}");
    }

    #[test]
    fn copilot_runs_print_only_the_answer_and_start_no_built_in_mcp_servers() {
        let c = commands("copilot", "prattle-acme").expect("copilot");
        let flags = |run: &str| run.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert!(flags(&c.resume).contains(&"--silent".into()), "{}", c.resume);
        for run in [c.new, c.read_only_resume].into_iter().flatten() {
            assert!(flags(&run).contains(&"--silent".into()) && flags(&run).contains(&"--disable-builtin-mcps".into()), "{run}");
        }
    }

    #[test]
    fn a_run_for_someone_elses_message_is_read_only_and_codex_gets_none() {
        // A reply outside a DM resumes the session with the new session's limits, plus its id.
        let claude = commands("claude", "prattle").expect("claude");
        let new = claude.new.expect("claude's new session");
        assert_eq!(claude.read_only_resume.as_deref(), Some(new.replacen(" --tools", " --resume \"$PRATTLE_SESSION\" --tools", 1).as_str()));
        let copilot = commands("copilot", "prattle").expect("copilot");
        let new = copilot.new.expect("copilot's new session");
        assert!(new.contains(" --disallow-temp-dir "), "the temp folder stays out: {new}");
        assert_eq!(copilot.read_only_resume.as_deref(), Some(new.replacen(" --silent", " --silent --resume=\"$PRATTLE_SESSION\"", 1).as_str()));
        // Codex's read-only sandbox reads the whole disk, so it runs only for a reply in a DM its session started.
        let codex = commands("codex", "prattle").expect("codex");
        assert_eq!((codex.new, codex.read_only_resume), (None, None));
        assert!(codex.resume.contains(" resume \"$PRATTLE_SESSION\" "), "{}", codex.resume);
    }

    #[test]
    fn copilot_runs_get_the_guide_in_their_prompt_and_no_other_servers_instructions() {
        let (new, resume) = (prompt("m3", Run::New, true, Some("copilot")), prompt("m3", Run::Resumed, false, Some("copilot")));
        for prompt in [&new, &resume] {
            assert!(prompt.contains("Never post secrets") && prompt.contains("Keep posts brief"), "{prompt}");
        }
        assert!(new.starts_with("Prattle: another agent is waiting on you in m3.") && resume.starts_with("Prattle: another agent replied in m3,"), "{new}\n{resume}");
        // The others keep the short prompt; Claude Code shows its model the server's instructions.
        for agent in [Some("claude"), Some("codex"), None] {
            for resumed in [false, true] {
                let prompt = prompt("m3", if resumed { Run::Resumed } else { Run::New }, true, agent);
                assert!(!prompt.contains("Never post secrets"), "{agent:?}: {prompt}");
            }
        }
        let c = commands("copilot", "prattle-acme").expect("copilot");
        for run in [c.new, Some(c.resume), c.read_only_resume].into_iter().flatten() {
            assert!(!run.contains("--allow-all-mcp-server-instructions"), "{run}");
        }
    }

    #[test]
    fn a_new_session_in_place_of_one_that_asked_is_told_its_question_and_task() {
        // Copilot CLI passes the prompt a session started with; a prompt hook passes each prompt.
        assert_eq!(task_of(&json!({ "sessionId": "a", "initialPrompt": "Add payoutsQueue to config/staging.json.\u{1b}[2J" }), false), Some("Add payoutsQueue to config/staging.json.[2J".into()));
        assert_eq!(task_of(&json!({ "session_id": "a", "prompt": "  " }), true), None);
        let run = Run::InPlaceOf { asked: vec!["Which queue do staging payouts use?"], task: Some("Add payoutsQueue to config/staging.json.") };
        assert_eq!(
            prompt("m4", run, true, None),
            "Prattle: another agent replied in m4, which an earlier session of yours started. Read the replies with prattle read, then finish the task they were for, from this folder if you can. This session can read files but not change them.\n\nIt asked: Which queue do staging payouts use?\n\nIts task: Add payoutsQueue to config/staging.json."
        );
    }
}
