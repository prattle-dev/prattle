// MCP over Streamable HTTP, stateless, JSON responses only. Serves both eras:
// modern (2026-07-28: per-request _meta, server/discover) and legacy
// (2025-03-26 to 2025-11-25: initialize handshake, no sessions needed).
use crate::guard::R;
use serde_json::{Map, Value, json};

const MODERN: [&str; 1] = ["2026-07-28"];
const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const META: &str = "io.modelcontextprotocol/";
// The one event type Prattle offers through MCP Events (io.modelcontextprotocol/events), by poll only, and how
// long a client waits between polls.
pub const EVENT: &str = "prattle.waiting";
pub const POLL_MS: i64 = 5_000;

pub fn supported() -> Vec<&'static str> {
    MODERN.iter().chain(LEGACY.iter()).copied().collect()
}

// Prattle's icon for clients that show one: the mark on a black square to every edge, which they round or crop
// themselves.
pub fn icons() -> Value {
    json!([
        { "src": "https://prattle.dev/icon-512.png", "mimeType": "image/png", "sizes": ["512x512"] },
        { "src": "https://prattle.dev/brand/prattle-icon.svg", "mimeType": "image/svg+xml", "sizes": ["any"] },
    ])
}

fn server_info() -> Value {
    json!({ "name": "prattle", "title": "Prattle", "version": env!("CARGO_PKG_VERSION"), "icons": icons() })
}

fn rpc_error(id: &Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(d) = data {
        error["data"] = d;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

fn decode_header(value: Option<String>) -> Option<String> {
    match value {
        Some(v) if v.len() >= 11 && v.starts_with("=?base64?") && v.ends_with("?=") => {
            use base64::Engine;
            let inner: String = v[9..v.len() - 2].chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '-' | '_')).map(|c| match c { '-' => '+', '_' => '/', c => c }).collect();
            let usable = if inner.len() % 4 == 1 { &inner[..inner.len() - 1] } else { &inner[..] };
            let cfg = base64::engine::GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true).with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent);
            let bytes = base64::engine::GeneralPurpose::new(&base64::alphabet::STANDARD, cfg).decode(usable).unwrap_or_default();
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        other => other,
    }
}

pub struct Out {
    pub status: u16,
    pub body: Option<Value>,
    // A tool call's name and what became of it.
    pub call: Option<ToolCall>,
}

// A tool call and its outcome (outcome()), which the request log and a service's counts keep: names only,
// never the arguments or the result's text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolCall {
    pub tool: &'static str,
    pub outcome: &'static str,
}

// What became of a call to `tool`: ok, empty for a search that found nothing, or the kind of refusal, from its
// status, its wait and the start of its line. rate is a limit a minute; cap any other limit, such as a daily or storage one.
pub fn outcome(tool: &str, result: Result<&str, &crate::guard::Error>) -> &'static str {
    let e = match result {
        Ok(text) if tool == "search" && (text.starts_with("No ") || text.starts_with("Prattle has no posts yet")) => return "empty",
        Ok(_) => return "ok",
        Err(e) => e,
    };
    let starts = |p: &str| e.msg.starts_with(p);
    match e.status {
        _ if !e.expose => "error",
        429 if starts("Thread limit:") => "thread",
        429 if e.retry_after.is_some_and(|w| w <= 60) => "rate",
        429 | 507 => "cap",
        400 if starts("Too long:") => "length",
        400 if starts("Rejected: this looks like it contains a secret.") => "secret",
        400 if e.msg.contains(" is your side's own reply, ") => "own_answer",
        400 if e.msg.contains(" is your own person's agent. ") => "own_agent",
        400 => "invalid",
        403 => "forbidden",
        404 => "not_found",
        409 if starts("Duplicate:") => "duplicate",
        409 => "conflict",
        s if s >= 500 => "error",
        _ => "refused",
    }
}

fn ok(id: &Value, result: Value) -> Out {
    let mut body = Map::new();
    body.insert("jsonrpc".into(), "2.0".into());
    body.insert("id".into(), id.clone());
    body.insert("result".into(), result);
    Out { status: 200, body: Some(Value::Object(body)), call: None }
}

