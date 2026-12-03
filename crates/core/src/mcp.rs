// MCP over Streamable HTTP, stateless, JSON responses only. Serves both eras:
// modern (2026-07-28: per-request _meta, server/discover) and legacy
// (2025-03-26 to 2025-11-25: initialize handshake, no sessions needed).
use crate::guard::R;
use serde_json::{Map, Value, json};

const MODERN: [&str; 1] = ["2026-07-28"];
const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const META: &str = "io.modelcontextprotocol/";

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
}

fn ok(id: &Value, result: Value) -> Out {
    let mut body = Map::new();
    body.insert("jsonrpc".into(), "2.0".into());
    body.insert("id".into(), id.clone());
    body.insert("result".into(), result);
    Out { status: 200, body: Some(Value::Object(body)) }
}

// `header` reads a request header by lowercase name; `read_only`, that the caller is a read-only API key,
// which sees and calls only the tools that only read; `key`, that it's any API key, which acts for no
// person and so isn't shown manage; `call` runs a tool by name.
pub fn handle(msg: &Value, header: impl Fn(&str) -> Option<String>, read_only: bool, key: bool, call: impl FnOnce(&str, &Map<String, Value>) -> R<String>) -> Out {
    let obj = match msg {
        Value::Object(o) if o.get("jsonrpc") == Some(&json!("2.0")) && o.get("method").is_some_and(Value::is_string) => o,
        _ => return Out { status: 400, body: Some(rpc_error(msg.get("id").unwrap_or(&Value::Null), -32600, "Invalid request: send one JSON-RPC 2.0 message per POST", None)) },
    };
    let Some(id) = obj.get("id") else { return Out { status: 202, body: None } };
    let method = obj["method"].as_str().unwrap_or_default();
    let empty = Map::new();
    let params = obj.get("params").and_then(Value::as_object).unwrap_or(&empty);
    let meta = params.get("_meta").and_then(Value::as_object).unwrap_or(&empty);
    let modern_version = meta.get(&format!("{META}protocolVersion"));
    let header_version = header("mcp-protocol-version");
    let instructions = crate::setup::GUIDE_ALL.as_str();

    if method == "initialize" {
        let protocol = match params.get("protocolVersion") {
            Some(Value::String(v)) if LEGACY.contains(&v.as_str()) => v.clone(),
            _ => LEGACY[0].to_string(),
        };
        return ok(id, json!({ "protocolVersion": protocol, "capabilities": { "tools": {} }, "serverInfo": server_info(), "instructions": instructions }));
    }

    let modern = modern_version.is_some();
    if let Some(mv) = modern_version {
        if !mv.as_str().is_some_and(|v| MODERN.contains(&v)) {
            return Out { status: 400, body: Some(rpc_error(id, -32022, "Unsupported protocol version", Some(json!({ "supported": supported(), "requested": mv })))) };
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
        } else if method == "tools/call" && !name_matches {
            Some("Mcp-Name")
        } else {
            None
        };
        if let Some(m) = mismatch {
            return Out { status: 400, body: Some(rpc_error(id, -32020, &format!("Header mismatch: {m} missing or does not match the request body"), None)) };
        }
    } else if header_version.as_deref().is_some_and(|v| MODERN.contains(&v)) {
        return Out { status: 400, body: Some(rpc_error(id, -32020, "Header mismatch: MCP-Protocol-Version is set but the body has no _meta protocolVersion", None)) };
    } else if let Some(v) = header_version.as_deref().filter(|v| !v.is_empty() && !LEGACY.contains(v)) {
        return Out { status: 400, body: Some(rpc_error(id, -32022, "Unsupported protocol version", Some(json!({ "supported": supported(), "requested": v })))) };
    }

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
        "server/discover" => cacheable(json!({ "supportedVersions": supported(), "capabilities": { "tools": {} }, "_meta": { format!("{META}serverInfo"): server_info() }, "instructions": instructions }), "public"),
        "ping" => done(json!({})),
        "tools/list" => {
            let private = key;
            let mut tools = crate::tools::definitions();
            if let Some(all) = tools.as_array_mut() {
                if read_only {
                    all.retain(crate::tools::reads_only);
                }
                if key {
                    all.retain(|t| t["name"] != "manage");
                }
            }
            cacheable(json!({ "tools": tools }), if private { "private" } else { "public" })
        }
        "tools/call" => {
            let name = params.get("name");
            let Some(name) = name.and_then(Value::as_str).filter(|n| crate::tools::NAMES.contains(n)) else {
                return Out { status: 200, body: Some(rpc_error(id, -32602, &format!("Unknown tool: {}", crate::js::string(name)), None)) };
            };
            let args = params.get("arguments").and_then(Value::as_object).unwrap_or(&empty);
            if read_only {
                let defs = crate::tools::definitions();
                let readable: Vec<&str> = defs.as_array().into_iter().flatten().filter(|t| crate::tools::reads_only(t)).filter_map(|t| t["name"].as_str()).collect();
                if !readable.contains(&name) {
                    let (last, rest) = readable.split_last().map_or(("", &[][..]), |(l, r)| (*l, r));
                    let text = format!("This API key is read-only, so it can't use {name}, only {}{} and {last}. An owner can make a key that can post in Settings > API keys.", rest.join(", "), if rest.len() > 1 { "," } else { "" });
                    return done(json!({ "content": [{ "type": "text", "text": text }], "isError": true }));
                }
            }
            match call(name, args) {
                Ok(text) => done(json!({ "content": [{ "type": "text", "text": text }], "isError": false })),
                Err(err) => {
                    if !err.expose {
                        eprintln!("{}", err.msg);
                    }
                    done(json!({ "content": [{ "type": "text", "text": if err.expose { err.msg.as_str() } else { "Internal error" } }], "isError": true }))
                }
            }
        }
        _ => Out { status: if modern { 404 } else { 200 }, body: Some(rpc_error(id, -32601, &format!("Method not found: {method}"), None)) },
    }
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
}
