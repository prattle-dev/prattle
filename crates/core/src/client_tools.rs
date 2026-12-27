// What prattle login sets up in a client beside the hook: Prattle's tools, as a local MCP server that runs `prattle mcp`
// (client_mcp.rs) with the path of the token's file, and Prattle's lines in the person's own instructions file. The
// server is added and removed by the client's own command, since only the client knows how its file may be edited while it
// runs.
use crate::client_settings::{Client, words};
use crate::login::address;
use crate::{js, setup};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

// A server in the person's settings: its name, its address or the command it runs, and its environment and
// headers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    pub name: String,
    pub url: String,
    pub command: Vec<String>,
    pub more: Vec<String>,
}

pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn folder(env: Env, var: &str, default: &str) -> String {
    env(var).unwrap_or_else(|| format!("{}{default}", env("HOME").unwrap_or_default().trim_end_matches('/')))
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

pub fn json_at(path: &str) -> Value {
    serde_json::from_str(&read(path)).unwrap_or_default()
}

// The servers under "mcpServers" in a client's JSON.
pub fn listed(v: &Value) -> Vec<Listed> {
    listed_at(v, "mcpServers")
}

fn listed_at(v: &Value, key: &str) -> Vec<Listed> {
    let command = |s: &Value| s.get("command").and_then(Value::as_str).into_iter().chain(s.get("args").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)).map(String::from).collect();
    let more = |s: &Value| ["env", "headers", "http_headers", "env_http_headers"].iter().filter_map(|k| s.get(k)?.as_object()).flatten().flat_map(|(k, v)| [Some(k.as_str()), v.as_str()]).chain([s.get("bearer_token_env_var").and_then(Value::as_str)]).chain(s.get("env_vars").and_then(Value::as_array).into_iter().flatten().map(Value::as_str)).flatten().map(String::from).collect();
    v.get(key).and_then(Value::as_object).into_iter().flatten().map(|(name, s)| Listed { name: name.clone(), url: js::string_or_empty(s.get("url")), command: command(s), more: more(s) }).collect()
}

// Claude Code's ~/.claude.json, which holds the person's own servers and each folder's.
pub fn claude_json(env: Env) -> Value {
    json_at(&format!("{}/.claude.json", folder(env, "CLAUDE_CONFIG_DIR", "")))
}

// The servers in the person's own settings for `client`, which every folder gets. CLAUDE_CONFIG_DIR, COPILOT_HOME and
// CODEX_HOME move those files, as they do for the clients; `env` reads them and HOME.
pub fn own_servers(client: Client, env: Env) -> Vec<Listed> {
    match client {
        Client::Claude => listed(&claude_json(env)),
        Client::Copilot => listed(&json_at(&format!("{}/mcp-config.json", folder(env, "COPILOT_HOME", "/.copilot")))),
        // Codex's overrides split a table's name at each dot, so a server's name has none.
        Client::Codex => codex_config(env).map(|v| listed_at(&v, "mcp_servers")).unwrap_or_default().into_iter().filter(|s| !s.name.contains('.')).collect(),
    }
}

// Codex's config.toml as JSON; Err when it isn't TOML.
fn codex_config(env: Env) -> Result<Value, String> {
    let path = format!("{}/config.toml", folder(env, "CODEX_HOME", "/.codex"));
    toml::from_str(&read(&path)).map_err(|e| format!("{path} isn't TOML ({})", crate::client::printable(e.message())))
}

// Why watch can't turn off every Prattle server a Codex run would load, if it can't: Codex's overrides split a table's
// name at each dot.
pub fn codex_hides(url: &str, env: Env) -> Option<String> {
    let config = match codex_config(env) {
        Ok(config) => config,
        Err(why) => return Some(format!("{why}, so prattle can't tell which Prattle servers it has.")),
    };
    if let Some(place) = plugin_places(Client::Codex, env).iter().find(|m| m.contains('.')) {
        return Some(format!("Codex has the Prattle plugin from the marketplace {}, which can't be turned off for a run while that name has a dot. Take the plugin out.", crate::client::printable(place)));
    }
    let dotted = listed_at(&config, "mcp_servers").into_iter().find(|s| s.name.contains('.') && may_be_prattle(s, &known(url, env)))?;
    Some(format!("Codex's config.toml has the Prattle server {}, which can't be turned off for a run while its name has a dot. Rename it.", crate::client::printable(&dotted.name)))
}

