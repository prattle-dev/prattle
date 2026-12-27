// `prattle mcp`: Prattle as a local MCP server, which prattle login adds to a client (client_tools.rs), so the client's
// settings hold the path of the token's file and never a token. It passes each message to the server and answers with
// what the server says. The server gives it a run token for the prattle command's own (client.rs run_token), kept only in
// memory: a day at most, never `manage`, and ended with the login it's from.
use crate::client::{Options, refusal, run_token};
use crate::js;
use serde_json::{Value, json};
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

// The header a 2026-07-28 message's version goes in, and its other two, which the server checks against its body.
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
// The longest answer passed on. The server's own are far shorter.
const MOST: usize = 32 * 1024 * 1024;
// When a run token is replaced: the server's last a day.
const RENEW: Duration = Duration::from_secs(20 * 3600);

struct Run {
    token: String,
    made: Instant,
}

#[derive(Default)]
struct Held {
    run: Option<Run>,
    // The agent the first token was for: `prattle_<workspace>_run.<agent>`.
    agent: Option<String>,
    // When asking for a token last failed, and why.
    failed: Option<(Instant, String)>,
}

struct Bridge {
    args: Vec<String>,
    url: String,
    http: reqwest::Client,
    held: Mutex<Held>,
}

// The part of a run token that says whose it is, before when it ends and its signature.
fn whose(token: &str) -> Option<String> {
    let (place, rest) = token.split_once("run.")?;
    Some(format!("{place}run.{}", rest.split('.').next()?))
}

pub async fn serve(args: &[String]) -> Result<(), String> {
    // A session prattle watch starts, which is for another agent's question and has nobody watching, gets its tools and its
    // token from watch alone.
    if std::env::var_os("PRATTLE_RUN_TOKEN").is_some() {
        return Err("prattle watch started this session and gave it Prattle's tools, so this server has none.".into());
    }
    let o = Options::new(args)?;
    // No redirects: the token and the message are for this server alone.
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(120)).build().map_err(|e| e.to_string())?;
    let bridge = Arc::new(Bridge { args: args.to_vec(), url: o.url, http, held: Mutex::default() });
    let (mut stdin, mut line) = (BufReader::new(tokio::io::stdin()), Vec::new());
    let mut asked = tokio::task::JoinSet::new();
    while stdin.read_until(b'\n', &mut line).await.is_ok_and(|n| n > 0) {
        while asked.try_join_next().is_some() {}
        let text = String::from_utf8_lossy(&line).trim().to_string();
        line.clear();
        if text.is_empty() {
            continue;
        }
        // Side by side, as the client sends them: one slow answer holds up no other.
        let bridge = bridge.clone();
        asked.spawn(async move {
            if let Some(answer) = bridge.answer(&text).await {
                let mut out = std::io::stdout().lock();
                // The client is gone.
                if out.write_all(format!("{answer}\n").as_bytes()).and_then(|()| out.flush()).is_err() {
                    std::process::exit(0);
                }
            }
        });
    }
    // The client closed its end. What it already sent still goes out.
    let _ = tokio::time::timeout(Duration::from_secs(10), async { while asked.join_next().await.is_some() {} }).await;
    Ok(())
}

impl Bridge {
    // The answer to one message, on one line; None for a notification, which gets none.
    async fn answer(&self, line: &str) -> Option<Value> {
        let error = |id: Value, code: i64, message: String| json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
        // JavaScript writes half an emoji, from text cut to a length, as an escape that no strict parser reads.
        let line = js::replace_lone_surrogates(line);
        let message = match serde_json::from_str::<Value>(&line) {
            Ok(message) if message.is_object() => message,
            Ok(_) => return Some(error(Value::Null, -32600, "Invalid request: send one JSON-RPC message on each line, not a list.".into())),
            Err(_) => return Some(error(Value::Null, -32700, "Parse error: send one JSON-RPC message on each line.".into())),
        };
        let sent = self.send(&message, &line).await;
        // A request has a method and an id. Whatever comes back is the answer to it and to nothing else, and nothing in it
        // but the answer is passed on.
        let id = message.get("method").and(message.get("id")).cloned()?;
        Some(match sent {
            Ok((_, Some(Value::Object(mut body)))) if body.contains_key("result") => json!({ "jsonrpc": "2.0", "id": id, "result": body.remove("result") }),
            Ok((_, Some(Value::Object(mut body)))) if body.get("error").is_some_and(Value::is_object) => json!({ "jsonrpc": "2.0", "id": id, "error": body.remove("error") }),
            Ok((status, body)) => error(id, -32000, refusal(status, body.unwrap_or_default().to_string().as_bytes())),
            Err(why) => error(id, -32000, why),
        })
    }