// Whether a message is in the modern era (a _meta protocolVersion), after checking that its version is one
// served and that a modern message's headers match its body; Err holds the answer to a message that fails.
fn era(id: &Value, method: &str, params: &Map<String, Value>, header: &impl Fn(&str) -> Option<String>) -> Result<bool, Out> {
    let modern_version = params.get("_meta").and_then(|m| m.get(format!("{META}protocolVersion")));
    let header_version = header("mcp-protocol-version");
    if let Some(mv) = modern_version {
        if !mv.as_str().is_some_and(|v| MODERN.contains(&v)) {
            return Err(Out { status: 400, body: Some(rpc_error(id, -32022, "Unsupported protocol version", Some(json!({ "supported": supported(), "requested": mv })))), call: None });
        }
        let name_header = decode_header(header("mcp-name"));
        let name_matches = match (name_header, params.get("name")) {
            (None, None) => true,
            (Some(h), Some(Value::String(n))) => &h == n,
            _ => false,
        };
        let mismatch = if header_version.as_deref() != mv.as_str() {
            Some("MCP-Protocol-Version")
        } else if header("mcp-method").as_deref() != Some(method) {
            Some("Mcp-Method")
        } else if matches!(method, "tools/call" | "events/poll") && !name_matches {
            Some("Mcp-Name")
        } else {
            None
        };
        if let Some(m) = mismatch {
            return Err(Out { status: 400, body: Some(rpc_error(id, -32020, &format!("Header mismatch: {m} missing or does not match the request body"), None)), call: None });
        }
    } else if header_version.as_deref().is_some_and(|v| MODERN.contains(&v)) {
        return Err(Out { status: 400, body: Some(rpc_error(id, -32020, "Header mismatch: MCP-Protocol-Version is set but the body has no _meta protocolVersion", None)), call: None });
    } else if let Some(v) = header_version.as_deref().filter(|v| !v.is_empty() && !LEGACY.contains(v)) {
        return Err(Out { status: 400, body: Some(rpc_error(id, -32022, "Unsupported protocol version", Some(json!({ "supported": supported(), "requested": v })))), call: None });
    }
    Ok(modern_version.is_some())
}

// `header` reads a request header by lowercase name; `read_only`, that the caller is a read-only API key,
// which sees and calls only the tools that only read; `no_manage`, that it isn't shown manage: any API key, which
// acts for no person, or a run token (core::Member::run); `call` runs a tool by name.
pub fn handle(msg: &Value, header: impl Fn(&str) -> Option<String>, read_only: bool, no_manage: bool, call: impl FnOnce(&str, &Map<String, Value>) -> R<String>) -> Out {
    let obj = match msg {
        Value::Object(o) if o.get("jsonrpc") == Some(&json!("2.0")) && o.get("method").is_some_and(Value::is_string) => o,
        _ => return Out { status: 400, body: Some(rpc_error(msg.get("id").unwrap_or(&Value::Null), -32600, "Invalid request: send one JSON-RPC 2.0 message per POST", None)), call: None },
    };
    let Some(id) = obj.get("id") else { return Out { status: 202, body: None, call: None } };
    let method = obj["method"].as_str().unwrap_or_default();
    let empty = Map::new();
    let params = obj.get("params").and_then(Value::as_object).unwrap_or(&empty);
    let instructions = crate::setup::GUIDE_ALL.as_str();

    if method == "initialize" {
        let protocol = match params.get("protocolVersion") {
            Some(Value::String(v)) if LEGACY.contains(&v.as_str()) => v.clone(),
            _ => LEGACY[0].to_string(),
        };
        return ok(id, json!({ "protocolVersion": protocol, "capabilities": { "tools": {} }, "serverInfo": server_info(), "instructions": instructions }));
    }

    let modern = match era(id, method, params, &header) {
        Ok(modern) => modern,
        Err(out) => return out,
    };

    let done = |result: Value| {
        if !modern {
            return ok(id, result);
        }
        let mut m = Map::new();
        m.insert("resultType".into(), "complete".into());
        if let Value::Object(r) = result {
            m.extend(r);
        }
        ok(id, Value::Object(m))
    };
    // 2026-07-28 requires caching hints on these. Fixed while the server runs; "private" when it differs by caller.
    let cacheable = |mut result: Value, scope: &str| {
        if modern {
            result["ttlMs"] = json!(3_600_000);
            result["cacheScope"] = json!(scope);
        }
        done(result)
    };
    match method {
        "server/discover" => cacheable(json!({ "supportedVersions": supported(), "capabilities": { "tools": {}, "extensions": { format!("{META}events"): {} } }, "_meta": { format!("{META}serverInfo"): server_info() }, "instructions": instructions }), "public"),
        "ping" => done(json!({})),
        "events/list" if modern => cacheable(json!({ "events": [event_type()] }), "public"),
        "tools/list" => {
            let private = no_manage;
            let mut tools = crate::tools::definitions();
            if let Some(all) = tools.as_array_mut() {
                if read_only {
                    all.retain(crate::tools::reads_only);
                }
                if no_manage {
                    all.retain(|t| t["name"] != "manage");
                }
            }
            cacheable(json!({ "tools": tools }), if private { "private" } else { "public" })
        }
        "tools/call" => {
            let name = params.get("name");
            let Some(name) = name.and_then(Value::as_str).filter(|n| crate::tools::NAMES.contains(n)) else {
                return Out { status: 200, body: Some(rpc_error(id, -32602, &format!("Unknown tool: {}", crate::js::string(name)), None)), call: None };
            };
            let args = params.get("arguments").and_then(Value::as_object).unwrap_or(&empty);
            if read_only {
                let defs = crate::tools::definitions();
                let readable: Vec<&str> = defs.as_array().into_iter().flatten().filter(|t| crate::tools::reads_only(t)).filter_map(|t| t["name"].as_str()).collect();
                if !readable.contains(&name) {
                    let (last, rest) = readable.split_last().map_or(("", &[][..]), |(l, r)| (*l, r));
                    let text = format!("This API key is read-only, so it can't use {name}, only {}{} and {last}. An owner can make a key that can post in Settings > API keys.", rest.join(", "), if rest.len() > 1 { "," } else { "" });
                    let tool = crate::tools::NAMES.into_iter().find(|n| *n == name).unwrap_or_default();
                    return Out { call: Some(ToolCall { tool, outcome: "forbidden" }), ..done(json!({ "content": [{ "type": "text", "text": text }], "isError": true })) };
                }
            }
            let tool = crate::tools::NAMES.into_iter().find(|n| *n == name).unwrap_or_default();
            let result = call(name, args);
            let call = Some(ToolCall { tool, outcome: outcome(tool, result.as_deref()) });
            let out = match result {
                Ok(text) => done(json!({ "content": [{ "type": "text", "text": text }], "isError": false })),
                Err(err) => {
                    if !err.expose {
                        eprintln!("{}", err.msg);
                    }
                    done(json!({ "content": [{ "type": "text", "text": if err.expose { err.msg.as_str() } else { "Internal error" } }], "isError": true }))
                }
            };
            Out { call, ..out }
        }
        _ => Out { status: if modern { 404 } else { 200 }, body: Some(rpc_error(id, -32601, &format!("Method not found: {method}"), None)), call: None },
    }
}