// The marketplaces the Prattle plugin is installed from, which Codex and Copilot CLI have a folder for, each with a folder
// for each of its plugins: plugins/cache/<marketplace>/prattle, and installed-plugins/<marketplace>/prattle.
pub fn plugin_places(client: Client, env: Env) -> Vec<String> {
    let folder = match client {
        Client::Claude => return Vec::new(),
        Client::Copilot => format!("{}/installed-plugins", folder(env, "COPILOT_HOME", "/.copilot")),
        Client::Codex => format!("{}/plugins/cache", folder(env, "CODEX_HOME", "/.codex")),
    };
    let mut places: Vec<String> = std::fs::read_dir(folder).into_iter().flatten().flatten().filter(|e| e.path().join("prattle").is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    places.sort();
    places
}

// The --token-file and --url of a server that runs `prattle mcp`, in whatever wraps it (env, sh -c); None for any other.
// First by its arguments as they are, since a path can have a space.
pub fn runs_prattle(s: &Listed) -> Option<(String, String)> {
    let split = || s.command.iter().flat_map(|w| if w.contains(char::is_whitespace) && w.contains("prattle") { words(w) } else { vec![w.clone()] }).collect::<Vec<_>>();
    prattle_mcp(&s.command).or_else(|| prattle_mcp(&split()))
}

fn prattle_mcp(words: &[String]) -> Option<(String, String)> {
    let at = words.iter().position(|w| w == "mcp")?;
    if !words.get(at.checked_sub(1)?)?.rsplit('/').next()?.starts_with("prattle") {
        return None;
    }
    let opt = |name: &str| words.iter().position(|w| w == name).and_then(|i| words.get(i + 1)).cloned().unwrap_or_default();
    Some((opt("--token-file"), opt("--url")))
}

// The Prattle servers this computer knows: `url`, and those the logins here are to.
pub fn known(url: &str, env: Env) -> Vec<String> {
    let files = std::fs::read_dir(format!("{}/.config/prattle", env("HOME").unwrap_or_default().trim_end_matches('/'))).into_iter().flatten().flatten().map(|e| e.path());
    let there = files.filter(|p| p.extension().is_some_and(|x| x == "token")).filter_map(|p| Some(address(read(&p.to_string_lossy()).trim().lines().nth(1)?.trim())));
    std::iter::once(url.to_string()).chain(there).collect()
}

// Whether a server could be Prattle's, for a run that must reach Prattle only with its own token: by its name, its address,
// or anything in what it runs, its environment or its headers that's an address of Prattle's (`known`), a program of ours,
// or a token of ours, its file, or a variable named for it. That finds a bridge such as `npx mcp-remote https://eu.prattle.dev` too. Being wrong
// costs the run one server.
pub fn may_be_prattle(s: &Listed, known: &[String]) -> bool {
    let at = |w: &str| known.iter().any(|url| is_prattle(w, url));
    let said = |w: &str| at(w) || ["/.config/prattle/", "prattle_"].iter().any(|p| w.to_ascii_lowercase().contains(p)) || w.rsplit('/').next().unwrap_or_default().to_ascii_lowercase().starts_with("prattle");
    let inside = |w: &String| said(w) || w.contains(char::is_whitespace) && words(w).iter().any(|w| said(w));
    s.name.to_ascii_lowercase().starts_with("prattle") || at(&s.url) || s.command.iter().chain(&s.more).any(inside)
}

// What the client's settings need for this login to have Prattle's tools.
#[derive(Debug, PartialEq)]
pub enum Tools {
    // They have it, under this name.
    There(String),
    // They have a Prattle server this login didn't add, which may be for this workspace or another.
    Other(String),
    // A server to add under this name; `first`, after taking out this login's old one, for another address.
    Add { name: String, first: bool },
}

pub fn plan(client: Client, agent: &str, url: &str, token: &str, env: Env) -> Tools {
    let servers = own_servers(client, env);
    if let Some((s, (_, to))) = servers.iter().find_map(|s| Some((s, runs_prattle(s).filter(|(file, _)| file == token)?))) {
        return if address(&to) == url { Tools::There(s.name.clone()) } else { Tools::Add { name: s.name.clone(), first: true } };
    }
    if let Some(s) = servers.iter().find(|s| is_prattle(&s.url, url)) {
        return Tools::Other(s.name.clone());
    }
    let plugin = match client {
        Client::Claude => read(&format!("{}/plugins/installed_plugins.json", folder(env, "CLAUDE_CONFIG_DIR", "/.claude"))).contains("\"prattle@"),
        _ => !plugin_places(client, env).is_empty(),
    };
    if plugin {
        return Tools::Other("its Prattle plugin".into());
    }
    let names = ["prattle".to_string(), format!("prattle-{agent}")].into_iter().chain((2..).map(|n| format!("prattle-{agent}-{n}")));
    let name = names.into_iter().find(|n| !servers.iter().any(|s| s.name == *n)).unwrap_or_default();
    Tools::Add { name, first: false }
}

// Whether an MCP server at `address` is Prattle: at the origin of `url`, the server the login is to, or at prattle.dev.
// A scheme's default port doesn't count.
pub fn is_prattle(address: &str, url: &str) -> bool {
    let origin = |u: &str| {
        let u = u.trim().to_ascii_lowercase();
        let (scheme, rest) = u.split_once("://")?;
        let host = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
        let host = host.strip_suffix(if scheme == "https" { ":443" } else { ":80" }).unwrap_or(host).to_string();
        Some((scheme.to_string(), host))
    };
    origin(address).is_some_and(|(scheme, host)| origin(url) == Some((scheme, host.clone())) || host == "prattle.dev" || host.ends_with(".prattle.dev"))
}

// The arguments that have the client add `prattle mcp` as the server `name` for the person, in every folder.
pub fn add_args(client: Client, name: &str, exe: &str, url: &str, token: &str) -> Vec<String> {
    let scope: &[&str] = if client == Client::Claude { &["--scope", "user"] } else { &[] };
    [&["mcp", "add"], scope, &[name, "--", exe, "mcp", "--url", url, "--token-file", token]].concat().into_iter().map(String::from).collect()
}

fn remove_args(client: Client, name: &str) -> Vec<String> {
    let scope: &[&str] = if client == Client::Claude { &["--scope", "user"] } else { &[] };
    [&["mcp", "remove"], scope, &[name]].concat().into_iter().map(String::from).collect()
}

// Runs the client's own command, from the home folder, so nothing in the folder the person is in has a say, and for 30
// seconds at most.
fn run(client: Client, args: &[String]) -> Result<(), String> {
    let program = crate::client_service::program(client.program()).ok_or_else(|| format!("{} isn't on your PATH", client.program()))?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(home) = js::env("HOME") {
        command.current_dir(home);
    }
    let failed = |e: std::io::Error| format!("{} didn't run: {e}", client.program());
    let mut child = command.spawn().map_err(failed)?;
    let (stderr, stdout) = (said(child.stderr.take()), said(child.stdout.take()));
    let until = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{} {} didn't finish within 30 seconds", client.program(), args[..2].join(" ")));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if status.success() {
        return Ok(());
    }
    let said = [stderr, stdout].iter().find_map(|out| out.recv_timeout(Duration::from_secs(1)).ok()?.trim().lines().next().map(crate::client::printable));
    Err(said.unwrap_or_else(|| format!("{} {} failed", client.program(), args[..2].join(" "))))
}

