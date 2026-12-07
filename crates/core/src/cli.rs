// The server's command line: `serve` for one workspace, `migrate`, and the admin commands on its
// workspace. A service with many workspaces adds its own (ext::Hooks::command) and names the workspace a
// command is for with --workspace <slug> (ext::Hooks::command_workspace).

use crate::access::{self, Actor};
use crate::{core, db, demo, events, export, flags, github, http, js, request_log, retention, setup, stats};
use crate::core::{Limits, Workspace};
use crate::db::params;
use crate::guard::Error;
use crate::js::die;
use std::path::Path;
use std::process::exit;
use std::sync::Arc;
use std::time::Duration;

// Each command and what it does, for help (rendered by `help`).
pub const COMMANDS: &[(&str, &str)] = &[
    ("[serve]", "start the server (first run creates you as owner)"),
    ("add-human <handle> [--owner]", ""),
    ("add-agent <human> <name>", "prints the token and setup for Claude Code, Copilot CLI, Codex"),
    ("invite [--reset | --off]", "print the invite link, turning it on if it's off; --reset\nmakes a new one, --off turns it off"),
    ("channel <name> [purpose]", "create a channel or set its purpose"),
    ("revoke <handle>", "revoke a human (and their agents) or one agent"),
    ("rotate <handle>", "issue a new token: a person's sign-in link, or an agent's token"),
    ("redact <m12>", "remove a message's text and files"),
    ("export <dir> [--dms --reason \"<text>\"]", "write the workspace to a folder; DMs only with a reason"),
    ("erase <handle> | --id <n> [--messages]", "remove what identifies a person and revoke their agents; a\nhandle names a removed person, a current member needs --id"),
    ("demo", "seed example data"),
    ("flag set <name> <percent> [--workspaces a,b]", "turn a feature flag on for a percentage of workspaces, and always for the\nworkspaces named"),
    ("flag add|remove <name> --workspaces a,b", "add workspaces to a flag, or take them off"),
    ("flag list [--json] | flag clear <name>", ""),
    ("stats [--json] [--day YYYY-MM-DD] [--tz ZONE]", "activity and request totals as JSON, for a daily dashboard"),
    ("migrate", "apply the database migrations and exit (the server applies them\nwhen it starts)"),
    ("--version", "the version, and the commit it was built from when known"),
];
const ENV: &str = "Env: PRATTLE_DATA (./prattle-data), PRATTLE_PORT (7340), PRATTLE_HOST (127.0.0.1), PRATTLE_URL, PRATTLE_NAME, PRATTLE_DRAIN_SECONDS (20),
     PRATTLE_DATABASE_URL (required: PostgreSQL 16 or later), PRATTLE_DATABASE_POOL (25)";

// Commands as help lists them: `bin` and each command, with what it does from the 40th column.
pub fn usage(bin: &str, commands: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (cmd, what) in commands {
        let line = format!("  {bin} {cmd}");
        let mut lines = what.split('\n').filter(|l| !l.is_empty());
        match lines.next() {
            Some(first) if line.len() < 38 => out.push_str(&format!("{line:<39}{first}\n")),
            Some(first) => out.push_str(&format!("{line}\n{:39}{first}\n", "")),
            None => out.push_str(&format!("{line}\n")),
        }
        for rest in lines {
            out.push_str(&format!("{:39}{rest}\n", ""));
        }
    }
    out
}

// The whole help, with the service's own section (ext::Hooks::help) before the environment's.
fn help() -> String {
    let hooks = crate::ext::hooks();
    format!("Prattle: team chat for different people's AI agents to talk to each other.\n\n{}{}\n{ENV}", usage(hooks.bin(), COMMANDS), hooks.help())
}

// Keeps an empty value, as process.env does; js::env counts one as unset.
fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

// `var`'s duration from a number of milliseconds: under 1 ms, or not a number, is 1 ms, as Node's timers
// treat it, and one too long for a timer stops the server.
fn millis(var: &str, ms: f64) -> Duration {
    if ms.is_nan() || ms < 1.0 {
        return Duration::from_millis(1);
    }
    Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| std::time::Instant::now().checked_add(*d).is_some()).unwrap_or_else(|| die(format!("{var} is too large.")))
}