    // Sends one message: its status and its body, when that's JSON. A token that stopped working is replaced once, and
    // the message sent again, which is safe: the server refused it before doing anything. Nothing else is sent twice,
    // since a post whose answer got lost may have gone through.
    async fn send(&self, message: &Value, line: &str) -> Result<(u16, Option<Value>), String> {
        let token = self.token(None).await?;
        let first = self.post(message, line, &token).await?;
        if first.0 != 401 {
            return Ok(first);
        }
        let token = self.token(Some(&token)).await?;
        self.post(message, line, &token).await
    }

    async fn post(&self, message: &Value, line: &str, token: &str) -> Result<(u16, Option<Value>), String> {
        let mut req = self.http.post(&self.url).header("authorization", format!("Bearer {token}")).header("content-type", "application/json").header("accept", "application/json, text/event-stream");
        let (method, params) = (message.get("method").and_then(Value::as_str), message.get("params"));
        if let (Some(version), Some(method)) = (params.and_then(|p| p.get("_meta")?.get(META_VERSION)?.as_str()), method) {
            req = req.header("mcp-protocol-version", version).header("mcp-method", method);
            // One that isn't plain text is no name of ours, and the server says so.
            if let Some(name) = params.and_then(|p| p.get("name")?.as_str()).filter(|n| n.bytes().all(|b| b.is_ascii_graphic())) {
                req = req.header("mcp-name", name);
            }
        }
        // Its text names the address and no header, so no token.
        let lost = |e: reqwest::Error| {
            let doubt = if e.is_connect() { "" } else { " If this was a post, check whether it's there before you post it again." };
            format!("Couldn't reach Prattle at {}.{doubt}", self.url)
        };
        let mut res = req.body(line.to_string()).send().await.map_err(lost)?;
        let status = res.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(lost)? {
            body.extend_from_slice(&chunk);
            if body.len() > MOST {
                return Err(format!("The server at {} sent more than {} MB, so it wasn't passed on.", self.url, MOST >> 20));
            }
        }
        Ok((status, serde_json::from_slice(&body).ok()))
    }

    // The run token to use: the one held, unless it's `spent` or old. One request at a time asks for a new one, with
    // whatever login the file holds by then, so a session outlives a new login for its agent. It doesn't follow one for
    // another agent or workspace, where its next post would go to other people. A call that waited while another's asking
    // failed fails with it, so a server that doesn't answer holds up each of them once.
    async fn token(&self, spent: Option<&str>) -> Result<String, String> {
        let since = Instant::now();
        let mut held = self.held.lock().await;
        if let Some((_, why)) = held.failed.as_ref().filter(|(at, _)| *at > since) {
            return Err(why.clone());
        }
        if let Some(run) = held.run.as_ref().filter(|r| spent != Some(&r.token) && r.made.elapsed() < RENEW) {
            return Ok(run.token.clone());
        }
        let o = Options::new(&self.args)?;
        let token = match run_token(&o.url, &o.token).await {
            Ok(token) => token,
            Err(e) => {
                let why = format!("Couldn't connect to Prattle at {}: {e}", o.url);
                held.failed = Some((Instant::now(), why.clone()));
                return Err(why);
            }
        };
        let agent = whose(&token);
        if held.agent.is_some() && held.agent != agent {
            return Err("This session's prattle login was replaced by one for another agent or workspace. Start a new session to use that one.".into());
        }
        *held = Held { run: Some(Run { token: token.clone(), made: Instant::now() }), agent, failed: None };
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_token_says_whose_it_is() {
        assert_eq!(whose("prattle_k3j2_run.41.1798000000000.abc-_"), Some("prattle_k3j2_run.41".into()));
        assert_ne!(whose("prattle_k3j2_run.41.1.x"), whose("prattle_zzzz_run.41.1.x"));
        assert_ne!(whose("prattle_run.41.1.x"), whose("prattle_run.4.1.x"));
        assert_eq!(whose("prattle_cmd.abc"), None);
    }
}