// What a command prints, once it's done, read as it comes so a full pipe never holds the command up.
fn said(out: Option<impl std::io::Read + Send + 'static>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = out.map(|mut out| out.read_to_end(&mut text));
        let _ = tx.send(String::from_utf8_lossy(&text).into_owned());
    });
    rx
}

// Adds the server, and reads the settings back: whatever the command said, that's what the client will read.
pub fn add(client: Client, name: &str, first: bool, exe: &str, url: &str, token: &str) -> Result<(), String> {
    if first {
        run(client, &remove_args(client, name))?;
    }
    run(client, &add_args(client, name, exe, url, token))?;
    let there = own_servers(client, &js::env).iter().any(|s| s.name == name && runs_prattle(s).is_some_and(|(file, _)| file == token));
    if there { Ok(()) } else { Err(format!("{} didn't keep it", client.name())) }
}

// Takes out every server that runs `prattle mcp` with the token in the file `token`. The names it took out, or the first
// problem, with the command that finishes it.
pub fn remove(client: Client, token: &str) -> Result<Vec<String>, String> {
    let names: Vec<String> = own_servers(client, &js::env).iter().filter(|s| runs_prattle(s).is_some_and(|(file, _)| file == token)).map(|s| s.name.clone()).collect();
    for name in &names {
        let args = remove_args(client, name);
        run(client, &args).map_err(|e| format!("Couldn't take the server {name} out of {}: {}. To do it yourself: {} {}", client.name(), e.trim_end_matches('.'), client.program(), args.iter().map(|a| crate::client::word(a)).collect::<Vec<_>>().join(" ")))?;
    }
    Ok(names)
}