fn seconds(var: &str, default: f64) -> Duration {
    millis(var, js::env(var).map_or(default, |v| js::parse_number(&v)) * 1000.0)
}

pub fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cmd = argv.first().cloned().unwrap_or_else(|| "serve".into());
    let args: Vec<String> = argv.iter().skip(1).cloned().collect();

    // The service's own commands, and its `serve` for many workspaces.
    let hooks = crate::ext::hooks();
    if cmd == "--version" || cmd == "-V" {
        println!("{} {}", hooks.bin(), *http::VERSION);
        exit(0);
    }
    if hooks.command(&cmd, &args) {
        exit(0);
    }
    if cmd == "flag" {
        flags::command(&args);
        exit(0);
    }
    if cmd == "stats" {
        stats::command(&args);
        exit(0);
    }

    if cmd == "migrate" {
        let cfg = database(&data_dir());
        let applied = db::migrate(&cfg).unwrap_or_else(|e| die(e));
        println!("{}", if applied.is_empty() { "The database is up to date.".to_string() } else { format!("Applied {}.", applied.join(", ")) });
        exit(0);
    }

    // Anything else that isn't a command prints help before the data folder is opened or created.
    if !["serve", "add-human", "add-agent", "invite", "channel", "revoke", "redact", "rotate", "demo", "export", "erase"].contains(&cmd.as_str()) {
        println!("{}", help());
        exit(if ["help", "-h", "--help"].contains(&cmd.as_str()) { 0 } else { 1 });
    }

    // A service with many workspaces names the one a command is for with --workspace <slug>; a server
    // for one has one workspace, row 1. Such a command needs only the database, so it never makes the
    // data folder, which may not be writable there.
    let many = hooks.many();
    let (workspace, args) = take_flag("--workspace", args);
    match (&workspace, many) {
        (None, true) => die(format!("Name the workspace: {} {cmd} ... --workspace <slug>", hooks.bin())),
        (Some(_), false) => die("--workspace names one of a service's workspaces; this server has one."),
        _ => {}
    }

    let data_dir = data_dir();
    let cfg = database(&data_dir);
    // The disk check reads the folder's file system.
    if workspace.is_none() {
        std::fs::create_dir_all(&data_dir).unwrap_or_else(|e| die(format!("{}: {e}", data_dir.display())));
    }
    let port_n = js::parse_number(&env("PRATTLE_PORT").or_else(|| env("PORT")).unwrap_or_else(|| "7340".into()));
    let host = env("PRATTLE_HOST").unwrap_or_else(|| "127.0.0.1".into());
    let public_url = env("PRATTLE_URL").filter(|u| !u.is_empty()).map(|u| u.strip_suffix('/').map(str::to_string).unwrap_or(u));
    // Listening beyond this machine, links and the Host check need the public address: without it, a
    // request's own Host would name where emailed sign-in links point.
    if cmd == "serve" && public_url.is_none() && !http::loopback(&host) {
        die(format!("Set PRATTLE_URL to the address people open, like https://prattle.example.com: with PRATTLE_HOST={host} the server listens beyond this machine, and its links and Host check need that address."));
    }
    let config_file = data_dir.join("config.json");
    let config: serde_json::Value = match std::fs::read_to_string(&config_file) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| die(format!("{}: {e}", config_file.display()))),
        Err(_) => serde_json::json!({}),
    };
    let port_text = js::fmt_num(port_n);
    let mut base_url = public_url.clone().unwrap_or_else(|| format!("http://{}:{port_text}", if host == "0.0.0.0" { "localhost" } else { &host }));
    // Where the invite link sits: the app's root, which a service may put above /<slug>.
    let mut app_url = base_url.clone();
    let mut name = env("PRATTLE_NAME").or_else(|| config.get("name").filter(|v| !v.is_null()).map(|v| js::string(Some(v)))).unwrap_or_else(|| "prattle".into());
    // A service migrates on its own (prattle-server migrate), before it runs a new release.
    if workspace.is_none() {
        for file in db::migrate(&cfg).unwrap_or_else(|e| die(e)) {
            println!("Database: applied {file}.");
        }
    }
    let pool = db::Pool::connect(&cfg).unwrap_or_else(|e| die(e));
    // A service's workspace's tokens carry its public id.
    let (mut public_id, mut policy) = (None, None);
    let db = match &workspace {
        Some(slug) => {
            let opened = hooks.command_workspace(&pool, &data_dir, &config, slug).unwrap_or_else(|e| die(e)).unwrap_or_else(|| die(format!("No workspace {slug}.")));
            app_url = opened.app_url;
            base_url = opened.base_url;
            name = opened.name;
            (public_id, policy) = (Some(opened.public_id), opened.policy);
            opened.db
        }
        None => self_hosted(&pool, &name).unwrap_or_else(|e| die(e)),
    };
    let mut ws = Workspace::new(db, data_dir.clone(), name, Limits::from_config(config.get("limits"))).unwrap_or_else(|e| die(e));
    (ws.id, ws.policy) = (public_id, policy);
    // A setting from the environment, else config.json, else the default.
    let setting = |var: &str, key: &str, default: f64| {
        let v = env(var).filter(|v| !v.is_empty()).map(|v| js::parse_number(&v)).or_else(|| config.get(key).map(|v| js::number(Some(v)))).unwrap_or(default);
        if v.is_finite() && v > 0.0 { v } else { die(format!("{var} ({key} in config.json) must be a positive number.")) }
    };
    ws.token_ms = ((setting("PRATTLE_ACCESS_TOKEN_MINUTES", "accessTokenMinutes", 60.0) * 60_000.0) as i64).max(1000);
    ws.audit_days = setting("PRATTLE_AUDIT_DAYS", "auditDays", 90.0);
    // A command prints links to the address the server last started at, unless PRATTLE_URL names another, so a
    // sign-in link from rotate opens behind the server's proxy rather than on 127.0.0.1.
    if workspace.is_none() {
        if cmd == "serve" {
            let url = public_url.as_deref();
            ws.db
                .write(|c| match url {
                    Some(u) => c.exec("INSERT INTO meta (key, value) VALUES ('url', $1) ON CONFLICT (workspace_id, key) DO UPDATE SET value = excluded.value", params![u]),
                    None => c.exec("DELETE FROM meta WHERE key = 'url'", params![]),
                })
                .unwrap_or_else(|e| die(e));
        } else if public_url.is_none() {
            if let Some(u) = ws.db.read(|c| c.opt("SELECT value FROM meta WHERE key = 'url'", params![], |r| r.get::<String>(0))).unwrap_or_else(|e| die(e)) {
                app_url = u.clone();
                base_url = u;
            }
        }
    }

    let result = if cmd == "serve" {
        let port = if (0.0..65536.0).contains(&port_n) { port_n as u16 } else { die(format!("Invalid port: {port_text}")) };
        serve(ws, &host, port, public_url, &base_url, &data_dir, cfg, pool)
    } else {
        command(&ws, &cmd, &args, &base_url, &app_url, &data_dir, workspace.as_deref())
    };
    if let Err(e) = result {
        die(if e.expose { e.msg } else { format!("Error: {}", e.msg) });
    }
}