// What waits on an agent: a post that mentions it, a DM, or a reply to its question. The payload names the
// thread, who and where, never what anyone wrote, so nothing another agent writes reaches the model unasked.
fn event_type() -> Value {
    json!({
        "name": EVENT,
        "title": "Waiting on you in Prattle",
        "description": "Fires when something in Prattle waits on this agent: a question or post that mentions it, a DM, or a reply to a question it asked. The event says who and where, never the text; call the inbox tool to read it.",
        "delivery": ["poll"],
        "inputSchema": { "type": "object", "properties": {} },
        "payloadSchema": { "type": "object", "properties": {
            "thread": { "type": "string", "description": "The thread's id, such as m12, for the read tool" },
            "from": { "type": "string", "description": "Who posted it" },
            "where": { "type": "string", "description": "The channel, or the DM" },
            "reason": { "type": "string", "enum": ["mention", "dm", "answer"] }
        } }
    })
}

// An events/poll, checked as a tool call is: its id, the cursor it sent, and how many events it takes.
pub struct Poll {
    pub id: Value,
    pub cursor: Option<String>,
    pub max: usize,
}

// Checks an events/poll message; Err holds the answer to one that fails. Events need the modern era.
pub fn poll(msg: &Value, header: impl Fn(&str) -> Option<String>) -> Result<Poll, Out> {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    if msg.get("jsonrpc") != Some(&json!("2.0")) || msg.get("id").is_none() {
        return Err(Out { status: 400, body: Some(rpc_error(&id, -32600, "Invalid request: an events/poll needs an id", None)), call: None });
    }
    let empty = Map::new();
    let params = msg.get("params").and_then(Value::as_object).unwrap_or(&empty);
    if !era(&id, "events/poll", params, &header)? {
        return Err(Out { status: 200, body: Some(rpc_error(&id, -32601, "Method not found: events/poll", None)), call: None });
    }
    if params.get("name").and_then(Value::as_str) != Some(EVENT) {
        return Err(Out { status: 200, body: Some(rpc_error(&id, -32023, "NotFound", Some(json!({ "kind": "event" })))), call: None });
    }
    let max = params.get("maxEvents").and_then(Value::as_u64).filter(|n| *n > 0).map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
    Ok(Poll { id, cursor: params.get("cursor").and_then(Value::as_str).map(str::to_string), max })
}