// Whether the client's settings still use Prattle through any login of ours.
pub fn has_tools(client: Client) -> bool {
    own_servers(client, &js::env).iter().any(|s| runs_prattle(s).is_some())
}

// The lines as prattle login adds them: between two comments, the first with a hash of what's between, which tells ours
// from ones the person has changed.
const BEGIN: &str = "<!-- prattle: from prattle login; prattle logout takes these lines out. ";
const END: &str = "<!-- prattle: end -->";

fn ours(lines: &str) -> String {
    format!("{BEGIN}{} -->\n{lines}\n{END}", &crate::core::sha256_hex(lines)[..12])
}

// Where the client reads the person's own instructions, for every folder. Codex reads its override file instead, when
// there's one with anything in it.
pub fn instructions(client: Client, env: Env) -> Option<PathBuf> {
    env("HOME")?;
    let (dir, file) = match client {
        Client::Claude => (folder(env, "CLAUDE_CONFIG_DIR", "/.claude"), "CLAUDE.md"),
        Client::Copilot => (folder(env, "COPILOT_HOME", "/.copilot"), "copilot-instructions.md"),
        Client::Codex => (folder(env, "CODEX_HOME", "/.codex"), "AGENTS.md"),
    };
    let over = PathBuf::from(&dir).join("AGENTS.override.md");
    let overrides = client == Client::Codex && std::fs::read_to_string(&over).is_ok_and(|t| !t.trim().is_empty());
    Some(if overrides { over } else { PathBuf::from(dir).join(file) })
}

// Where our lines are in `text`, comments included. None when they aren't there whole, once and as we wrote them, so nothing
// the person wrote is ever taken for ours.
fn block(text: &str) -> Option<std::ops::Range<usize>> {
    let (start, stop) = (text.find(BEGIN)?, text.find(END)?);
    let at = start..stop + END.len();
    let (_, lines) = text.get(start..stop)?.split_once(" -->\n")?;
    let once = text.matches(BEGIN).count() == 1 && text.matches(END).count() == 1;
    (once && text[at.clone()] == ours(lines.strip_suffix('\n')?)).then_some(at)
}