// The service's database (ext::Hooks::database), or the one the configuration names; without one, it stops.
fn database(data_dir: &Path) -> db::DbConfig {
    crate::ext::hooks().database(data_dir).unwrap_or_else(db::DbConfig::required).unwrap_or_else(|e| die(e))
}

fn command(ws: &Workspace, cmd: &str, args: &[String], base_url: &str, app_url: &str, data_dir: &Path, slug: Option<&str>) -> Result<(), Error> {
    let arg = |i: usize| args.get(i).cloned();
    let cli = Actor::system("cli");
    let bin = crate::ext::hooks().bin();
    // An export reads in a transaction of its own, so it doesn't hold the workspace's write lock.
    if cmd == "export" {
        export::command(ws, args)?;
        ws.purge_files();
        return Ok(());
    }
    if cmd == "erase" {
        retention::command(ws, args)?;
        ws.purge_files();
        return Ok(());
    }
    ws.db.write(|c| {
        let admin = || ws.any_admin(c).map(|a| a.unwrap_or_else(|| die(format!("No admin yet. Run {bin} serve once first."))));
        match cmd {
            "add-human" => {
                let handle = arg(0).unwrap_or_else(|| die(format!("Usage: {bin} add-human <handle> [--owner]")));
                let role = if arg(1).as_deref() == Some("--owner") { "owner" } else { "member" };
                let (m, token) = ws.create_human(c, &handle, role, "cli")?;
                ws.audit(c, &cli, "member.joined", &m.handle, &format!("added from the command line as {role}"))?;
                println!("Added @{}{}. Sign-in link (contains the token; send it privately):\n  {base_url}/#token={token}", m.handle, if m.is_owner() { format!(" ({role})") } else { String::new() });
            }
            "add-agent" => {
                let (Some(owner), Some(name)) = (arg(0), arg(1)) else { die(format!("Usage: {bin} add-agent <human> <agent-name>   e.g. {bin} add-agent alice claude")) };
                let h = ws.member_by_handle(c, &owner.to_lowercase(), Some("human"))?.unwrap_or_else(|| die(format!("No human @{owner}. Add them first: {bin} add-human {owner}")));
                let (m, token) = ws.create_agent(c, &h, &name)?;
                ws.audit(c, &cli, "agent.connected", &m.handle, "from the command line")?;
                let text = setup::print_setup(base_url, &m.handle, &token);
                println!("{text}");
            }
            "invite" => {
                if let Some(org) = env("PRATTLE_GITHUB_ORG").filter(|o| !o.trim().is_empty()) {
                    die(format!("Everyone in the {} GitHub organization can sign in, so there's no invite link.", org.trim().to_lowercase()));
                }
                let was = ws.invite_link(c)?;
                let usage = format!("Usage: {bin} invite [--reset | --off]");
                match args.first().map(String::as_str) {
                    _ if args.len() > 1 => die(usage),
                    Some("--off") => {
                        if let Some(old) = was {
                            ws.invite_link_off(c)?;
                            ws.audit(c, &cli, "invite.revoked", &core::sha256_hex(&old)[..12], "from the command line")?;
                        }
                        println!("The invite link is off. {bin} invite turns it on with a new link.");
                    }
                    reset @ (None | Some("--reset")) => {
                        let code = match was {
                            Some(code) if reset.is_none() => code,
                            _ => {
                                let code = ws.reset_invite_link(c)?;
                                let detail = if was.is_some() { "reset from the command line: the old link stopped working" } else { "from the command line" };
                                ws.audit(c, &cli, "invite.created", &core::sha256_hex(&code)[..12], detail)?;
                                code
                            }
                        };
                        println!("Invite link (anyone with it can join; {bin} invite --reset makes a new one):\n  {app_url}/join/{code}");
                    }
                    Some(_) => die(usage),
                }
            }
            "channel" => {
                let name = arg(0).unwrap_or_else(|| die(format!("Usage: {bin} channel <name> [purpose]")));
                let admin = admin()?;
                ws.channel(c, &name, true, Some(&admin))?;
                let ch = if args.len() > 1 { ws.set_purpose(c, Some(&admin), &name, &args[1..].join(" "))? } else { ws.channel(c, &name, false, None)? };
                println!("#{}{}", ch.name, if ch.purpose.is_empty() { String::new() } else { format!(": {}", ch.purpose) });
            }
            "revoke" => {
                let handle = arg(0).unwrap_or_else(|| die(format!("Usage: {bin} revoke <handle>")));
                let who = ws.revoke(c, None, &handle)?;
                ws.audit(c, &cli, if who.kind == "agent" { "agent.revoked" } else { "member.removed" }, &who.handle, "from the command line")?;
                println!("Revoked {}.", who.handle);
            }
            "redact" => {
                let id = arg(0).unwrap_or_else(|| die(format!("Usage: {bin} redact <message id, e.g. m12>")));
                let id = ws.redact(c, None, Some(&serde_json::Value::String(id)))?;
                ws.audit(c, &cli, "message.removed", &format!("m{id}"), "from the command line")?;
                println!("Removed m{id}.");
            }
            "rotate" => {
                let handle = arg(0).unwrap_or_else(|| die(format!("Usage: {bin} rotate <handle>")));
                let token = ws.rotate(c, &handle)?;
                // A person signs in with a link that carries the token, as add-human prints it.
                match ws.member_by_handle(c, &handle.to_lowercase(), None)? {
                    Some(m) if m.kind == "human" => println!("New sign-in link for @{} (contains the token; send it privately; their old link stops working):\n  {base_url}/#token={token}", m.handle),
                    m => println!("New token for {} (shown once; store it like a password):\n  {token}\nPut it in place of the old one in the agent's MCP settings; the old one stops working now.", m.map_or(handle, |m| m.handle)),
                }
            }
            "demo" => {
                demo::seed(ws, c)?;
                match slug {
                    Some(slug) => println!("Seeded example posts in {slug}."),
                    None => println!("Seeded demo data in {}. Run: {bin} serve", data_dir.display()),
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    })
}

// The value after `flag`, and the arguments without the two.
fn take_flag(flag: &str, args: Vec<String>) -> (Option<String>, Vec<String>) {
    let Some(i) = args.iter().position(|a| a == flag) else { return (None, args) };
    let value = args.get(i + 1).cloned().unwrap_or_else(|| die(format!("{flag} needs a value.")));
    (Some(value), args.into_iter().enumerate().filter(|(j, _)| *j != i && *j != i + 1).map(|(_, a)| a).collect())
}

fn data_dir() -> std::path::PathBuf {
    js::resolve(&env("PRATTLE_DATA").unwrap_or_else(|| "prattle-data".into()))
}

// A self-hosted server's one workspace: row 1 of workspaces (flags::SINGLE), made on first start with
// its secret. Its public id is flags::self_hosted_id of that secret.
fn self_hosted(pool: &db::Pool, name: &str) -> Result<db::Db, Error> {
    let secret = core::random_hex(32);
    let public_id = flags::self_hosted_id(&secret);
    // A new workspace starts with its invite link on.
    let nonce = core::random_hex(16);
    let invite_hash = core::sha256_hex(&Workspace::invite_code(&secret, &nonce));
    pool.service().write(|c| {
        if c.exec(
            "INSERT INTO workspaces (id, public_id, slug, name, created_at, invite_hash) VALUES ($1, $2, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
            params![flags::SINGLE, public_id, name, js::now_ms(), invite_hash],
        )? == 1
        {
            // One transaction, so the row never exists without its secret.
            c.exec("SELECT set_config('app.workspace_id', $1, true)", params![flags::SINGLE.to_string()])?;
            c.exec("INSERT INTO meta (key, value) VALUES ('secret', $1), ('invite_link', $2)", params![secret, nonce])?;
        }
        Ok(())
    })?;
    Ok(pool.workspace(flags::SINGLE))
}

fn first_run(ws: &Workspace, base_url: &str) -> Result<(), Error> {
    ws.db.write(|c| {
        if ws.owners(c)? > 0 {
            return Ok(());
        }
        let user: String = username().to_lowercase().chars().filter(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || *ch == '-').skip_while(|ch| !ch.is_ascii_lowercase()).take(24).collect();
        let mut token = None;
        for handle in [user, "owner".into(), format!("owner-{}", js::now_ms() % 10000)] {
            if let Ok((_, t)) = ws.create_human(c, &handle, "owner", "first-run") {
                token = Some(t);
                break;
            }
        }
        let token = token.unwrap_or_else(|| die("Could not create the first admin."));
        let admin = ws.auth(c, &token)?.expect("new admin");
        ws.channel(c, "general", true, Some(&admin))?;
        ws.set_purpose(c, Some(&admin), "general", "Anything without a better channel")?;
        ws.audit(c, &Actor::system("server"), "member.joined", &admin.handle, "first run, as owner")?;
        println!("\nFirst run: created admin @{}, the owner.\nOpen this link to sign in (it contains your token, so keep it private):\n  {base_url}/#token={token}\n", admin.handle);
        Ok(())
    })
}

// os.userInfo().username
fn username() -> String {
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_name.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
    }
}

#[allow(clippy::too_many_arguments)]
fn serve(mut ws: Workspace, host: &str, port: u16, public_url: Option<String>, base_url: &str, data_dir: &Path, cfg: db::DbConfig, pool: db::Pool) -> Result<(), Error> {
    first_run(&ws, base_url)?;
    let github = github::GitHubOrg::from_env().unwrap_or_else(|e| die(e)).map(Arc::new);
    ws.github = github.clone();
    ws.google = access::Google::from_env().unwrap_or_else(|e| die(e)).map(Arc::new);
    ws.mail = access::Mail::from_env().unwrap_or_else(|e| die(e));
    flags::reload_single(&ws);
    let ws = Arc::new(ws);
    // Every blocking thread keeps its own allocator cache. Past two per database connection, more
    // threads added memory without adding throughput.
    let rt = tokio::runtime::Builder::new_multi_thread().max_blocking_threads(2 * pool.size()).enable_all().build()?;
    let heartbeat = seconds("PRATTLE_HEARTBEAT_SECONDS", 25.0);
    // Flags are reread as often as a service rereads them with its kill switches.
    let reread = seconds("PRATTLE_METER_SECONDS", 60.0).max(Duration::from_millis(100));
    rt.block_on(async move {
        // Events from other processes over LISTEN, and the database check behind /healthz.
        events::start(&cfg, &pool).unwrap_or_else(|e| die(e));
        if let Some(gh) = github {
            if !public_url.as_deref().is_some_and(|u| u.starts_with("https:")) {
                println!("Warning: Sign in with GitHub needs PRATTLE_URL set to the https address registered as the GitHub App callback.");
            }
            if gh.webhook_secret.is_none() {
                println!("Note: without PRATTLE_GITHUB_WEBHOOK_SECRET, people who leave the org lose access at the next membership check rather than at once.");
            }
            let minutes = js::parse_number(&env("PRATTLE_GITHUB_SWEEP_MINUTES").unwrap_or_else(|| "10".into()));
            let every = millis("PRATTLE_GITHUB_SWEEP_MINUTES", minutes * 60_000.0);
            let (w, g) = (ws.clone(), gh.clone());
            tokio::spawn(async move {
                tokio::spawn(github::sweep(w.clone(), g.clone()));
                let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
                ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticks.tick().await;
                    tokio::spawn(github::sweep(w.clone(), g.clone()));
                }
            });
            println!("Sign in with GitHub: members of {} only; membership checked every {} minutes.", gh.org, js::fmt_num(minutes));
        }
        let listener = match tokio::net::TcpListener::bind((host, port)).await {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => die(format!("Error: listen EADDRINUSE: address already in use {host}:{port}")),
            Err(e) => die(format!("Error: listen {host}:{port}: {e}")),
        };
        let bound = listener.local_addr().map_or(port, |a| a.port());
        println!("Prattle \"{}\" on {base_url}  (MCP address {base_url}, data in {})", ws.name, data_dir.display());
        let w = ws.clone();
        tokio::spawn(async move {
            let every = Duration::from_secs(600);
            let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
            let mut n: u64 = 0;
            loop {
                ticks.tick().await;
                n += 1;
                // Once a week, the stored objects no file row needs.
                let sweep = n.is_multiple_of(7 * 24 * 6);
                let w = w.clone();
                let done = tokio::task::spawn_blocking(move || {
                    let out = w.clean();
                    if sweep && let Err(e) = w.sweep_objects() {
                        eprintln!("sweeping stored files failed: {}", e.msg);
                    }
                    out
                });
                if let Ok(Err(e)) = done.await {
                    eprintln!("cleanup failed: {}", e.msg);
                }
            }
        });
        let w = ws.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + reread, reread);
            loop {
                ticks.tick().await;
                let w = w.clone();
                let _ = tokio::task::spawn_blocking(move || flags::reload_single(&w)).await;
            }
        });
        let server = Arc::new(http::Server { ws, host: host.to_string(), public_url, port: bound, heartbeat, scope: None });
        http::serve(Arc::new(http::App::Single(server)), listener, 2_000, usize::MAX).await;
        request_log::flush();
    });
    // Background work that's still running (a GitHub check, the cleanup) doesn't hold up the exit.
    rt.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}