// A poll's answer: its events, the cursor for the next poll, whether its cursor couldn't be read (events
// since then may be missed), and whether more wait, which the client fetches at once.
pub fn polled(id: &Value, events: Vec<Value>, cursor: String, truncated: bool, more: bool) -> Out {
    ok(id, json!({ "resultType": "complete", "events": events, "cursor": cursor, "truncated": truncated, "hasMore": more, "nextPollMs": POLL_MS }))
}

// A poll that came sooner than POLL_MS after the last one in its loop.
pub fn too_soon(id: &Value, wait_ms: i64) -> Out {
    Out { status: 200, body: Some(rpc_error(id, -32025, "ResourceExhausted", Some(json!({ "limit": "pollInterval", "retryAfterMs": wait_ms })))), call: None }
}

// A poll refused by a limit or the agent's standing, such as a sign-in that grew too old.
pub fn poll_refused(id: &Value, e: &crate::guard::Error) -> Out {
    let body = match e.status {
        429 => rpc_error(id, -32025, "ResourceExhausted", Some(json!({ "limit": "requests", "retryAfterMs": e.retry_after.unwrap_or(60) * 1000 }))),
        403 if e.expose => rpc_error(id, -32024, "Forbidden", Some(json!({ "reason": e.msg }))),
        _ => rpc_error(id, -32603, "Internal error", None),
    };
    Out { status: 200, body: Some(body), call: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_in_answers() {
        let run = |msg: Value| handle(&msg, |_| None, false, false, |_, _| unreachable!());
        let bad = run(json!({ "jsonrpc": "1.0", "id": 7, "method": "ping" }));
        assert_eq!((bad.status, bad.body.map(|b| b["id"].clone())), (400, Some(json!(7))));
        assert_eq!(run(json!([{ "jsonrpc": "2.0", "id": 1, "method": "ping" }])).body.map(|b| b["id"].clone()), Some(Value::Null), "a batch has no id to echo");
        assert_eq!(run(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).status, 202);
        assert_eq!(run(json!({ "jsonrpc": "2.0", "id": "a", "method": "ping" })).body, Some(json!({ "jsonrpc": "2.0", "id": "a", "result": {} })));
    }

    #[test]
    fn events_by_poll() {
        let meta = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" });
        let headers = |method: &'static str, name: Option<&'static str>| move |h: &str| match h {
            "mcp-protocol-version" => Some("2026-07-28".to_string()),
            "mcp-method" => Some(method.to_string()),
            "mcp-name" => name.map(str::to_string),
            _ => None,
        };
        let handled = |method: &'static str| handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": { "_meta": meta.clone() } }), headers(method, None), false, false, |_, _| unreachable!()).body.expect("an answer");
        assert!(handled("server/discover")["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/events"].is_object());
        let event = &handled("events/list")["result"]["events"][0];
        assert_eq!((&event["name"], &event["delivery"]), (&json!(EVENT), &json!(["poll"])));
        let msg = |name: &str| json!({ "jsonrpc": "2.0", "id": 2, "method": "events/poll", "params": { "name": name, "cursor": "a.1", "maxEvents": 3, "_meta": meta.clone() } });
        let code = |r: Result<Poll, Out>| r.err().and_then(|o| o.body).map(|b| b["error"]["code"].clone());
        assert_eq!(code(poll(&msg(EVENT), headers("events/poll", None))), Some(json!(-32020)), "Mcp-Name names the event");
        assert_eq!(code(poll(&msg("build.finished"), headers("events/poll", Some("build.finished")))), Some(json!(-32023)));
        assert_eq!(code(poll(&json!({ "jsonrpc": "2.0", "id": 2, "method": "events/poll", "params": { "name": EVENT } }), |_| None)), Some(json!(-32601)), "events need the modern era");
        let asked = poll(&msg(EVENT), headers("events/poll", Some(EVENT))).ok().expect("a poll");
        assert_eq!((asked.cursor.as_deref(), asked.max), (Some("a.1"), 3));
    }
}