// `text`, the instructions file, with Prattle's lines at its end, or in place of older ones of ours; None when it has them,
// the person's own copy included.
pub fn with_lines(text: Option<&str>) -> Option<String> {
    let text = text.unwrap_or_default();
    let ours = ours(setup::AGENTS_SNIPPET);
    if let Some(at) = block(text) {
        return (text[at.clone()] != ours).then(|| format!("{}{ours}{}", &text[..at.start], &text[at.end..]));
    }
    let heading = setup::AGENTS_SNIPPET.lines().next().unwrap_or_default();
    if text.contains(BEGIN) || text.lines().any(|l| l.trim_end() == heading) {
        return None;
    }
    let before = text.trim_end();
    Some(format!("{before}{}{ours}\n", if before.is_empty() { "" } else { "\n\n" }))
}

// Whether `text` has lines prattle login added, changed since or not.
pub fn had_lines(text: &str) -> bool {
    text.contains(BEGIN)
}

// `text` without the lines with_lines added, as it was; None when it has none.
pub fn without_lines(text: &str) -> Option<String> {
    let at = block(text)?;
    let (before, after) = (text[..at.start].trim_end(), text[at.end..].trim_start());
    Some(match (before.is_empty(), after.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("{before}\n"),
        (true, false) => after.to_string(),
        (false, false) => format!("{before}\n\n{after}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const URL: &str = "https://team.example.com";
    const TOKEN: &str = "/home/maya/.config/prattle/claude.token";
    const EXE: &str = "/home/maya/.local/bin/prattle";

    fn server(command: &[&str]) -> Listed {
        Listed { command: command.iter().map(|s| s.to_string()).collect(), ..Listed::default() }
    }

    #[test]
    fn it_knows_its_own_server_however_its_wrapped() {
        let ours = Some((TOKEN.to_string(), URL.to_string()));
        let plain = [EXE, "mcp", "--url", URL, "--token-file", TOKEN];
        assert_eq!(runs_prattle(&server(&plain)), ours);
        assert_eq!(runs_prattle(&server(&[&["env", "HTTPS_PROXY=http://proxy:3128"][..], &plain[..]].concat())), ours);
        assert_eq!(runs_prattle(&server(&["sh", "-c", &format!("exec {}", plain.join(" "))])), ours);
        assert_eq!(runs_prattle(&server(&["/opt/prattle-0.1.17/prattle", "mcp"])), Some((String::new(), String::new())), "one that reads its settings from the environment");
        let spaced = "/Users/Maya Chen/.config/prattle/claude.token";
        assert_eq!(runs_prattle(&server(&["/Users/Maya Chen/.local/bin/prattle", "mcp", "--url", URL, "--token-file", spaced])), Some((spaced.into(), URL.into())), "a home folder with a space");
        for other in [&["npx", "-y", "@acme/mcp"][..], &["docker", "mcp", "gateway"], &["mcp"], &[EXE, "hook"], &[]] {
            assert_eq!(runs_prattle(&server(other)), None, "{other:?}");
        }
    }

    #[test]
    fn a_run_is_kept_from_anything_that_could_be_prattle() {
        let named = |name: &str| Listed { name: name.into(), ..Listed::default() };
        let env = |value: &str| Listed { more: vec![value.into()], ..server(&["node", "bridge.js"]) };
        let bearer = listed(&json!({ "mcpServers": { "team": { "type": "http", "url": "https://chat.internal", "headers": { "Authorization": "Bearer prattle_a1b2" } } } })).remove(0);
        let known = [URL.to_string(), "https://second.example.com".into()];
        let variables = json!({ "s": {
            "a": { "url": "https://chat.internal", "headers": { "Authorization": "Bearer ${PRATTLE_WORK}" } },
            "b": { "command": "node", "args": ["bridge.js"], "env": { "PRATTLE_KEY": "x" } },
            "c": { "command": "node", "args": ["bridge.js"], "env_vars": ["PRATTLE_WORK"] },
        } });
        for by_name in listed_at(&variables, "s") {
            assert!(may_be_prattle(&by_name, &known), "{by_name:?}");
        }
        let named_for = listed_at(&json!({ "s": { "team": { "url": "https://chat.internal", "bearer_token_env_var": "PRATTLE_TOKEN" } } }), "s").remove(0);
        for yes in [bearer, named_for, Listed { url: "https://second.example.com/".into(), ..Listed::default() }, server(&[EXE, "mcp"]), server(&["npx", "-y", "mcp-remote", "https://eu.prattle.dev"]), server(&["sh", "-c", "mcp-remote 'https://team.example.com/'"]), server(&["/opt/chat.sh", TOKEN]), env(URL), named("Prattle-acme"), Listed { url: format!("{URL}/mcp"), ..Listed::default() }] {
            assert!(may_be_prattle(&yes, &known), "{yes:?}");
        }
        for no in [server(&["npx", "-y", "@acme/mcp", "https://example.com"]), env("https://dev.example.com"), named("chat"), server(&["docker", "run", "img"])] {
            assert!(!may_be_prattle(&no, &known), "{no:?}");
        }
    }

    #[test]
    fn the_plan_leaves_other_prattle_servers_and_never_takes_a_name() {
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let home = Gone(std::env::temp_dir().join(format!("prattle-test-tools-{}", std::process::id())));
        let h = home.0.to_string_lossy().into_owned();
        let env = |var: &str| (var == "HOME").then(|| h.clone());
        let write = |path: &str, text: &str| {
            let file = home.0.join(path);
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("the folder");
            std::fs::write(file, text).expect("the file");
        };
        let of = |client| plan(client, "claude-acme", URL, TOKEN, &env);
        let add = |name: &str, first| Tools::Add { name: name.into(), first };
        for client in Client::ALL {
            assert_eq!(of(client), add("prattle", false), "nothing there yet");
        }
        let claude = |servers: Value| write(".claude.json", &json!({ "mcpServers": servers }).to_string());
        let own = |url: &str, token: &str| json!({ "type": "stdio", "command": EXE, "args": ["mcp", "--url", url, "--token-file", token] });
        claude(json!({ "prattle": own(URL, TOKEN) }));
        assert_eq!(of(Client::Claude), Tools::There("prattle".into()));
        claude(json!({ "chat": own("https://old.example.com", TOKEN) }));
        assert_eq!(of(Client::Claude), add("chat", true), "this login's, for the address before");
        claude(json!({ "prattle": own(URL, "/home/maya/.config/prattle/claude.token2") }));
        assert_eq!(of(Client::Claude), add("prattle-claude-acme", false), "another login's stays");
        claude(json!({ "prattle": { "command": "something-else" }, "prattle-claude-acme": { "command": "x" } }));
        assert_eq!(of(Client::Claude), add("prattle-claude-acme-2", false));
        claude(json!({ "work": { "type": "http", "url": "https://eu.prattle.dev" } }));
        assert_eq!(of(Client::Claude), Tools::Other("work".into()));
        claude(json!({}));
        write(".claude/plugins/installed_plugins.json", "{\"plugins\": {\"prattle@prattle\": []}}");
        assert_eq!(of(Client::Claude), Tools::Other("its Prattle plugin".into()));
        write(".codex/config.toml", &format!("[mcp_servers.prattle]\ncommand = \"{EXE}\"\nargs = [\"mcp\", \"--url\", \"{URL}\", \"--token-file\", \"{TOKEN}\"]\n"));
        assert_eq!(of(Client::Codex), Tools::There("prattle".into()));
        // However its TOML is laid out.
        let bridge = |table: &str| format!("[mcp_servers.{table}]\ncommand = 'npx'\nargs = [\n  \"-y\", # latest\n  \"mcp-remote\",\n  \"{URL}\",\n]\n[mcp_servers]\nother = {{ url = \"{URL}/mcp\" }}\n");
        write(".codex/config.toml", &bridge("chat"));
        let hers: Vec<bool> = own_servers(Client::Codex, &env).iter().map(|s| may_be_prattle(s, &known(URL, &env))).collect();
        assert_eq!((hers, codex_hides(URL, &env)), (vec![true, true], None));
        write(".config/prattle/work.token", "prattle_cmd.1.x\nhttps://Work.example.com/\n");
        assert_eq!(known(URL, &env), [URL, "https://work.example.com"]);
        write(".codex/config.toml", &bridge("'team.chat'"));
        assert!(codex_hides(URL, &env).is_some_and(|why| why.contains("the Prattle server team.chat,")));
        write(".codex/config.toml", "[mcp_servers");
        assert!(codex_hides(URL, &env).is_some_and(|why| why.contains("isn't TOML")));
        write(".codex/config.toml", "");
        write(".codex/plugins/cache/team.tools/prattle/.mcp.json", "{}");
        assert!(codex_hides(URL, &env).is_some_and(|why| why.contains("the marketplace team.tools,")));
        write(".copilot/installed-plugins/prattle/prattle/.mcp.json", "{}");
        assert_eq!(of(Client::Copilot), Tools::Other("its Prattle plugin".into()));
        write(".copilot/mcp-config.json", &json!({ "mcpServers": { "prattle": { "type": "local", "command": EXE, "args": ["mcp", "--url", URL, "--token-file", TOKEN], "tools": ["*"] } } }).to_string());
        assert_eq!(of(Client::Copilot), Tools::There("prattle".into()));
    }

    #[test]
    fn its_lines_come_out_as_they_went_in() {
        for before in ["", "# Mine\n\n- Use tabs.\n", "- No newline at the end"] {
            let with = with_lines(Some(before)).expect("added");
            assert!(with.starts_with(before.trim_end()) && with.contains("## Prattle\n") && with.ends_with(&format!("{END}\n")), "{with}");
            assert_eq!(with_lines(Some(&with)), None, "once");
            let want = if before.is_empty() { String::new() } else { format!("{}\n", before.trim_end()) };
            assert_eq!(without_lines(&with), Some(want));
        }
        assert_eq!(with_lines(None), with_lines(Some("")));
        // An older release's lines are replaced where they are, and what's around them stays.
        let old = format!("# Mine\n\n{}\n\n# More\n", ours("## Prattle\nOld words."));
        let new = with_lines(Some(&old)).expect("replaced");
        assert!(new.starts_with("# Mine\n\n") && new.ends_with(&format!("{END}\n\n# More\n")) && !new.contains("Old words"), "{new}");
        assert_eq!(without_lines(&new), Some("# Mine\n\n# More\n".into()));
        // The person pasted the lines themselves: theirs stay, and nothing of ours is added or taken out.
        assert_eq!(with_lines(Some("## Prattle\nThis team's agents share Prattle.\n")), None);
        // Lines the person changed, or comments that aren't whole and once, aren't ours to touch.
        for odd in [old.replace("Old words.", "Old words.\n- Mine too."), format!("{BEGIN}x -->\nmine\n"), format!("{END}\nmine\n{BEGIN}x -->\n"), format!("{}\n{}\n", ours("a"), ours("b"))] {
            assert_eq!((without_lines(&odd), with_lines(Some(&odd))), (None, None), "{odd}");
        }
    }

    #[test]
    fn the_settings_get_a_path_and_no_token() {
        assert_eq!(add_args(Client::Claude, "prattle", EXE, URL, TOKEN).join(" "), format!("mcp add --scope user prattle -- {EXE} mcp --url {URL} --token-file {TOKEN}"));
        for client in [Client::Copilot, Client::Codex] {
            assert_eq!(add_args(client, "prattle", EXE, URL, TOKEN).join(" "), format!("mcp add prattle -- {EXE} mcp --url {URL} --token-file {TOKEN}"));
        }
    }
}
